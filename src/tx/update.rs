//! SPARQL Update over a private manifest. WHERE observes the complete
//! previous operation. Batches can stage changes while that reader stays frozen.
//! Deletions target only parts visible at the start of the operation.
use super::{Transaction, batch::Batch, manifest::Manifest};
use crate::spareval::{DeleteInsertQuad, QueryEvaluator, QueryableDataset};
use crate::{
    pack,
    reader::{Kind, Reader},
};
use anyhow::{Context, Result, bail, ensure};
use oxrdf::{BlankNode, NamedNode, Term};
use spargebra::{GraphUpdateOperation as Op, SparqlParser, algebra::GraphTarget};
use std::collections::{BTreeMap, HashMap};

type Changes = BTreeMap<String, Batch<String>>;
pub(super) const MAX_CHANGES: usize = 250_000;
// Only read-dependent operations and compaction stage intermediate batches.
// INSERT DATA keeps one ID array per graph for the entire operation.
const BATCH_BYTES: usize = 32 << 20;

struct Delta<'a> {
    tx: &'a mut Transaction,
    before: Option<&'a Reader>,
    inserts: Changes,
    deletes: Changes,
    count: usize,
    bytes: usize,
}
impl<'a> Delta<'a> {
    fn new(tx: &'a mut Transaction, before: Option<&'a Reader>) -> Self {
        // A later flush can delete a matching pre-operation row. Never
        // reuse it for an insert produced by this DELETE/INSERT WHERE.
        tx.append_only &= before.is_none();
        tx.pending.begin_operation();
        Self {
            tx,
            before,
            inserts: Changes::new(),
            deletes: Changes::new(),
            count: 0,
            bytes: 0,
        }
    }

    fn flush(&mut self) -> Result<()> {
        if !self.deletes.is_empty() {
            let before = self.before.context("missing pre-update snapshot")?;
            self.tx.work.erase(
                before,
                std::mem::take(&mut self.deletes),
                &mut self.tx.pending,
            )?;
        }
        self.tx.append(std::mem::take(&mut self.inserts))?;
        self.bytes = 0;
        Ok(())
    }

    fn add(&mut self, insert: bool, graph: String, row: [String; 3]) -> Result<()> {
        self.count += 1;
        ensure!(
            self.count <= MAX_CHANGES,
            super::RequestError::TooManyChanges
        );
        let changes = if insert {
            &mut self.inserts
        } else {
            &mut self.deletes
        };
        self.bytes += changes.entry(graph).or_default().push(row)?;
        if self.before.is_some() && self.bytes >= BATCH_BYTES {
            self.flush()?;
        }
        Ok(())
    }
}

impl Transaction {
    pub(super) fn append<G: AsRef<str>, T: AsRef<str> + Ord + std::hash::Hash>(
        &mut self,
        groups: impl IntoIterator<Item = (G, Batch<T>)>,
    ) -> Result<()> {
        self.write_batches(groups, false)
    }

    // Only standalone INSERT DATA and complete N-Quads documents can use
    // membership. A general update can still produce later mask edits.
    fn write_batches<G: AsRef<str>, T: AsRef<str> + Ord + std::hash::Hash>(
        &mut self,
        groups: impl IntoIterator<Item = (G, Batch<T>)>,
        indexed: bool,
    ) -> Result<()> {
        use super::manifest::Dedup;
        let target = super::DEFAULT_OBJECT_BYTES;
        // Only the historical full-manifest test codec lacks extents.
        #[cfg(test)]
        let target = if self.state.full_control { 1 } else { target };
        let groups: Vec<_> = groups.into_iter().collect();
        // A DELETE/INSERT WHERE can mask more rows in later flushes of the
        // same operation. Never elide inserts against that intermediate view.
        let dedup = if indexed && (self.state.indexed() || self.head.version == 0) {
            Dedup::Indexed(&mut self.state)
        } else if self.append_only && !groups.is_empty() {
            Dedup::Segments(
                self.state.existing(
                    &self.lease.backend,
                    &self.work,
                    groups
                        .iter()
                        .map(|(name, _)| name.as_ref().to_owned())
                        .collect(),
                )?,
            )
        } else {
            Dedup::Segments(Default::default())
        };
        let (bytes, triples) = self.work.append(
            &self.lease.backend,
            groups,
            target,
            dedup,
            &mut self.pending,
        )?;
        self.skipped_bytes += bytes;
        self.skipped_triples += triples;
        Ok(())
    }

    /// Append one N-Quads document atomically. Blank labels are scoped to
    /// this document, including labels shared by several named graphs.
    pub fn insert_nquads(&mut self, bytes: &[u8]) -> Result<()> {
        self.nquads(bytes, None).map(|_| ())
    }
    pub(super) fn nquads(
        &mut self,
        bytes: &[u8],
        filter: Option<&mut super::InsertFilter>,
    ) -> Result<usize> {
        ensure!(!self.failed, "transaction is aborted");
        self.record(b"nquads", bytes);
        if self.replay() {
            return Ok(0);
        }
        self.failed = true;
        let mut delta = Delta::new(self, None);
        let parser =
            oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads).rename_blank_nodes();
        for quad in parser.for_slice(bytes) {
            let q = quad.map_err(|_| super::RequestError::InvalidNQuads)?;
            let graph = match q.graph_name {
                oxrdf::GraphName::DefaultGraph => String::new(),
                oxrdf::GraphName::NamedNode(n) => n.into_string(),
                oxrdf::GraphName::BlankNode(_) => bail!(super::RequestError::BlankGraphName),
            };
            delta.add(
                true,
                graph,
                [
                    q.subject.to_string(),
                    q.predicate.to_string(),
                    q.object.to_string(),
                ],
            )?;
        }
        let skipped = if let Some(filter) = filter {
            filter.append(delta.tx, delta.inserts)?
        } else {
            delta.tx.write_batches(delta.inserts, true)?;
            0
        };
        self.failed = false;
        Ok(skipped)
    }

    // Single writers parse lazily after the receipt lookup. Groups can pass
    // an already parsed batch, still borrowing the original HTTP body.
    pub(super) fn apply_sparql<'a>(
        &mut self,
        text: &'a str,
        filter: Option<&mut super::InsertFilter>,
        parse: impl FnOnce() -> Result<Option<super::insert::Graphs<'a>>>,
    ) -> Result<usize> {
        ensure!(!self.failed, "transaction is aborted");
        self.record(b"update", text.as_bytes());
        if self.replay() {
            return Ok(0);
        }
        self.failed = true;
        let removed = if let Some(graphs) = parse()? {
            self.pending.begin_operation();
            if let Some(f) = filter {
                f.append(self, graphs)?
            } else {
                self.write_batches(graphs, true)?;
                0
            }
        } else {
            self.general_update(text)?;
            0
        };
        self.failed = false;
        Ok(removed)
    }

    /// Apply one atomic batch of small updates. Parse each document independently
    /// so prefixes, base IRIs and blank labels cannot leak into the next one.
    pub fn apply_batch(&mut self, updates: &[impl AsRef<str>]) -> Result<()> {
        ensure!(!self.failed, "transaction is aborted");
        self.failed = true;
        ensure!(!updates.is_empty(), super::RequestError::EmptyBatch);
        self.record(b"batch", &(updates.len() as u64).to_le_bytes());
        for doc in updates {
            self.record(b"document", doc.as_ref().as_bytes());
        }
        if !self.replay() {
            let parsed = updates
                .iter()
                .map(|doc| SparqlParser::new().parse_update(doc.as_ref()))
                .collect::<Result<Vec<_>, _>>()?;
            let ops = parsed.iter().flat_map(|u| &u.operations);
            if ops.clone().any(|op| !matches!(op, Op::InsertData { .. })) {
                self.state
                    .prepare_update(&self.lease.backend, &mut self.work, ops)?;
            }
            for update in parsed {
                self.execute_update(update)?;
            }
        }
        self.failed = false;
        Ok(())
    }

    fn general_update(&mut self, text: &str) -> Result<()> {
        let update = SparqlParser::new().parse_update(text)?;
        if update
            .operations
            .iter()
            .any(|op| !matches!(op, Op::InsertData { .. }))
        {
            self.state
                .prepare_update(&self.lease.backend, &mut self.work, &update.operations)?;
        }
        self.execute_update(update)
    }

    pub(super) fn execute_update(&mut self, update: spargebra::Update) -> Result<()> {
        for op in update.operations {
            self.append_only &= matches!(op, Op::InsertData { .. });
            match op {
                Op::InsertData { data } => {
                    let mut delta = Delta::new(self, None);
                    let mut blanks = HashMap::<BlankNode, BlankNode>::new();
                    let mut fresh = |t: Term| match t {
                        Term::BlankNode(b) => blanks.entry(b).or_default().to_string(),
                        t => t.to_string(),
                    };
                    for q in data {
                        let graph = match q.graph_name {
                            spargebra::term::GraphName::DefaultGraph => String::new(),
                            spargebra::term::GraphName::NamedNode(n) => n.into_string(),
                        };
                        delta.add(
                            true,
                            graph,
                            [
                                fresh(q.subject.into()),
                                q.predicate.to_string(),
                                fresh(q.object),
                            ],
                        )?;
                    }
                    delta.flush()?;
                }
                Op::DeleteData { data } => {
                    let reader = self.working_reader()?;
                    let mut delta = Delta::new(self, Some(&reader));
                    for q in data {
                        let graph = match q.graph_name {
                            spargebra::term::GraphName::DefaultGraph => String::new(),
                            spargebra::term::GraphName::NamedNode(n) => n.into_string(),
                        };
                        delta.add(
                            false,
                            graph,
                            [
                                q.subject.to_string(),
                                q.predicate.to_string(),
                                q.object.to_string(),
                            ],
                        )?;
                    }
                    delta.flush()?;
                }
                Op::DeleteInsert {
                    delete,
                    insert,
                    using,
                    pattern,
                } => {
                    let reader = self.working_reader()?;
                    let mut delta = Delta::new(self, Some(&reader));
                    // This reader owns its original masks and catalog. Staging
                    // later batches cannot affect WHERE or its blank nodes.
                    // spareval scopes template blanks per solution and applies
                    // the WITH / USING dataset only to the WHERE evaluation.
                    let evaluator = QueryEvaluator::new();
                    let changes = evaluator
                        .prepare_delete_insert(
                            delete,
                            insert,
                            update.base_iri.clone(),
                            using,
                            &pattern,
                        )
                        .execute(&reader)?;
                    for change in changes {
                        let (insert, q) = match change? {
                            DeleteInsertQuad::Delete(q) => (false, q),
                            DeleteInsertQuad::Insert(q) => (true, q),
                        };
                        let graph = match q.graph_name {
                            oxrdf::GraphName::DefaultGraph => String::new(),
                            oxrdf::GraphName::NamedNode(n) => n.into_string(),
                            oxrdf::GraphName::BlankNode(_) => bail!("graph names must be IRIs"),
                        };
                        delta.add(
                            insert,
                            graph,
                            [
                                q.subject.to_string(),
                                q.predicate.to_string(),
                                q.object.to_string(),
                            ],
                        )?;
                    }
                    delta.flush()?;
                }
                Op::Create { silent, graph } => {
                    ensure!(
                        silent || !self.work.graphs.iter().any(|g| g == graph.as_str()),
                        super::RequestError::GraphExists
                    );
                    self.work.graph(graph.as_str())?;
                }
                Op::Clear { graph, silent } => {
                    self.work.clear(graph, silent, false, &mut self.pending)?
                }
                Op::Drop { graph, silent } => {
                    self.work.clear(graph, silent, true, &mut self.pending)?
                }
                Op::Load { .. } => bail!(super::RequestError::UnsupportedLoad),
            }
        }
        Ok(())
    }

    pub(super) fn copy_graphs(&mut self, rd: &Reader) -> Result<()> {
        self.append_only = false;
        self.work.graphs = rd.catalog.graph_names().map(str::to_owned).collect();
        for name in std::iter::once("").chain(rd.catalog.graph_names()) {
            self.copy_graph(rd, name)?;
        }
        Ok(())
    }
    pub(super) fn copy_graph(&mut self, rd: &Reader, name: &str) -> Result<()> {
        let graph = if name.is_empty() {
            None
        } else {
            Some(Term::from(NamedNode::new(name)?))
        };
        let mut buffer = Batch::default();
        let mut bytes = 0;
        for q in rd.internal_quads_for_pattern(None, None, None, Some(graph.as_ref())) {
            let q = q?;
            let row = [
                q.subject.to_string(),
                q.predicate.to_string(),
                q.object.to_string(),
            ];
            bytes += buffer.push(row)?;
            if buffer.len() >= MAX_CHANGES || bytes >= BATCH_BYTES {
                self.append([(name, std::mem::take(&mut buffer))])?;
                bytes = 0;
            }
        }
        if buffer.len() != 0 {
            self.append([(name, buffer)])?
        }
        Ok(())
    }
}

impl Manifest {
    pub(super) fn clear(
        &mut self,
        target: GraphTarget,
        silent: bool,
        drop_name: bool,
        pending: &mut super::membership::Pending,
    ) -> Result<()> {
        match target {
            GraphTarget::DefaultGraph => {
                pending.clear("");
                self.parts.retain(|p| p.segment.graph_id.is_some());
            }
            GraphTarget::NamedGraphs | GraphTarget::AllGraphs => {
                let all = matches!(target, GraphTarget::AllGraphs);
                if all {
                    pending.clear("");
                }
                for g in &self.graphs {
                    pending.clear(g);
                }
                self.parts.retain(|p| !all && p.segment.graph_id.is_none());
                if drop_name {
                    self.graphs.clear()
                }
            }
            GraphTarget::NamedNode(n) => {
                let Some(i) = self.graphs.iter().position(|s| s == n.as_str()) else {
                    ensure!(silent, super::RequestError::UnknownGraph);
                    return Ok(());
                };
                pending.clear(n.as_str());
                self.parts.retain(|p| p.segment.graph_id != Some(i as u32));
                if drop_name {
                    self.graphs.remove(i);
                    for part in &mut self.parts {
                        if let Some(id) = &mut part.segment.graph_id
                            && *id > i as u32
                        {
                            *id -= 1
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn erase(
        &mut self,
        rd: &Reader,
        deletes: Changes,
        pending: &mut super::membership::Pending,
    ) -> Result<()> {
        let deletes: BTreeMap<_, _> = deletes
            .into_iter()
            .map(|(g, batch)| (g, batch.finish()))
            .collect();
        // SPARQL applies the whole delete template before the insert template.
        // A later batch must never erase inserts staged by this same operation.
        let original = self
            .parts
            .get_mut(..rd.catalog.segment_count())
            .context("pre-update manifest changed")?;
        for (i, part) in original.iter_mut().enumerate() {
            let name = part
                .segment
                .graph_id
                .map_or("", |g| self.graphs[g as usize].as_str());
            let Some((words, triples)) = deletes.get(name) else {
                continue;
            };
            let view = rd.section(i, rd.catalog.sections(i).next().context("empty part")?);
            let dict = view.dict()?;
            'row: for terms in triples {
                let mut ids = [0; 3];
                for (term, slot) in terms.iter().zip(&mut ids) {
                    let Some(id) = view.lookup(&dict, words[*term as usize].as_bytes())? else {
                        continue 'row;
                    };
                    *slot = id;
                }
                if part.deleted.contains(&ids) {
                    continue;
                }
                // All three terms can occur without this particular edge.
                for leaf in view.leaves(0, ids, ids)? {
                    let data = view.page(&leaf.pin, Kind::Index)?;
                    let (rows, tail) = data.as_chunks::<12>();
                    ensure!(
                        tail.is_empty() && !rows.is_empty() && pack::row(&rows[0]) == leaf.first,
                        "invalid SPO page"
                    );
                    if rows.binary_search_by_key(&ids, |r| pack::row(r)).is_ok() {
                        part.dirty |= part.deleted.insert(ids);
                        break;
                    }
                }
            }
        }
        for (graph, (terms, rows)) in deletes {
            pending.section(&graph, &terms, rows, false)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{query::Answer, tx::Database};

    #[test]
    fn a_later_delete_batch_cannot_mask_a_same_operation_insert() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        db.update("base", "INSERT DATA { <urn:s> <urn:p> <urn:o> }")?;
        let mut tx = db.begin("replace")?;
        let before = tx.reader()?;
        let mut delta = Delta::new(&mut tx, Some(&before));
        let row = ["<urn:s>", "<urn:p>", "<urn:o>"].map(String::from);
        delta.add(true, String::new(), row.clone())?;
        delta.flush()?;
        delta.add(false, String::new(), row)?;
        delta.flush()?;
        assert_eq!(delta.count, 2);
        let ask = "ASK { <urn:s> <urn:p> <urn:o> }";
        assert_eq!(tx.query(ask)?, Answer::Ask(true));
        tx.commit()?;
        assert_eq!(db.snapshot(None)?.query(ask)?, Answer::Ask(true));
        assert_eq!(db.activity(1)?.graphs[""].quads, Some(1));
        Ok(())
    }
}
