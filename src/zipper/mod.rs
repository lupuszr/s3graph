//! Resumable, cost-aware traversal of explicit RDF snapshots.
//! The cursor lives in the caller. A score orders evidence, it is not a probability.
mod agent;
pub mod decision;
mod owl;
mod shapes;
pub use agent::{
    Deliberation, DeliberationTrace, DirectionStats, Exploration, ExplorationTrace, FactOperation,
    FactOptions, FactScope, FactSelection, FactVote, Navigation, OnDefer, Ontology, RecallTrace,
    RelationRanker, Routing,
};
pub use shapes::{ShapePolicy, Shapes, Validation};
pub(crate) mod probes;
mod semantic;
mod source;
mod walk;
use crate::{
    planner::{
        AnswerPlan, VectorMetrics,
        vector::answer::language::{Form, Language},
    },
    tx::projection::{Embedder, Hit, Statement},
};
use anyhow::{Context, Result, ensure};
use oxrdf::{
    NamedNode, Term,
    vocab::{rdf, rdfs},
};
use semantic::{Labels, Semantics};
use serde::Serialize;
pub(crate) use source::Gate;
pub use source::Source;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
pub use walk::GraphCursor;

/// Cumulative caps for a cursor. Each call to think supplies additional time.
#[derive(Clone, Copy, Debug)]
pub struct SearchBudget {
    pub max_gets: u64,
    pub max_bytes: u64,
    /// Retained RDF neighborhood payload and query vector, excluding the reader and model.
    pub max_memory: usize,
    pub max_embeddings: usize,
    pub max_depth: usize,
    pub max_probes: usize,
    pub fanout: usize,
    pub beam: usize,
    pub moves_per_embedding: usize,
}
impl Default for SearchBudget {
    fn default() -> Self {
        Self {
            max_gets: 256,
            max_bytes: 64 << 20,
            max_memory: 4 << 20,
            max_embeddings: 49,
            max_depth: 3,
            max_probes: 16,
            fanout: 64,
            beam: 32,
            moves_per_embedding: 7,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Cost {
    pub reads: u64,
    pub gets: u64,
    pub http: u64,
    pub bytes: u64,
    pub decoded: u64,
    pub embeddings: usize,
    pub probes: usize,
    pub retained: usize,
    pub cache_hits: usize,
    pub dropped: usize,
    pub truncated: usize,
    pub predicate_probes: usize,
    pub elapsed_us: u64,
    pub model_us: u64,
}
impl Cost {
    pub fn requests(&self) -> u64 {
        self.gets + self.http
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
pub enum Stop {
    #[error("thinking time exhausted")]
    Time,
    #[error("request budget exhausted")]
    Requests,
    #[error("byte budget exhausted")]
    Bytes,
    #[error("retained neighborhood budget exhausted")]
    Memory,
    #[error("exploration read allowance exhausted")]
    Exploration,
    #[error("verified direct answer")]
    Verified,
    #[error("probe budget exhausted")]
    Probes,
    #[error("no remaining moves within the search policy")]
    Drained,
    #[error("paused by caller")]
    Paused,
}
#[derive(Clone, Debug, Serialize)]
pub struct Edge {
    pub source: usize,
    #[serde(serialize_with = "iri")]
    pub graph: NamedNode,
    pub inverse: bool,
    pub statement: Statement,
}
fn iri<S: serde::Serializer>(n: &NamedNode, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(n.as_str())
}
impl Edge {
    pub fn end(&self) -> &Term {
        if self.inverse {
            &self.statement.subject
        } else {
            &self.statement.object
        }
    }
    fn bytes(&self) -> usize {
        let t = &self.statement;
        std::mem::size_of::<Edge>()
            + self.graph.as_str().len()
            + t.subject.to_string().len()
            + t.predicate.as_str().len()
            + t.object.to_string().len()
    }
}
#[derive(Clone, Debug)]
pub struct Answer {
    pub values: Vec<Term>,
    pub score: f64,
    /// One trail per value for traversal and cross-source results.
    /// Single-source verification uses the complete query in `sparql` instead.
    pub trails: Vec<Vec<Arc<Edge>>>,
    /// For a cross-source answer this is the terminal query. The trails
    /// retain the grounded prefix and identify each source.
    pub sparql: Option<String>,
}
#[derive(Clone, Debug)]
pub struct Progress {
    pub best: Option<Answer>,
    pub cost: Cost,
    pub stop: Stop,
    pub pending: usize,
}
#[derive(Hash, Eq, PartialEq, Clone)]
struct Key {
    predicate: Option<NamedNode>,
    source: usize,
    focus: NamedNode,
    inverse: bool,
}
#[derive(Clone)]
struct Path {
    root: NamedNode,
    trail: Vec<Arc<Edge>>,
    weight: f64,
}
impl Path {
    fn has(&self, node: &NamedNode) -> bool {
        &self.root == node
            || self
                .trail
                .iter()
                .any(|e| matches!(e.end(),Term::NamedNode(t) if t==node))
    }
}
#[derive(Clone)]
struct Move {
    key: Key,
    path: Path,
    utility: f64,
}
struct Pending {
    action: Move,
    items: Arc<[Arc<Edge>]>,
}
struct Learned<'a> {
    question: &'a crate::policy::Question<'a>,
    rank: bool,
    navigate: bool,
    shortlist: Vec<NamedNode>,
}
impl Path {
    fn steps(&self) -> Vec<crate::policy::Step> {
        self.trail
            .iter()
            .map(|e| crate::policy::Step {
                predicate: e.statement.predicate.clone(),
                inverse: e.inverse,
            })
            .collect()
    }
}
/// An in-memory continuation. Its immutable borrows keep local snapshots alive.
/// HTTP sources always repeat and check their explicit version.
pub struct SemanticZipper<'a> {
    question: &'a str,
    schema: &'a [Statement],
    hits: &'a [Hit],
    lang: Language<'a>,
    labels: Labels<'a>,
    semantics: Option<Semantics<'a>>,
    sources: Vec<Source<'a>>,
    budget: SearchBudget,
    cost: Cost,
    cache: HashMap<Key, Arc<[Arc<Edge>]>>,
    frontier: Vec<Move>,
    pending: Option<Pending>,
    learned: Option<Learned<'a>>,
    anchor_batch: Option<&'a crate::tx::projection::anchors::AnchorBatch<'a>>,
    prior: bool,
    selective: bool,
    original: Option<Arc<Answer>>,
    staged: Option<Arc<Answer>>,
    best: Option<Arc<Answer>>,
    begun: bool,
    sequence: usize,
    agent: Option<Box<agent::Explorer<'a>>>,
}
/// Question information available to the hand-written part of an autonomous walk.
/// The learned policy and decision provider always receive the original input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuestionFeatures {
    #[default]
    English,
    /// Only match a named endpoint's full token sequence from its IRI or RDF label.
    ExactNames,
    /// Use the frozen anchors, learned scores and model decisions without text features.
    None,
}

impl<'a> SemanticZipper<'a> {
    pub fn new(
        question: &'a str,
        schema: &'a [Statement],
        hits: &'a [Hit],
        sources: Vec<Source<'a>>,
        budget: SearchBudget,
    ) -> Result<Self> {
        Self::new_with_features(
            question,
            schema,
            hits,
            sources,
            budget,
            QuestionFeatures::English,
        )
    }
    /// Choose features before the initial frontier is ranked. Only English infers
    /// ASK or COUNT. Other modes project the RDF values reached by a candidate path.
    pub fn new_with_features(
        question: &'a str,
        schema: &'a [Statement],
        hits: &'a [Hit],
        sources: Vec<Source<'a>>,
        budget: SearchBudget,
        features: QuestionFeatures,
    ) -> Result<Self> {
        ensure!(
            !question.trim().is_empty() && !sources.is_empty(),
            "missing question or source"
        );
        ensure!(
            budget.fanout > 0
                && budget.fanout <= 4096
                && (1..=4096).contains(&budget.beam)
                && (1..=64).contains(&budget.max_depth)
                && sources.len() <= 64,
            "invalid traversal limits"
        );
        ensure!(
            hits.iter()
                .all(|h| h.score.is_finite() && h.graph == sources[0].graph.as_str()),
            "invalid or mixed anchors"
        );
        let lang = match features {
            QuestionFeatures::English => Language::new(question, schema, hits),
            QuestionFeatures::ExactNames => Language::exact_names(question, schema, hits),
            QuestionFeatures::None => Language::disabled(),
        };
        let labels = Labels::new(schema, hits);
        let mut z = Self {
            question,
            schema,
            hits,
            lang,
            labels,
            semantics: None,
            sources,
            budget,
            cost: Cost::default(),
            cache: HashMap::new(),
            frontier: vec![],
            pending: None,
            learned: None,
            anchor_batch: None,
            prior: false,
            selective: false,
            original: None,
            staged: None,
            best: None,
            begun: false,
            sequence: 0,
            agent: None,
        };
        let mut roots = HashSet::new();
        for h in hits {
            let t = &h.context.statement;
            for term in [&t.subject, &t.object] {
                if let Term::NamedNode(n) = term
                    && roots.insert(n)
                {
                    let weight = h.score.clamp(0., 1.) + 0.12 * z.lang.mention(term);
                    z.branch(
                        n,
                        &Path {
                            root: n.clone(),
                            trail: vec![],
                            weight,
                        },
                        weight,
                    );
                }
            }
        }
        Ok(z)
    }
    /// Add a known starting IRI. Terms reached through RDF never add new providers.
    pub fn focus(&mut self, node: NamedNode) {
        self.branch(
            &node,
            &Path {
                root: node.clone(),
                trail: vec![],
                weight: 1.,
            },
            1.1,
        );
    }
    /// Add alternative semantic roots from a ranked search, including after
    /// a pause. Obtain the hits from the same source snapshot. They guide
    /// navigation only. Every offered answer still requires verification.
    pub fn jump(&mut self, source: usize, hits: &[Hit]) -> Result<()> {
        ensure!(
            self.agent.is_some(),
            "semantic jumps require autonomous mode"
        );
        let scope = self.sources.get(source).context("unknown source")?;
        ensure!(
            hits.iter()
                .all(|h| h.graph == scope.graph.as_str() && h.score.is_finite()),
            "invalid jump anchors"
        );
        let mut seen = HashSet::new();
        for h in hits.iter().take(self.budget.beam) {
            let t = &h.context.statement;
            for term in [&t.subject, &t.object] {
                if let Term::NamedNode(n) = term
                    && seen.insert(n)
                {
                    let weight = h.score.clamp(0., 1.) + 0.12 * self.lang.mention(term);
                    self.branch(
                        n,
                        &Path {
                            root: n.clone(),
                            trail: vec![],
                            weight,
                        },
                        weight,
                    );
                }
            }
        }
        Ok(())
    }
    /// Let the cursor generate and verify its own paths. The ontology is
    /// reusable across questions on the same vocabulary snapshot.
    pub fn autonomous(mut self, ontology: &'a Ontology<'a>) -> Result<Self> {
        ensure!(
            !self.prior && !self.selective && !self.begun && self.agent.is_none(),
            "choose one search policy before traversal"
        );
        ensure!(
            std::ptr::eq(self.schema, ontology.schema) || self.schema == ontology.schema,
            "ontology snapshot mismatch"
        );
        self.agent = Some(Box::new(agent::Explorer::new(ontology)));
        Ok(self)
    }
    /// Opt in before the first step of an autonomous cursor. A predicate
    /// probe can recover an edge missing from a truncated neighborhood.
    pub fn with_policy(
        mut self,
        question: &'a crate::policy::Question<'a>,
        rank: bool,
        navigate: bool,
    ) -> Result<Self> {
        ensure!(
            !self.begun && self.agent.is_some() && self.learned.is_none(),
            "policy requires a fresh autonomous cursor"
        );
        ensure!(question.text() == self.question, "policy question mismatch");
        let shortlist = if navigate {
            question.shortlist()
        } else {
            vec![]
        };
        self.learned = Some(Learned {
            question,
            rank,
            navigate,
            shortlist,
        });
        Ok(self)
    }
    pub fn navigation(&self) -> Option<&Navigation> {
        self.agent.as_ref().map(|a| &a.stats)
    }
    pub(crate) fn with_anchors(
        mut self,
        batch: &'a crate::tx::projection::anchors::AnchorBatch<'a>,
    ) -> Result<Self> {
        self = self.with_planner()?;
        self.anchor_batch = Some(batch);
        Ok(self)
    }
    /// Run the native answer planner on the first local source as an incumbent.
    pub fn with_planner(mut self) -> Result<Self> {
        ensure!(
            self.lang.enabled,
            "the incumbent planner uses question heuristics"
        );
        ensure!(
            !self.begun && self.agent.is_none() && self.sources[0].reader().is_some(),
            "planner requires the first local source"
        );
        self.prior = true;
        Ok(self)
    }
    /// Only spend embedding calls on neighborhoods that can revise the current plan.
    /// This may change exploration order when compared with scoring every branch.
    pub fn selective(mut self) -> Self {
        self.selective = true;
        self
    }
    pub fn with_embeddings(
        mut self,
        query: &'a dyn Embedder,
        passage: &'a dyn Embedder,
    ) -> Result<Self> {
        ensure!(
            !self.begun
                && query.model() == passage.model()
                && query.dimensions() == passage.dimensions()
                && (1..=65536).contains(&query.dimensions()),
            "incompatible embedding providers"
        );
        self.semantics = Some(Semantics {
            query,
            passage,
            vector: None,
        });
        Ok(self)
    }
    /// Explicitly grant more uncached probes after a probe stop. Time alone
    /// never silently raises the request, byte, model or memory limits.
    pub fn grant_probes(&mut self, additional: usize) -> Result<()> {
        self.budget.max_probes = self
            .budget
            .max_probes
            .checked_add(additional)
            .context("probe budget overflow")?;
        Ok(())
    }
    pub fn neighborhood(
        &self,
        source: usize,
        focus: &NamedNode,
        inverse: bool,
    ) -> Option<&[Arc<Edge>]> {
        self.cache
            .get(&Key {
                predicate: None,
                source,
                focus: focus.clone(),
                inverse,
            })
            .map(AsRef::as_ref)
    }
    fn branch(&mut self, focus: &NamedNode, path: &Path, utility: f64) {
        if path.trail.len() >= self.budget.max_depth {
            return;
        }
        for source in 0..self.sources.len() {
            for inverse in [false, true] {
                let key = Key {
                    predicate: None,
                    source,
                    focus: focus.clone(),
                    inverse,
                };
                let utility = utility.max(0.001) * if inverse { 0.95 } else { 1. };
                // With cost-aware routing, rank unvisited moves by estimated
                // section fan-out. Reusing a retained neighborhood costs no I/O.
                let utility = if let Some(rd) = self.sources[source].reader()
                    && rd.expansion_reads.is_some()
                    && !self.cache.contains_key(&key)
                {
                    let count = probes::fanout(rd, &Term::NamedNode(focus.clone()), inverse);
                    if count == 0 {
                        continue;
                    }
                    utility / (1. + count as f64).sqrt()
                } else {
                    utility
                };
                let at = self.frontier.partition_point(|m| m.utility >= utility);
                if at < self.budget.beam {
                    self.frontier.insert(
                        at,
                        Move {
                            key,
                            path: path.clone(),
                            utility,
                        },
                    );
                }
                if self.frontier.len() > self.budget.beam || at >= self.budget.beam {
                    self.frontier.truncate(self.budget.beam);
                    self.cost.dropped += 1;
                }
            }
        }
    }
    fn next(&self) -> Option<usize> {
        // Every fourth move explores the best remaining path regardless of latency.
        let mut best = None;
        let mut score = f64::NEG_INFINITY;
        for (i, m) in self.frontier.iter().enumerate() {
            let source = &self.sources[m.key.source];
            let cached = self.cache.contains_key(&m.key);
            if !cached && source.http_source() && self.cost.requests() >= self.budget.max_gets {
                continue;
            }
            let us = if cached { 1. } else { source.estimate_us };
            let value = if self.sequence % 4 == 3 {
                m.utility
            } else {
                m.utility / (1. + us / 1000.).sqrt()
            };
            if value > score {
                best = Some(i);
                score = value
            }
        }
        best
    }
    fn incumbent(&mut self, deadline: Instant) -> Result<()> {
        let rd = self.sources[0].reader().unwrap();
        let plans = source::local(rd, deadline, &self.budget, &mut self.cost, || {
            if let Some(batch) = self.anchor_batch {
                return batch.plans(1, None, &mut VectorMetrics::default());
            }
            rd.answer_from_hits(
                self.question,
                self.hits,
                self.schema,
                &mut VectorMetrics::default(),
            )
        })?;
        if let Some(AnswerPlan {
            sparql,
            score,
            answers,
        }) = plans.into_iter().next()
        {
            self.original = Some(Arc::new(Answer {
                values: answers,
                score,
                trails: vec![],
                sparql: Some(sparql),
            }));
            self.staged = self.original.clone();
            if self.selective {
                self.frontier
                    .retain(|m| self.lang.mention(&Term::NamedNode(m.path.root.clone())) >= 1.);
            }
        }
        // These shapes require a complete SPARQL result, not one discovered path.
        if self.lang.form != Form::Select
            || self.lang.same
            || (self.selective
                && self
                    .original
                    .as_ref()
                    .is_some_and(|a| a.values.len() != 1 || self.lang.plural))
        {
            self.frontier.clear();
        }
        self.prior = false;
        Ok(())
    }
    fn targeted(&mut self, action: &Move, items: &[Arc<Edge>]) {
        let Some(learned) = self.learned.as_ref().filter(|l| l.navigate) else {
            return;
        };
        if action.key.predicate.is_some() {
            return;
        }
        let mut steps = action.path.steps();
        let mut best = None;
        for predicate in &learned.shortlist {
            if items.iter().any(|e| e.statement.predicate == *predicate)
                || steps.iter().any(|s| s.predicate == *predicate)
            {
                continue;
            }
            steps.push(crate::policy::Step {
                predicate: predicate.clone(),
                inverse: action.key.inverse,
            });
            let score = learned.question.adjustment(&steps, true);
            steps.pop();
            if score > 0. && best.is_none_or(|(_, s)| score > s) {
                best = Some((predicate, score));
            }
        }
        if let Some((p, score)) = best {
            let mut next = action.clone();
            next.key.predicate = Some(p.clone());
            next.utility += score;
            if self.cache.contains_key(&next.key) || self.frontier.iter().any(|m| m.key == next.key)
            {
                return;
            }
            let at = self.frontier.partition_point(|m| m.utility >= next.utility);
            if at < self.budget.beam {
                self.frontier.insert(at, next);
                self.frontier.truncate(self.budget.beam);
            }
        }
    }
    fn expand(&mut self, deadline: Instant) -> Result<()> {
        let i = self.next().context(Stop::Requests)?;
        let action = &self.frontier[i];
        let key = &action.key;
        let mut truncated = false;
        let items = if let Some(hit) = self.cache.get(key) {
            self.cost.cache_hits += 1;
            hit.clone()
        } else {
            ensure!(self.cost.probes < self.budget.max_probes, Stop::Probes);
            let now = Instant::now();
            let src = &mut self.sources[key.source];
            self.cost.probes += 1;
            self.cost.predicate_probes += usize::from(key.predicate.is_some());
            let mut rows = src.edges(key, None, deadline, &self.budget, &mut self.cost)?;
            src.estimate_us = 0.7 * src.estimate_us + 0.3 * now.elapsed().as_secs_f64() * 1e6;
            if rows.len() > self.budget.fanout {
                truncated = true;
                self.cost.truncated += 1;
                rows.truncate(self.budget.fanout);
            }
            let bytes = rows.iter().map(Edge::bytes).sum::<usize>()
                + std::mem::size_of::<Key>()
                + key.focus.as_str().len()
                + key.predicate.as_ref().map_or(0, |p| p.as_str().len());
            ensure!(
                bytes <= self.budget.max_memory.saturating_sub(self.cost.retained),
                Stop::Memory
            );
            self.cost.retained += bytes;
            let items: Arc<[Arc<Edge>]> = rows.into_iter().map(Arc::new).collect();
            self.cache.insert(key.clone(), items.clone());
            items
        };
        self.sequence += 1;
        let action = self.frontier.remove(i);
        if truncated {
            self.targeted(&action, &items)
        }
        self.pending = Some(Pending { action, items });
        Ok(())
    }
    fn improves(&self, action: &Move, edge: &Edge, score: f64) -> bool {
        if self.best.as_ref().is_some_and(|a| score <= a.score) {
            return false;
        }
        let Some(prev) = &self.original else {
            return true;
        };
        let plan = prev.sparql.as_ref().unwrap();
        // A sampled neighborhood cannot establish a complete plural result or
        // displace a verified join with a single unrelated edge.
        if self.lang.plural
            || prev.values.len() != 1
            || self
                .lang
                .mention(&Term::NamedNode(action.path.root.clone()))
                < 1.0
        {
            return false;
        }
        let p = &edge.statement.predicate;
        let explicit = !self.lang.evidence(p).is_empty();
        if action.path.trail.is_empty() {
            // Greater precision for an open-ended temporal question. Preserve
            // the RDF lexical form when both values already carry full dates.
            if self.lang.asks_for_date()
                && let Term::Literal(value) = edge.end()
                && matches!(
                    value.datatype(),
                    oxrdf::vocab::xsd::DATE | oxrdf::vocab::xsd::DATE_TIME
                )
                && !edge.inverse
                && self.lang.relation(p) > 0.
                && prev.values.len() == 1
                && let Term::Literal(old) = &prev.values[0]
                && (old.datatype() == oxrdf::vocab::xsd::G_YEAR
                    || old.value().parse::<u16>().is_ok())
            {
                return true;
            }
            // Require positive question evidence and a previous endpoint that
            // fails the expected answer type. Cosines alone are insufficient.
            return explicit && prev.values.iter().all(|t| !self.lang.compatible_answer(t));
        }
        // Extend a supported relation only if the next edge contributes fresh
        // evidence. A reverse edge may lead to a different, unrelated subject.
        let previous = action.path.trail.last().unwrap();
        let words = self.lang.evidence(p);
        !edge.inverse
            && !words.is_empty()
            && prev.values.contains(previous.end())
            && plan.contains(&previous.statement.predicate.to_string())
            && !action
                .path
                .trail
                .iter()
                .any(|e| words.is_subset(&self.lang.evidence(&e.statement.predicate)))
    }
    fn rank(&mut self, deadline: Instant) -> Result<()> {
        let Pending { action, items } = self.pending.as_ref().unwrap();
        let mut order = vec![];
        let mut scores = vec![0.; items.len()];
        let mut prior = HashSet::new();
        for e in &action.path.trail {
            prior.extend(self.lang.evidence(&e.statement.predicate));
        }
        for (i, e) in items.iter().enumerate() {
            let p = &e.statement.predicate;
            let t = e.end();
            if matches!(t, Term::BlankNode(_))
                || matches!(t,Term::NamedNode(n) if action.path.has(n))
            {
                continue;
            }
            let rel = self.lang.relation(p);
            if matches!(p.as_ref(), rdf::TYPE | rdfs::LABEL | rdfs::COMMENT) && rel == 0. {
                continue;
            }
            let repeated = !prior.is_empty() && self.lang.evidence(p).is_subset(&prior);
            scores[i] = action.path.weight + 0.11 * rel + self.lang.value(t)
                - 0.09 * self.lang.mention(t)
                - if repeated { 0.085 } else { 0. }
                - if e.inverse { 0.003 } else { 0. };
            order.push(i);
        }
        order.sort_by(|&i, &j| scores[j].total_cmp(&scores[i]));
        let mut region = 0.;
        // Compare the upper bound of the embedding bonus against the verified
        // answer before paying for any model inference.
        let eligible = !self.selective
            || order
                .iter()
                .take(self.budget.moves_per_embedding)
                .any(|&i| {
                    self.lang.compatible_answer(items[i].end())
                        && self.improves(action, &items[i], scores[i] + 0.48)
                });
        if eligible && let Some(semantic) = self.semantics.as_mut() {
            let q = usize::from(semantic.vector.is_none());
            let k = self.budget.moves_per_embedding.min(order.len()).min(
                self.budget
                    .max_embeddings
                    .saturating_sub(self.cost.embeddings + q + 1),
            );
            if k > 0
                && q * semantic.query.dimensions() * 4
                    <= self.budget.max_memory.saturating_sub(self.cost.retained)
            {
                let docs = self.labels.describe(&action.path, items, &order[..k]);
                let now = Instant::now();
                ensure!(now < deadline, Stop::Time);
                let sims = semantic.score(self.question, &docs, &mut self.cost, deadline);
                self.cost.model_us += now.elapsed().as_micros() as u64;
                let sims = sims?;
                region = sims[0];
                for (&i, &s) in order.iter().zip(&sims[1..]) {
                    scores[i] += 0.24 * (s - region);
                }
                order.sort_by(|&i, &j| scores[j].total_cmp(&scores[i]));
            }
        }
        let Pending { action, items } = self.pending.take().unwrap();
        // Group values of one predicate in this neighborhood. Never fabricate a
        // COUNT or a negative ASK from a bounded traversal.
        if self.lang.form == Form::Select
            && !self.lang.same
            && let Some(&i) = order
                .iter()
                .find(|&&i| self.lang.compatible_answer(items[i].end()))
            && self.improves(&action, &items[i], scores[i])
        {
            let mut values = vec![];
            let mut trails = vec![];
            for &j in &order {
                if items[j].statement.predicate == items[i].statement.predicate {
                    values.push(items[j].end().clone());
                    let mut trail = action.path.trail.clone();
                    trail.push(items[j].clone());
                    trails.push(trail);
                }
            }
            self.staged = Some(Arc::new(Answer {
                values,
                score: scores[i],
                trails,
                sparql: None,
            }));
        }
        for &i in order.iter().take(self.budget.beam) {
            let e = &items[i];
            if let Term::NamedNode(node) = e.end() {
                let rel = self.lang.relation(&e.statement.predicate);
                let mut trail = action.path.trail.clone();
                trail.push(e.clone());
                let path = Path {
                    root: action.path.root.clone(),
                    trail,
                    weight: action.path.weight + 0.08 * rel - 0.045,
                };
                let gain =
                    (scores[i] + 0.1 * region + 0.08 * rel) / (1. + 0.16 * path.trail.len() as f64);
                self.branch(node, &path, gain);
            }
        }
        Ok(())
    }
    /// Continue the same cursor. A synchronous call already in flight can overrun
    /// this cooperative deadline. The callback can pause after an improvement.
    pub fn stream(
        &mut self,
        time: Duration,
        mut on_answer: impl FnMut(&Answer, &Cost) -> bool,
    ) -> Result<Progress> {
        self.begun = true;
        let now = Instant::now();
        let deadline = now.checked_add(time).context("time budget overflow")?;
        let mut tick = now;
        let stop = loop {
            if !self.prior
                && self.frontier.is_empty()
                && self.pending.is_none()
                && self.staged.is_none()
                && !self.agent.as_ref().is_some_and(|a| a.waiting(self))
            {
                break Stop::Drained;
            }
            if Instant::now() >= deadline {
                break Stop::Time;
            }
            // A synchronous provider can return after the deadline. Keep that
            // answer for the next slice without replaying the model or the reads.
            if let Some(answer) = self.staged.take() {
                self.best = Some(answer.clone());
                if !on_answer(&answer, &self.cost) {
                    break Stop::Paused;
                }
                continue;
            }
            let result = if let Some(mut agent) = self.agent.take() {
                let result = agent.step(self, deadline);
                self.agent = Some(agent);
                result
            } else if self.prior {
                self.incumbent(deadline)
            } else if self.pending.is_some() {
                self.rank(deadline)
            } else {
                self.expand(deadline)
            };
            let current = Instant::now();
            self.cost.elapsed_us += (current - tick).as_micros() as u64;
            tick = current;
            if let Err(err) = result {
                if let Some(stop) = err.downcast_ref::<Stop>() {
                    break *stop;
                }
                if err
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(|e| e.is_timeout())
                {
                    break Stop::Time;
                }
                return Err(err);
            }
        };
        if matches!(
            stop,
            Stop::Exploration | Stop::Drained | Stop::Verified | Stop::Probes
        ) && let Some(a) = &mut self.agent
        {
            a.finish_recall(&mut self.best);
        }
        Ok(Progress {
            best: self.best.as_deref().cloned(),
            cost: self.cost,
            stop,
            pending: self.frontier.len()
                + usize::from(self.pending.is_some())
                + usize::from(self.staged.is_some())
                + usize::from(self.agent.as_ref().is_some_and(|a| a.waiting(self)))
                + usize::from(self.prior),
        })
    }
    pub fn think(&mut self, time: Duration) -> Result<Progress> {
        self.stream(time, |_, _| true)
    }
}
