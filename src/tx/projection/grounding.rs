//! Opt-in semantic retrieval over a pinned projection. Only explicit RDF
//! statements can be hits. The ontology changes retrieval, never entailment.
use super::*;
use oxrdf::vocab::{rdf, rdfs};

impl Documents {
    // Index predicates and named classes in use, not the entire ontology.
    // The text depends only on the pinned schema and the concept IRI.
    pub(super) fn concept_texts(&self) -> BTreeMap<String, String> {
        let mut terms = BTreeSet::new();
        for t in &self.facts {
            if !matches!(
                t.predicate.as_ref(),
                rdfs::LABEL | rdfs::COMMENT | rdf::TYPE
            ) {
                terms.insert(&t.predicate);
            }
            if t.predicate == rdf::TYPE
                && let Term::NamedNode(class) = &t.object
            {
                terms.insert(class);
            }
        }
        let mut names = HashMap::<&NamedNode, BTreeSet<&str>>::new();
        let mut descriptions = HashMap::<&NamedNode, BTreeSet<&str>>::new();
        for t in &self.schema {
            let Term::NamedNode(n) = &t.subject else {
                continue;
            };
            if t.predicate == context::CHAIN {
                terms.insert(n);
            }
            if matches!(t.predicate.as_ref(), rdfs::DOMAIN | rdfs::RANGE)
                && terms.contains(n)
                && let Term::NamedNode(class) = &t.object
            {
                terms.insert(class);
            }
            if let Term::Literal(v) = &t.object {
                let dest = match t.predicate.as_ref() {
                    rdfs::LABEL => &mut names,
                    rdfs::COMMENT => &mut descriptions,
                    _ => continue,
                };
                if !v.value().trim().is_empty() {
                    dest.entry(n).or_default().insert(v.value().trim());
                }
            }
        }
        terms
            .into_iter()
            .map(|term| {
                let mut text = names
                    .get(term)
                    .map(|s| s.iter().copied().collect::<Vec<_>>().join(" / "))
                    .unwrap_or_else(|| verbalize::words(term));
                if let Some(notes) = descriptions.get(term) {
                    for note in notes {
                        text.push_str(". ");
                        text.push_str(note);
                    }
                }
                (term.as_str().to_owned(), text)
            })
            .collect()
    }
}

impl Snapshot {
    /// Exact passage-side model inputs keyed by ontology term IRI.
    pub fn projection_concepts(&self, name: &str) -> Result<BTreeMap<String, String>> {
        let (reg, p) = self.projection(name)?;
        Ok(reg
            .load(&p, self.reader.cancellation.as_ref())?
            .data
            .concept_texts())
    }
}
impl Index {
    pub(super) fn prepare_concepts(&mut self, p: &Projection, db: &Backend) -> Result<usize> {
        let inputs = self.data.concept_texts();
        self.concepts.retain(|iri, _| inputs.contains_key(iri));
        let missing: Vec<_> = inputs
            .iter()
            .filter(|(iri, _)| !self.concepts.contains_key(*iri))
            .collect();
        for batch in missing.chunks(64) {
            let m = db
                .models
                .get(&p.model)
                .context("model required for new ontology concepts")?;
            ensure!(m.dimensions() == p.dimensions, "model dimension mismatch");
            let texts: Vec<_> = batch.iter().map(|(_, t)| t.as_str()).collect();
            let rows = m.embed(&texts)?;
            ensure!(
                rows.len() == batch.len(),
                "incorrect ontology embedding count"
            );
            for ((iri, _), v) in batch.iter().zip(rows) {
                provider::norm(p.dimensions, &v)?;
                self.concepts.insert((*iri).clone(), p.encoding.pack(&v));
            }
        }
        Ok(missing.len())
    }
}
impl Database {
    /// Publish a new immutable version without re-embedding statements.
    pub fn ground_projection(&self, id: &str, name: &str) -> Result<IndexReport> {
        let mut tx = self.begin(id)?;
        tx.record(b"ground-triple-v1", name.as_bytes());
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
        let mut index = wire::read(&self.0, &p, None)?;
        ensure!(
            source_key(&snapshot.reader, &p.graph) == index.source,
            "refresh changed projection before grounding"
        );
        p.grounded = true;
        let embedded = index.prepare_concepts(&p, &self.0)?;
        self.publish_projection(tx, p, index, embedded)
    }
}

// Term numbers and document slots are valid only inside this immutable
// projection. Never compare a writer's section-local IDs across segments.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Alias {
    Generated(u32),
    Asserted(u32),
    AmbiguousGenerated,
    AmbiguousAsserted,
}
impl Alias {
    fn asserted(self) -> bool {
        matches!(self, Self::Asserted(_) | Self::AmbiguousAsserted)
    }
    fn merge(self, other: Self, prefer_labels: bool) -> Self {
        use Alias::*;
        if self == other {
            return self;
        }
        match (self, other) {
            (Asserted(a), Generated(b)) | (Generated(b), Asserted(a)) if a == b => Asserted(a),
            _ if prefer_labels && self.asserted() != other.asserted() => {
                if self.asserted() {
                    self
                } else {
                    other
                }
            }
            _ if self.asserted() || other.asserted() => AmbiguousAsserted,
            _ => AmbiguousGenerated,
        }
    }
}

#[derive(Default)]
pub(super) struct Links {
    aliases: HashMap<String, Alias>,
    prefer_labels: bool,
    soft: bool,
    postings: Vec<Vec<u32>>,
    // First occurrence of each node, encoded as a fact slot and an endpoint bit.
    endpoints: Vec<usize>,
    rows: Vec<u32>,
}
fn normalize(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}
fn label(p: &NamedNode) -> bool {
    matches!(
        p.as_str(),
        "http://www.w3.org/2000/01/rdf-schema#label"
            | "http://www.w3.org/2004/02/skos/core#prefLabel"
            | "http://www.w3.org/2004/02/skos/core#altLabel"
            | "http://xmlns.com/foaf/0.1/name"
            | "http://schema.org/name"
            | "https://schema.org/name"
    )
}
impl Links {
    fn alias(&mut self, name: &str, alias: Alias) {
        let name = normalize(name);
        if name.chars().count() < 3 || !name.chars().any(char::is_alphabetic) {
            return;
        }
        self.aliases
            .entry(name)
            .and_modify(|old| *old = old.merge(alias, self.prefer_labels))
            .or_insert(alias);
    }
    fn build(
        data: &Documents,
        token: Token<'_>,
        words: impl Fn(&NamedNode) -> String,
        prefer_labels: bool,
        soft: bool,
    ) -> Result<Self> {
        let mut links = Self {
            prefer_labels,
            soft,
            rows: vec![0; data.facts.len()],
            ..Self::default()
        };
        for (i, d) in data.documents.iter().enumerate() {
            for &id in &d.owners {
                links.rows[id as usize] = u32::try_from(i)?;
            }
        }
        let mut ids = HashMap::<&Term, u32>::new();
        for (i, t) in data.facts.iter().enumerate() {
            check(token)?;
            for (side, node) in [&t.subject, &t.object].into_iter().enumerate() {
                if matches!(node, Term::Literal(_)) || ids.contains_key(node) {
                    continue;
                }
                let id = u32::try_from(ids.len())?;
                ids.insert(node, id);
                links.postings.push(vec![]);
                links.endpoints.push(i * 2 + side);
                if let Term::NamedNode(n) = node {
                    links.alias(&words(n), Alias::Generated(id));
                }
            }
            if label(&t.predicate)
                && let Term::Literal(l) = &t.object
            {
                links.alias(l.value(), Alias::Asserted(ids[&t.subject]));
            }
        }
        for (i, refs) in data.dependencies.iter().enumerate() {
            check(token)?;
            let id = i as u32;
            for fact in std::iter::once(id).chain(refs.iter().copied()) {
                let t = &data.facts[fact as usize];
                for term in [&t.subject, &t.object] {
                    if let Some(&key) = ids.get(term) {
                        let list = &mut links.postings[key as usize];
                        if list.last() != Some(&id) {
                            list.push(id);
                        }
                    }
                }
            }
        }
        Ok(links)
    }
    // Match complete tokens, longest phrase first. A collision, unknown
    // name or disconnected set of mentions broadens retrieval.
    fn select<'a>(
        &'a self,
        text: &str,
        metrics: &mut VectorMetrics,
        mut spans: Option<&mut Vec<Span>>,
        weak: &mut Vec<&'a [u32]>,
    ) -> Option<Vec<(u32, u32)>> {
        let normalized = normalize(text);
        let mut words = normalized.as_str();
        let mut mentions = Vec::new();
        let mut hints = Vec::new();
        while !words.is_empty() {
            let mut best = None;
            for at in words
                .match_indices(' ')
                .map(|(i, _)| i)
                .chain([words.len()])
                .take(16)
            {
                if let Some(&found) = self.aliases.get(&words[..at]) {
                    best = Some((at, found));
                }
            }
            if let Some((end, alias)) = best {
                let start = normalized.len() - words.len();
                words = words[end..].trim_start();
                let id = match alias {
                    Alias::Asserted(id) => id,
                    Alias::Generated(id) if self.soft => {
                        if !hints.contains(&id) {
                            hints.push(id);
                        }
                        if mentions.len() + hints.len() > 8 {
                            return None;
                        }
                        continue;
                    }
                    Alias::Generated(_) if self.prefer_labels => continue,
                    Alias::Generated(id) => id,
                    Alias::AmbiguousAsserted | Alias::AmbiguousGenerated => return None,
                };
                if let Some(spans) = spans.as_mut() {
                    spans.push(Span {
                        start,
                        end: start + end,
                        id,
                    });
                }
                if !mentions.contains(&id) {
                    mentions.push(id)
                }
                if mentions.len() + hints.len() > 8 {
                    return None;
                }
            } else {
                words = words.split_once(' ').map_or("", |(_, rest)| rest);
            }
        }
        // Only exact labels participate in intersection and name masking.
        weak.extend(
            hints
                .iter()
                .filter(|id| !mentions.contains(id))
                .map(|&id| self.postings[id as usize].as_slice()),
        );
        metrics.weak_entities = weak.len() as u64;
        metrics.linked_entities = mentions.len() as u64;
        mentions.sort_unstable_by_key(|&id| self.postings[id as usize].len());
        let (&small, rest) = mentions.split_first()?;
        let mut picked: Vec<_> = self.postings[small as usize]
            .iter()
            .filter(|id| {
                rest.iter()
                    .all(|&n| self.postings[n as usize].binary_search(id).is_ok())
            })
            .map(|&id| (self.rows[id as usize], id))
            .collect();
        picked.sort_unstable();
        Some(picked)
    }
}

mod intent;
use intent::{Intent, Span};

impl Index {
    fn links(&self, token: Token<'_>) -> Result<&Links> {
        if let Some(x) = self.links.get() {
            return Ok(x);
        }
        let links = Links::build(&self.data, token, verbalize::words, true, true)?;
        Ok(self.links.get_or_init(|| links))
    }
    pub(super) fn retrieval<'a>(
        &'a self,
        mode: Candidates,
        text: &str,
        grounded: bool,
        gate: &mut Gate<'_>,
        token: Token<'_>,
    ) -> Result<Retrieval<'a>> {
        let mode = match mode {
            Candidates::Configured if grounded => Candidates::Grounded,
            Candidates::Configured => Candidates::All,
            other => other,
        };
        let matching = matches!(mode, Candidates::Matching | Candidates::Masked);
        let masked = matches!(mode, Candidates::MaskOnly | Candidates::Masked);
        let link =
            matching || masked || matches!(mode, Candidates::Grounded | Candidates::Entities);
        let semantic =
            matching || masked || matches!(mode, Candidates::Grounded | Candidates::Ontology);
        ensure!(
            !semantic || grounded,
            "run projection ground before ontology search"
        );
        let family = if link || semantic {
            Candidates::Auto
        } else {
            mode
        }
        .resolve(text, &self.data.facts);
        let mut selected = None;
        let mut intent = None;
        let mut weak = Vec::new();
        if link {
            let links = self.links(token)?;
            let mut spans = Vec::new();
            selected = links.select(
                text,
                &mut gate.metrics,
                (matching || masked).then_some(&mut spans),
                &mut weak,
            );
            if let Some(rows) = &mut selected {
                rows.retain(|&(_, id)| {
                    let t = &self.data.facts[id as usize];
                    family.accepts(t) && gate.keys.is_none_or(|k| k.accepts(t))
                });
                if rows.is_empty() {
                    selected = None;
                } else if rows.len() > 1 && !spans.is_empty() && family != Candidates::Labels {
                    intent = links.intent(&self.data, text, &spans, masked, token)?;
                }
            }
            if selected.is_none() {
                gate.metrics.entity_fallbacks = 1;
            }
        }
        Ok(Retrieval {
            intent,
            matching,
            masked,
            family,
            selected,
            weak,
            paths: if semantic {
                if let Some(saved) = self.paths.get() {
                    Some(saved)
                } else {
                    let paths = self.data.closed_paths(token)?;
                    Some(self.paths.get_or_init(|| paths))
                }
            } else {
                None
            },
            scores: HashMap::new(),
            index: self,
        })
    }
}

pub(super) struct Retrieval<'a> {
    intent: Option<Intent<'a>>,
    matching: bool,
    masked: bool,
    pub family: Candidates,
    pub selected: Option<Vec<(u32, u32)>>,
    weak: Vec<&'a [u32]>,
    paths: Option<&'a context::Paths>,
    scores: HashMap<&'a str, f64>,
    index: &'a Index,
}
impl<'a> Retrieval<'a> {
    pub(super) fn masked_question(&self) -> Option<&str> {
        self.intent
            .as_ref()
            .filter(|_| self.masked)
            .map(|i| i.mask.as_str())
    }

    pub(super) fn rerank(
        &mut self,
        ranked: &mut [super::Ranked],
        encoding: VectorEncoding,
        q: &[f32],
        norm: f64,
        metrics: &mut VectorMetrics,
        token: Token<'_>,
    ) -> Result<()> {
        if let Some(paths) = self.paths {
            self.semantic_scores(ranked, paths, encoding, (q, norm), metrics, token)?;
        }
        // Borrow the same sorted postings used by the hard intersection.
        // Apply only within the RDF scope, after scoring and before top K.
        if !self.weak.is_empty() {
            const BONUS: f64 = 0.02;
            for h in ranked.iter_mut() {
                check(token)?;
                let hits = self
                    .weak
                    .iter()
                    .filter(|ids| ids.binary_search(&h.id).is_ok())
                    .count();
                if hits > 0 {
                    metrics.boosted += 1;
                    h.score += BONUS * hits as f64 / self.weak.len() as f64;
                }
            }
            if metrics.boosted > 0 {
                for h in ranked {
                    h.score /= 1. + BONUS;
                }
            }
        }
        Ok(())
    }

    fn semantic_scores(
        &mut self,
        ranked: &mut [Ranked],
        paths: &'a context::Paths,
        encoding: VectorEncoding,
        (q, norm): (&[f32], f64),
        metrics: &mut VectorMetrics,
        token: Token<'_>,
    ) -> Result<()> {
        let mut semantic = |key: &'a str| -> Option<f64> {
            let v = self.index.concepts.get(key)?;
            Some(
                *self
                    .scores
                    .entry(key)
                    .or_insert_with(|| encoding.cosine(v, q, norm)),
            )
        };
        for hit in &mut *ranked {
            check(token)?;
            let t = &self.index.data.facts[hit.id as usize];
            let key = if t.predicate == rdf::TYPE
                && let Term::NamedNode(class) = &t.object
            {
                class.as_str()
            } else {
                t.predicate.as_str()
            };
            // Positive evidence only. A generic schema label matching less
            // well than a specific statement cannot lower its score.
            let direct = semantic(key).unwrap_or(hit.cosine);
            let mut support = (direct - hit.cosine).max(0.);
            let mut evidence = direct;
            if let Some(heads) = paths.get(&hit.id) {
                for witness in heads {
                    if let Some(s) = semantic(witness.head.as_str()) {
                        metrics.verified_paths += 1;
                        evidence = evidence.max(s);
                    }
                }
            }
            // A stronger chain interpretation only counts when both paths
            // have the same source and endpoint. Do not stack witnesses.
            support = support.max(evidence - direct);
            hit.score = (hit.cosine + 0.2 * support).min(1.0);
        }
        if self.matching
            && let Some(intent) = &self.intent
        {
            intent.apply(ranked, self.index, paths, &self.scores, metrics, token)?;
        }
        metrics.ontology_cosines = self.scores.len() as u64;
        Ok(())
    }
}

#[cfg(all(test, feature = "lateral"))]
#[path = "../../../benches/support/entity_links.rs"]
mod entity_links;
