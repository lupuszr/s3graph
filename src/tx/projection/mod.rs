//! Triple projections. Every match identifies an asserted statement and
//! records the other RDF facts that contributed to its embedding.
pub mod anchors;
mod candidates;
mod context;
mod encoding;
mod grounding;
mod normalization;
mod online;
pub use candidates::Candidates;
pub use encoding::VectorEncoding;
pub use normalization::QueryNormalization;
pub use online::Reranker;
mod provider;
mod service;
mod verbalize;
pub(crate) use verbalize::words as iri_words;
mod wire;
pub use provider::{Embedder, LocalModel, Vectors};

use super::{
    Commit, Database, Snapshot,
    backend::{Backend, DATA},
    history::Target,
    manifest::Blob,
    tree::{Cache, Kind, Page},
    wire::Mask,
};
use crate::planner::{VectorMetrics, vector::Keys};
use crate::{query::QueryStream, reader::Reader, spareval::CancellationToken};
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use oxrdf::{NamedNode, NamedNodeRef, Term};
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
};

type Token<'a> = Option<&'a CancellationToken>;
fn check(token: Token<'_>) -> Result<()> {
    ensure!(
        !token.is_some_and(|t| t.is_cancelled()),
        "projection cancelled"
    );
    Ok(())
}
fn term<S: Serializer>(
    node: &impl std::fmt::Display,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.collect_str(node)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Statement {
    #[serde(serialize_with = "term")]
    pub subject: Term,
    #[serde(serialize_with = "term")]
    pub predicate: NamedNode,
    #[serde(serialize_with = "term")]
    pub object: Term,
}
impl Statement {
    fn key(&self) -> [String; 3] {
        [
            self.subject.to_string(),
            self.predicate.to_string(),
            self.object.to_string(),
        ]
    }
    /// Scoped to a named graph. Physical section and dictionary IDs can change.
    pub(crate) fn iri(&self, graph: &str) -> String {
        let mut h = Sha256::new();
        h.update(b"s3graph-quad-v1");
        for part in std::iter::once(graph.to_owned()).chain(self.key()) {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
        format!("urn:s3graph:quad:{}", hex::encode(h.finalize()))
    }
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub struct TripleContext {
    pub statement: Statement,
    pub text: String,
    pub dependencies: Vec<Statement>,
}
#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Hit {
    pub iri: String,
    pub graph: String,
    pub score: f64,
    pub cosine: f64,
    #[serde(flatten)]
    pub context: TripleContext,
}
#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub struct Projection {
    pub name: String,
    pub graph: String,
    pub ontology: String,
    pub ontology_version: u64,
    pub model: String,
    pub dimensions: usize,
    pub encoding: VectorEncoding,
    pub triples: usize,
    pub vectors: usize,
    pub concepts: usize,
    pub grounded: bool,
    pub object: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
pub struct ProjectionSpec<'a> {
    pub name: &'a str,
    pub graph: &'a str,
    pub ontology: &'a str,
    pub ontology_version: u64,
    pub model: &'a str,
}
#[derive(Debug, Serialize)]
pub struct IndexReport {
    pub commit: Commit,
    /// Counts are absent on receipt replay.
    pub embedded: Option<usize>,
    pub reused: Option<usize>,
}

// One input can describe several distinct anchors. A graph-local statement
// ordinal always refers to the sorted facts of this particular index.
struct Document {
    text: String,
    owners: Vec<u32>,
}
struct Documents {
    schema: Vec<Statement>,
    facts: Vec<Statement>,
    dependencies: Vec<Vec<u32>>,
    documents: Vec<Document>,
}
impl Documents {
    fn context(&self, anchor: usize, doc: usize) -> TripleContext {
        TripleContext {
            statement: self.facts[anchor].clone(),
            text: self.documents[doc].text.clone(),
            dependencies: self.dependencies[anchor]
                .iter()
                .map(|&n| self.facts[n as usize].clone())
                .collect(),
        }
    }
}
/// Precomputed inputs for one query. Bind the auxiliary vector to the
/// snapshot-specific string returned by Snapshot::masked_question.
#[derive(Clone, Copy)]
pub struct QuestionVectors<'a> {
    /// Full question after the caller's chosen QueryNormalization, before masking.
    pub original: &'a [f32],
    pub masked: Option<(&'a str, &'a [f32])>,
}

#[derive(Default)]
struct Gate<'a> {
    keys: Option<&'a Keys>,
    prefilter: bool,
    metrics: VectorMetrics,
}
struct Ranking<'a> {
    graph: &'a str,
    dimensions: usize,
    encoding: VectorEncoding,
}
impl<'a> From<&'a Projection> for Ranking<'a> {
    fn from(p: &'a Projection) -> Self {
        Self {
            graph: &p.graph,
            dimensions: p.dimensions,
            encoding: p.encoding,
        }
    }
}
struct Ranked {
    score: f64,
    cosine: f64,
    id: u32,
    row: u32,
}
impl Ranked {
    fn new(cosine: f64, id: u32, row: u32) -> Self {
        Self {
            score: cosine,
            cosine,
            id,
            row,
        }
    }
}
struct Index {
    source: [u8; 32],
    data: Documents,
    vectors: Vec<Bytes>,
    concepts: BTreeMap<String, Bytes>,
    links: std::sync::OnceLock<grounding::Links>,
    paths: std::sync::OnceLock<context::Paths>,
}
impl Index {
    fn build(
        reader: &Reader,
        p: &Projection,
        schema: Vec<Statement>,
        mut prior: HashMap<String, Bytes>,
        db: &Backend,
        token: Token<'_>,
    ) -> Result<(Self, usize)> {
        let data = Documents::build(reader, &p.graph, schema, token)?;
        let mut vectors = Vec::with_capacity(data.documents.len());
        let mut embedded = 0;
        for batch in data.documents.chunks(64) {
            check(token)?;
            let missing: Vec<_> = batch
                .iter()
                .map(|d| d.text.as_str())
                .filter(|s| !prior.contains_key(*s))
                .collect();
            let mut fresh = if missing.is_empty() {
                vec![]
            } else {
                let m = db
                    .models
                    .get(&p.model)
                    .context("model required for new projection texts")?;
                ensure!(m.dimensions() == p.dimensions, "model dimension mismatch");
                m.embed(&missing)?
            }
            .into_iter();
            ensure!(fresh.len() == missing.len(), "incorrect embedding count");
            embedded += missing.len();
            for d in batch {
                let bytes = match prior.remove(&d.text) {
                    Some(v) => v,
                    None => {
                        let v = fresh.next().context("missing embedding")?;
                        provider::norm(p.dimensions, &v)?;
                        p.encoding.pack(&v)
                    }
                };
                vectors.push(bytes);
            }
        }
        Ok((
            Self {
                data,
                vectors,
                source: source_key(reader, &p.graph),
                concepts: Default::default(),
                links: Default::default(),
                paths: Default::default(),
            },
            embedded,
        ))
    }
    fn split(self) -> (Vec<Statement>, HashMap<String, Bytes>) {
        (
            self.data.schema,
            self.data
                .documents
                .into_iter()
                .map(|d| d.text)
                .zip(self.vectors)
                .collect(),
        )
    }
    fn rank(
        &self,
        p: Ranking<'_>,
        vectors: QuestionVectors<'_>,
        k: usize,
        mut plan: grounding::Retrieval<'_>,
        gate: &mut Gate<'_>,
        token: Token<'_>,
    ) -> Result<Vec<Hit>> {
        ensure!(k > 0, "topK must be positive");
        let query = vectors.original;
        let qnorm = provider::norm(p.dimensions, query)?;
        ensure!(
            plan.masked_question() == vectors.masked.map(|v| v.0),
            "masked input mismatch, use masked_question and search_vectors_with_candidates"
        );
        let (schema_query, schema_norm) = match vectors.masked {
            Some((_, v)) => {
                gate.metrics.masked_questions += 1;
                (v, provider::norm(p.dimensions, v)?)
            }
            None => (query, qnorm),
        };
        let mut ranked = Vec::new();
        if let Some(selected) = plan.selected.take() {
            ranked.reserve(selected.len());
            for same_document in selected.chunk_by(|x, y| x.0 == y.0) {
                check(token)?;
                let row = same_document[0].0;
                let cosine = p.encoding.cosine(&self.vectors[row as usize], query, qnorm);
                gate.metrics.cosines += 1;
                ranked.extend(
                    same_document
                        .iter()
                        .map(|&(_, id)| Ranked::new(cosine, id, row)),
                );
            }
        } else {
            if !gate.prefilter || gate.keys.is_none() {
                ranked.reserve(self.data.facts.len());
            }
            let eligible = |id: u32| {
                gate.keys
                    .is_none_or(|keys| keys.accepts(&self.data.facts[id as usize]))
            };
            for (row, vector) in self.vectors.iter().enumerate() {
                check(token)?;
                let mut owners = self.data.documents[row]
                    .owners
                    .iter()
                    .copied()
                    .filter(|&id| {
                        plan.family.accepts(&self.data.facts[id as usize])
                            && (!gate.prefilter || eligible(id))
                    });
                let Some(first) = owners.next() else { continue };
                gate.metrics.cosines += 1;
                let cosine = p.encoding.cosine(vector, query, qnorm);
                ranked.push(Ranked::new(cosine, first, row as u32));
                ranked.extend(owners.map(|id| Ranked::new(cosine, id, row as u32)));
            }
            if !gate.prefilter && gate.keys.is_some() {
                ranked.retain(|hit| eligible(hit.id));
            }
        }
        gate.metrics.eligible = ranked.len() as u64;
        plan.rerank(
            &mut ranked,
            p.encoding,
            schema_query,
            schema_norm,
            &mut gate.metrics,
            token,
        )?;
        let order = |a: &Ranked, b: &Ranked| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id));
        if k < ranked.len() {
            ranked.select_nth_unstable_by(k, order);
            ranked.truncate(k);
        }
        ranked.sort_unstable_by(order);
        ranked
            .into_iter()
            .map(
                |Ranked {
                     score,
                     cosine,
                     id,
                     row,
                 }| {
                    check(token)?;
                    let context = self.data.context(id as usize, row as usize);
                    Ok(Hit {
                        iri: context.statement.iri(p.graph),
                        graph: p.graph.to_owned(),
                        score,
                        cosine,
                        context,
                    })
                },
            )
            .collect()
    }
}

type Source = dyn Fn(&[&str]) -> Result<Reader> + Send + Sync;
#[derive(Clone)]
pub(crate) struct Registry {
    db: Arc<Backend>,
    root: Page,
    source: Option<Arc<Source>>,
    loaded: Arc<Mutex<HashMap<String, Arc<Index>>>>,
    stats: Arc<Mutex<VectorMetrics>>,
}
impl Registry {
    pub(super) fn open(db: &Arc<Backend>, root: Option<Page>) -> Option<Self> {
        root.map(|root| Self {
            db: db.clone(),
            root,
            source: None,
            loaded: Default::default(),
            stats: Default::default(),
        })
    }
    pub(super) fn with_source(
        mut self,
        source: impl Fn(&[&str]) -> Result<Reader> + Send + Sync + 'static,
    ) -> Self {
        self.source = Some(Arc::new(source));
        self
    }
    fn lookup(&self, name: &str) -> Result<Option<Projection>> {
        Cache::reader(&self.db)
            .find(
                &self.db,
                Kind::Projections,
                Some(self.root),
                name.as_bytes(),
            )?
            .map(|b| wire::decode(name.as_bytes(), &b))
            .transpose()
    }
    fn get(&self, name: &str) -> Result<Projection> {
        self.lookup(name)?.context("unknown triple projection")
    }
    fn load(&self, p: &Projection, token: Token<'_>) -> Result<Arc<Index>> {
        check(token)?;
        let mut cache = self
            .loaded
            .lock()
            .map_err(|_| anyhow::anyhow!("projection interrupted"))?;
        if let Some(index) = cache.get(&p.object) {
            return Ok(index.clone());
        }
        let mut idx = wire::read(&self.db, p, token)?;
        let mut reader = self.source.as_ref().context("no pinned RDF graph")?(&[&p.graph])?;
        reader.cancellation = token.cloned();
        if source_key(&reader, &p.graph) != idx.source {
            let concepts = std::mem::take(&mut idx.concepts);
            let (schema, old) = idx.split();
            idx = Index::build(&reader, p, schema, old, &self.db, token)?.0;
            idx.concepts = concepts;
        }
        let idx = Arc::new(idx);
        cache.insert(p.object.clone(), idx.clone());
        Ok(idx)
    }
    fn embed(&self, p: &Projection, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        ensure!(texts.iter().all(|t| !t.trim().is_empty()), "empty question");
        let model = self
            .db
            .models
            .get(&p.model)
            .context("projection model not registered")?;
        ensure!(
            model.dimensions() == p.dimensions,
            "model dimension mismatch"
        );
        let rows = model.embed(texts)?;
        ensure!(rows.len() == texts.len(), "incorrect query embedding count");
        for v in &rows {
            provider::norm(p.dimensions, v)?;
        }
        Ok(rows)
    }
}
impl Snapshot {
    pub fn projections(&self) -> Result<Vec<Projection>> {
        let mut out = vec![];
        if let Some(r) = &self.reader.projections {
            visit(&r.db, Some(r.root), |p| {
                out.push(p);
                Ok(())
            })?
        }
        Ok(out)
    }
    /// Preview the exact model inputs. No embedding provider is required.
    pub fn triple_contexts(
        &self,
        graph: &str,
        ontology: &Snapshot,
        iri: &str,
    ) -> Result<Vec<TripleContext>> {
        ensure!(
            self.reader.catalog.graph_names().any(|g| g == graph),
            "unknown source graph"
        );
        let schema = context::schema(&ontology.reader, iri)?;
        let data = Documents::build(
            &self.reader,
            graph,
            schema,
            self.reader.cancellation.as_ref(),
        )?;
        let mut rows = vec![0; data.facts.len()];
        for (row, d) in data.documents.iter().enumerate() {
            for &id in &d.owners {
                rows[id as usize] = row;
            }
        }
        Ok(rows
            .into_iter()
            .enumerate()
            .map(|(id, row)| data.context(id, row))
            .collect())
    }
    fn projection(&self, name: &str) -> Result<(&Registry, Projection)> {
        let reg = self.reader.projections.as_ref().context("no projections")?;
        Ok((reg, reg.get(name)?))
    }
    /// Exact second input for an unscoped masked search on this snapshot.
    pub fn masked_question(&self, name: &str, text: &str) -> Result<Option<String>> {
        ensure!(!text.trim().is_empty(), "empty question");
        let (reg, p) = self.projection(name)?;
        let token = self.reader.cancellation.as_ref();
        let index = reg.load(&p, token)?;
        let plan = index.retrieval(
            Candidates::Masked,
            text,
            p.grounded,
            &mut Gate::default(),
            token,
        )?;
        Ok(plan.masked_question().map(str::to_owned))
    }
    pub fn search(&self, name: &str, text: &str, k: usize) -> Result<Vec<Hit>> {
        self.search_with_candidates(name, text, k, Candidates::Configured)
    }
    pub fn search_with_candidates(
        &self,
        name: &str,
        text: &str,
        k: usize,
        candidates: Candidates,
    ) -> Result<Vec<Hit>> {
        self.search_with_normalization(name, text, k, candidates, QueryNormalization::None)
    }
    /// Select candidates from the original question and normalize only the model input.
    pub fn search_with_normalization(
        &self,
        name: &str,
        text: &str,
        k: usize,
        candidates: Candidates,
        normalization: QueryNormalization,
    ) -> Result<Vec<Hit>> {
        ensure!(k > 0, "topK must be positive");
        let full = normalization.prepare(text)?;
        let (reg, p) = self.projection(name)?;
        let token = self.reader.cancellation.as_ref();
        let idx = reg.load(&p, token)?;
        let mut gate = Gate::default();
        let plan = idx.retrieval(candidates, text, p.grounded, &mut gate, token)?;
        let mask = plan.masked_question().map(str::to_owned);
        let full = full.as_ref();
        let q = match mask.as_deref() {
            Some(m) if m != full => reg.embed(&p, &[full, m])?,
            _ => reg.embed(&p, &[full])?,
        };
        let vectors = QuestionVectors {
            original: &q[0],
            masked: mask
                .as_deref()
                .map(|t| (t, q[usize::from(t != full)].as_slice())),
        };
        idx.rank((&p).into(), vectors, k, plan, &mut gate, token)
    }
    pub fn search_vector(&self, name: &str, model: &str, q: &[f32], k: usize) -> Result<Vec<Hit>> {
        self.search_vector_with_candidates(name, model, "", q, k, Candidates::All)
    }
    /// Pass the original question for automatic selection. No model call is made.
    pub fn search_vector_with_candidates(
        &self,
        name: &str,
        model: &str,
        text: &str,
        q: &[f32],
        k: usize,
        candidates: Candidates,
    ) -> Result<Vec<Hit>> {
        self.search_vectors_with_candidates(
            name,
            model,
            text,
            QuestionVectors {
                original: q,
                masked: None,
            },
            k,
            candidates,
        )
    }
    /// Rank precomputed full and optional masked inputs without a model call.
    pub fn search_vectors_with_candidates(
        &self,
        name: &str,
        model: &str,
        text: &str,
        vectors: QuestionVectors<'_>,
        k: usize,
        candidates: Candidates,
    ) -> Result<Vec<Hit>> {
        let (reg, p) = self.projection(name)?;
        ensure!(model == p.model, "model mismatch");
        ensure!(k > 0, "topK must be positive");
        let token = self.reader.cancellation.as_ref();
        let idx = reg.load(&p, token)?;
        let mut gate = Gate::default();
        let plan = idx.retrieval(candidates, text, p.grounded, &mut gate, token)?;
        idx.rank((&p).into(), vectors, k, plan, &mut gate, token)
    }
    /// All other anchors that included this source fact in their context.
    pub fn dependents(&self, name: &str, statement: &Statement) -> Result<Vec<Statement>> {
        let (reg, p) = self.projection(name)?;
        let idx = reg.load(&p, self.reader.cancellation.as_ref())?;
        let Ok(id) = idx
            .data
            .facts
            .binary_search_by_key(&statement.key(), Statement::key)
        else {
            return Ok(vec![]);
        };
        Ok(idx
            .data
            .dependencies
            .iter()
            .enumerate()
            .filter(|(_, refs)| refs.binary_search(&(id as u32)).is_ok())
            .map(|(n, _)| idx.data.facts[n].clone())
            .collect())
    }
}
fn visit(
    db: &Backend,
    root: Option<Page>,
    mut f: impl FnMut(Projection) -> Result<()>,
) -> Result<()> {
    Cache::reader(db).visit(
        db,
        Kind::Projections,
        root,
        &mut HashSet::new(),
        &mut |k, v| f(wire::decode(&k, &v)?),
    )
}
pub(super) fn verify(db: &Backend, root: Option<Page>) -> Result<()> {
    visit(db, root, |p| wire::read(db, &p, None).map(|_| ()))
}
pub(super) fn object_name(key: &[u8], b: &[u8]) -> Result<String> {
    Ok(wire::decode(key, b)?.object)
}

impl Database {
    /// Pin the ontology and atomically publish a projection of the current graph.
    pub fn put_projection(&self, id: &str, spec: ProjectionSpec<'_>) -> Result<IndexReport> {
        self.put_projection_with_encoding(id, spec, VectorEncoding::F32)
    }
    pub fn put_projection_with_encoding(
        &self,
        id: &str,
        spec: ProjectionSpec<'_>,
        encoding: VectorEncoding,
    ) -> Result<IndexReport> {
        let mut tx = self.begin(id)?;
        let tag: &[u8] = match encoding {
            VectorEncoding::F32 => b"triple-context-v2",
            VectorEncoding::Int8 => b"triple-context-int8-v1",
        };
        tx.record(tag, &serde_json::to_vec(&spec)?);
        tx.append_only = false;
        if tx.replay() {
            return Ok(IndexReport {
                commit: tx.commit()?,
                embedded: None,
                reused: None,
            });
        }
        let snapshot = self.read_snapshot(
            tx.lease.clone(),
            &tx.head,
            Target::Version(tx.base_version()),
        )?;
        let (p, index, embedded) = self.build_projection(&snapshot, &spec, encoding, || {
            self.read_snapshot(
                tx.lease.clone(),
                &tx.head,
                Target::Version(spec.ontology_version),
            )
        })?;
        self.publish_projection(tx, p, index, embedded)
    }
    fn build_projection(
        &self,
        snapshot: &Snapshot,
        spec: &ProjectionSpec<'_>,
        encoding: VectorEncoding,
        ontology: impl FnOnce() -> Result<Snapshot>,
    ) -> Result<(Projection, Index, usize)> {
        for iri in [spec.name, spec.graph, spec.ontology] {
            NamedNodeRef::new(iri)?;
        }
        let model = self.0.models.get(spec.model).context("unknown model")?;
        ensure!(
            snapshot
                .reader
                .catalog
                .graph_names()
                .any(|g| g == spec.graph),
            "unknown source graph"
        );
        let previous = match &snapshot.reader.projections {
            Some(r) => r.lookup(spec.name)?,
            None => None,
        };
        let mut prior_concepts = BTreeMap::new();
        let (old_schema, mut old) = if let Some(ref p) = previous {
            let mut idx = wire::read(&self.0, p, None)?;
            if p.model == spec.model
                && p.ontology == spec.ontology
                && p.ontology_version == spec.ontology_version
                && (p.encoding == encoding || p.encoding == VectorEncoding::F32)
            {
                prior_concepts = std::mem::take(&mut idx.concepts);
            }
            idx.split()
        } else {
            Default::default()
        };
        if let Some(ref p) = previous {
            if p.model != spec.model
                || (p.encoding == VectorEncoding::Int8 && encoding == VectorEncoding::F32)
            {
                old.clear()
            } else {
                ensure!(
                    model.dimensions() == p.dimensions,
                    "model dimension mismatch"
                );
                if encoding != p.encoding {
                    for row in old.values_mut().chain(prior_concepts.values_mut()) {
                        *row = VectorEncoding::from_f32_bytes(row);
                    }
                }
            }
        }
        let schema = if previous.as_ref().is_some_and(|p| {
            p.ontology == spec.ontology && p.ontology_version == spec.ontology_version
        }) {
            old_schema
        } else {
            let s = ontology()?;
            context::schema(&s.reader, spec.ontology)?
        };
        let p = Projection {
            name: spec.name.into(),
            graph: spec.graph.into(),
            ontology: spec.ontology.into(),
            ontology_version: spec.ontology_version,
            model: spec.model.into(),
            dimensions: model.dimensions(),
            encoding,
            triples: 0,
            vectors: 0,
            concepts: 0,
            grounded: previous.as_ref().is_some_and(|p| p.grounded),
            object: String::new(),
            bytes: 0,
            sha256: String::new(),
        };
        let (mut index, mut embedded) =
            Index::build(&snapshot.reader, &p, schema, old, &self.0, None)?;
        if p.grounded {
            index.concepts = prior_concepts;
            embedded += index.prepare_concepts(&p, &self.0)?;
        }
        Ok((p, index, embedded))
    }

    /// Convert the stored projection in a new snapshot, preserving every
    /// document, posting and source fingerprint. No model is required.
    pub fn quantize_projection(&self, id: &str, name: &str) -> Result<IndexReport> {
        let mut tx = self.begin(id)?;
        tx.record(b"quantize-triple-int8-v1", name.as_bytes());
        tx.append_only = false;
        if tx.replay() {
            return Ok(IndexReport {
                commit: tx.commit()?,
                embedded: None,
                reused: None,
            });
        }
        let snapshot = self.read_snapshot(
            tx.lease.clone(),
            &tx.head,
            Target::Version(tx.base_version()),
        )?;
        let (_, mut p) = snapshot.projection(name)?;
        ensure!(
            p.encoding == VectorEncoding::F32,
            "projection already quantized"
        );
        let mut index = wire::read(&self.0, &p, None)?;
        ensure!(
            source_key(&snapshot.reader, &p.graph) == index.source,
            "refresh changed projection before quantizing"
        );
        for row in index.vectors.iter_mut().chain(index.concepts.values_mut()) {
            *row = VectorEncoding::from_f32_bytes(row);
        }
        p.encoding = VectorEncoding::Int8;
        self.publish_projection(tx, p, index, 0)
    }

    fn publish_projection(
        &self,
        mut tx: super::Transaction,
        p: Projection,
        index: Index,
        embedded: usize,
    ) -> Result<IndexReport> {
        let reused = self.stage_projection(&mut tx, p, index, embedded)?;
        Ok(IndexReport {
            commit: tx.commit()?,
            embedded: Some(embedded),
            reused: Some(reused),
        })
    }
    fn stage_projection(
        &self,
        tx: &mut super::Transaction,
        mut p: Projection,
        index: Index,
        embedded: usize,
    ) -> Result<usize> {
        p.triples = index.data.facts.len();
        p.vectors = index.vectors.len();
        p.concepts = index.concepts.len();
        let bytes = wire::encode_index(&index, &p)?;
        drop(index);
        let blob = Blob::write(&self.0, DATA, bytes)?;
        p.object = blob.name;
        p.bytes = blob.bytes;
        p.sha256 = blob.digest;
        wire::read(&self.0, &p, None)?;
        tx.state.projections.insert(
            Bytes::copy_from_slice(p.name.as_bytes()),
            Some(wire::encode(&p)?),
        );
        Ok(p.vectors + p.concepts - embedded)
    }
    pub fn drop_projection(&self, id: &str, name: &str) -> Result<Commit> {
        let mut tx = self.begin(id)?;
        tx.record(b"drop-triple-projection-v1", name.as_bytes());
        tx.append_only = false;
        if !tx.replay() {
            Registry::open(&self.0, tx.state.projection_root())
                .context("no projections")?
                .get(name)?;
            tx.state
                .projections
                .insert(Bytes::copy_from_slice(name.as_bytes()), None);
        }
        tx.commit()
    }
}
/// Fingerprint the visible RDF index roots and SPO masks, independent of
/// placement in a pack. A change triggers a new mapping, never stale rows.
fn source_key(reader: &Reader, graph: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(graph.as_bytes());
    let catalog = &reader.catalog;
    for i in 0..catalog.segment_count() {
        if catalog
            .segment_graph(i)
            .is_none_or(|n| catalog.graph_name(n as usize) != graph)
        {
            continue;
        }
        for s in catalog.sections(i) {
            h.update(s.root().3);
            h.update(s.index(0).3);
            h.update(s.triples.to_le_bytes());
            match reader.deleted.get(i, s.start) {
                None => h.update(0u64.to_le_bytes()),
                Some(Mask::Owned(rows)) => {
                    h.update((rows.len() as u64).to_le_bytes());
                    for row in rows {
                        for v in row {
                            h.update(v.to_le_bytes());
                        }
                    }
                }
                Some(Mask::Binary(rows)) => {
                    h.update((rows.len() as u64).to_le_bytes());
                    for row in rows {
                        h.update(row);
                    }
                }
            }
        }
    }
    h.finalize().into()
}

impl super::GraphDatabase {
    pub fn put_projection_with_encoding(
        &self,
        id: &str,
        spec: ProjectionSpec<'_>,
        encoding: VectorEncoding,
    ) -> Result<IndexReport> {
        self.projection_edit(
            id,
            &serde_json::to_vec(&("create", &spec, encoding))?,
            |db, tx, snapshot| {
                let (p, index, embedded) =
                    db.build_projection(snapshot, &spec, encoding, || {
                        self.read(Some(spec.ontology_version))
                    })?;
                Ok((embedded, db.stage_projection(tx, p, index, embedded)?))
            },
        )
    }
    fn transform_projection(&self, id: &str, name: &str, ground: bool) -> Result<IndexReport> {
        self.projection_edit(
            id,
            &serde_json::to_vec(&("transform", name, ground))?,
            |db, tx, snapshot| {
                let (_, mut p) = snapshot.projection(name)?;
                let mut index = wire::read(&db.0, &p, None)?;
                ensure!(
                    source_key(&snapshot.reader, &p.graph) == index.source,
                    "refresh changed projection before transforming"
                );
                let embedded = if ground {
                    p.grounded = true;
                    index.prepare_concepts(&p, &db.0)?
                } else {
                    ensure!(
                        p.encoding == VectorEncoding::F32,
                        "projection already quantized"
                    );
                    for row in index.vectors.iter_mut().chain(index.concepts.values_mut()) {
                        *row = VectorEncoding::from_f32_bytes(row);
                    }
                    p.encoding = VectorEncoding::Int8;
                    0
                };
                Ok((embedded, db.stage_projection(tx, p, index, embedded)?))
            },
        )
    }
    pub fn quantize_projection(&self, id: &str, name: &str) -> Result<IndexReport> {
        self.transform_projection(id, name, false)
    }
    pub fn ground_projection(&self, id: &str, name: &str) -> Result<IndexReport> {
        self.transform_projection(id, name, true)
    }
    pub fn drop_projection(&self, id: &str, name: &str) -> Result<Commit> {
        Ok(self
            .projection_edit(
                id,
                &serde_json::to_vec(&("drop", name))?,
                |_, tx, snapshot| {
                    snapshot.projection(name)?;
                    tx.state
                        .projections
                        .insert(Bytes::copy_from_slice(name.as_bytes()), None);
                    Ok((0, 0))
                },
            )?
            .commit)
    }
}
