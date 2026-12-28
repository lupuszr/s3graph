//! Best-first search over directed predicate paths. A path proposes a graph
//! pattern, verified by query execution. Direct fact selection is a separate
//! operation over edges read from a pinned source.
mod decide;
mod deliberation;
pub use deliberation::{Deliberation, DeliberationTrace, RelationRanker};
mod directions;
mod recall;
use super::*;
use crate::tx::projection::iri_words;
pub use directions::{
    DirectionStats, Exploration, ExplorationTrace, FactOperation, FactOptions, FactScope,
    FactSelection, FactVote, OnDefer, Routing,
};
use oxrdf::NamedNodeRef;
pub use recall::RecallTrace;

pub(super) const MAX_VALUES: usize = 512;
const INVERSE: &str = "http://www.w3.org/2002/07/owl#inverseOf";

/// Schema hints used for ranking. They do not assert new RDF edges.
/// Build once per vocabulary revision and borrow from many cursors.
#[derive(Default)]
pub struct Ontology<'a> {
    pub(super) schema: &'a [Statement],
    domain: HashMap<&'a NamedNode, &'a NamedNode>,
    range: HashMap<&'a NamedNode, &'a NamedNode>,
    inverse: HashMap<&'a NamedNode, &'a NamedNode>,
    pub(super) rules: Option<Box<owl::Rules<'a>>>,
    pub(super) parents: HashMap<&'a NamedNode, Vec<&'a NamedNode>>,
}
impl<'a> Ontology<'a> {
    pub fn new(schema: &'a [Statement]) -> Self {
        let mut o = Self {
            schema,
            ..Default::default()
        };
        for t in schema {
            let (Term::NamedNode(s), Term::NamedNode(v)) = (&t.subject, &t.object) else {
                continue;
            };
            match t.predicate.as_ref() {
                rdfs::DOMAIN => {
                    o.domain.entry(s).or_insert(v);
                }
                rdfs::RANGE => {
                    o.range.entry(s).or_insert(v);
                }
                rdfs::SUB_CLASS_OF => o.parents.entry(s).or_default().push(v),
                p if p.as_str() == INVERSE => {
                    o.inverse.entry(s).or_insert(v);
                    o.inverse.entry(v).or_insert(s);
                }
                _ => {}
            }
        }
        o
    }
    fn endpoint(&self, p: &NamedNode, incoming: bool) -> Option<&'a NamedNode> {
        let (direct, opposite) = if incoming {
            (&self.domain, &self.range)
        } else {
            (&self.range, &self.domain)
        };
        direct
            .get(p)
            .or_else(|| opposite.get(self.inverse.get(p)?))
            .copied()
            .or_else(|| {
                self.property_consequences(p)
                    .into_iter()
                    .find_map(|(other, flip)| {
                        (if flip { opposite } else { direct }).get(other).copied()
                    })
            })
    }
    fn affinity(&self, z: &SemanticZipper<'_>, class: &NamedNode) -> f64 {
        if !z.lang.enabled {
            return 0.;
        }
        let mut pending = vec![class];
        let mut seen = HashSet::new();
        let mut weight = 0.0_f64;
        while let Some(t) = pending.pop() {
            if !seen.insert(t) {
                continue;
            }
            weight = weight.max(z.lang.relation(t));
            let label = z.labels.name(t).to_lowercase();
            let opener = z
                .question
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_lowercase();
            if matches!(
                (opener.as_str(), label.as_str()),
                ("who" | "whom", "person" | "human")
                    | ("where", "location" | "place")
                    | ("when", "date" | "date time")
            ) {
                weight = weight.max(1.);
            }
            if seen.len() >= 32 {
                break;
            }
            if let Some(parents) = self.parents.get(t) {
                pending.extend(parents.iter().take(32).copied())
            }
        }
        weight
    }
}

/// Cumulative decisions made by the autonomous policy.
#[derive(Default, Debug, Clone, Serialize)]
pub struct Navigation {
    pub direct_attempts: usize,
    pub direct_exits: usize,
    pub lazy_exits: usize,
    pub expanded: usize,
    pub followed: usize,
    pub backtracked: usize,
    pub jumped: usize,
    pub proposed: usize,
    pub verified: usize,
    pub rejected: usize,
    pub reranked: usize,
    pub policy_ranked: usize,
    pub policy_moves: usize,
    pub owl_edges: usize,
    pub owl_boosts: usize,
    pub owl_conflicts: usize,
    pub shape_checks: usize,
    pub shape_pass: usize,
    pub shape_violations: usize,
    pub shape_unknown: usize,
    pub shape_queries: usize,
}
#[derive(Clone)]
struct Proposal {
    source: usize,
    query: String,
    score: f64,
    path: Path,
    scored: bool,
    validate: bool,
    // A path through multiple providers is grounded up to the last provider.
    split: bool,
}

fn link(s: &str, p: NamedNodeRef<'_>, o: &str, inverse: bool) -> String {
    if inverse {
        format!("{o} {p} {s} . ")
    } else {
        format!("{s} {p} {o} . ")
    }
}
// A stored literal can already hold the requested number. Filtering a
// verified path must preserve the same projection as the original plan.
fn result_form(form: Form, endpoint: &Term) -> Form {
    match form {
        Form::Count if matches!(endpoint, Term::Literal(_)) => Form::Select,
        _ => form,
    }
}
fn pattern(z: &SemanticZipper<'_>, path: &Path) -> Option<(String, bool)> {
    let last = path.trail.last()?;
    let source = last.source;
    let split = path.trail.iter().any(|e| e.source != source);
    let form = z.lang.form;
    // A count or boolean across distinct snapshots needs a federated join.
    if split && form != Form::Select {
        return None;
    }
    if form == Form::Ask
        && !z.lang.grounded_ask(
            &path.root,
            last.end(),
            path.trail.iter().map(|e| &e.statement.predicate),
        )
    {
        return None;
    }
    let mut subject = path.root.to_string();
    let mut body = String::new();
    for (i, e) in path.trail.iter().enumerate() {
        if split && i + 1 < path.trail.len() {
            subject = e.end().to_string();
            continue;
        }
        let object = if i + 1 < path.trail.len() {
            format!("?v{i}")
        } else if form == Form::Ask {
            e.end().to_string()
        } else {
            "?item".into()
        };
        body.push_str(&link(
            &subject,
            e.statement.predicate.as_ref(),
            &object,
            e.inverse,
        ));
        subject = object;
    }
    let graph = &z.sources[source].graph;
    let body = format!("GRAPH {graph} {{ {body}}}");
    let q = match result_form(form, last.end()) {
        Form::Ask => format!("ASK WHERE {{ {body} }}"),
        Form::Count => {
            format!("SELECT (COUNT(DISTINCT ?item) AS ?answer) WHERE {{ {body} }}")
        }
        Form::Select => format!(
            "SELECT DISTINCT (?item AS ?answer) WHERE {{ {body} }} LIMIT {}",
            MAX_VALUES + 1
        ),
    };
    (q.len() <= 32768).then_some((q, split))
}

pub(super) struct Explorer<'a> {
    recall: Option<Box<recall::Recall>>,
    directions: Option<directions::Directions<'a>>,
    guide: Option<decide::Guide<'a>>,
    schema: &'a Ontology<'a>,
    pub(super) shapes: Option<(&'a Shapes, ShapePolicy)>,
    pub(super) stats: Navigation,
    queue: Vec<Proposal>,
    tried: HashSet<(usize, String)>,
    seeded: bool,
    last_path: Option<Path>,
    rerank_due: bool,
    winner: Option<Proposal>,
    // Only retain displaced paths for an explicit decision after the walk.
    previous: Option<Vec<Proposal>>,
}
impl<'a> Explorer<'a> {
    pub(super) fn new(schema: &'a Ontology<'a>) -> Self {
        Self {
            schema,
            recall: None,
            shapes: None,
            stats: Navigation::default(),
            queue: vec![],
            tried: HashSet::new(),
            directions: None,
            guide: None,
            seeded: false,
            last_path: None,
            rerank_due: false,
            winner: None,
            previous: None,
        }
    }
    fn priority(a: &Proposal, b: &Proposal) -> std::cmp::Ordering {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.query.cmp(&b.query))
    }
    fn offer(&mut self, z: &SemanticZipper<'_>, path: &Path, score: f64) {
        let Some((query, split)) = pattern(z, path) else {
            return;
        };
        let score = score + self.recall.as_ref().map_or(0., |r| r.preview(z, path));
        let source = path.trail.last().unwrap().source;
        let key = (source, query);
        if self.tried.contains(&key) {
            return;
        }
        let query = key.1;
        if let Some(pos) = self
            .queue
            .iter()
            .position(|a| a.source == source && a.query == query)
        {
            if self.queue[pos].score >= score || self.queue[pos].scored {
                return;
            }
            self.queue.remove(pos);
        }
        let validate = self.shapes.is_some_and(|(shapes, policy)| {
            if z.lang.form != Form::Select {
                return false;
            }
            if policy != ShapePolicy::Grounded {
                return true;
            }
            // A well-formed value cannot justify an unrelated relation.
            let last = path.trail.last().unwrap();
            shapes.targets_edge(last)
                && !z
                    .lang
                    .evidence(&last.statement.predicate)
                    .is_subset(&z.lang.evidence(&path.root))
        });
        let p = Proposal {
            validate,
            source,
            query,
            score,
            path: path.clone(),
            scored: false,
            split,
        };
        let i = self
            .queue
            .partition_point(|a| Self::priority(a, &p).is_lt());
        if i < z.budget.beam {
            self.stats.proposed += 1;
            self.queue.insert(i, p);
            self.queue.truncate(z.budget.beam);
        }
    }
    fn relation(&mut self, z: &SemanticZipper<'_>, edge: &Edge) -> f64 {
        let p = &edge.statement.predicate;
        let mut result = z.lang.relation(p).max(z.lang.role_match(p));
        if let Some(inv) = self.schema.inverse.get(p) {
            result = result.max(z.lang.relation(inv) * 0.92);
        }
        let base = result;
        let consequences = self.schema.property_consequences(p);
        self.stats.owl_edges += usize::from(!consequences.is_empty());
        for (other, _) in consequences {
            let lexical = z.lang.relation(other).max(z.lang.role_match(other));
            result = result.max(lexical * 0.92);
        }
        self.stats.owl_boosts += usize::from(result > base);
        result
    }
    // Score an oriented path, independent of any earlier planner result.
    fn consider(
        &mut self,
        z: &SemanticZipper<'_>,
        path: &Path,
        e: Arc<Edge>,
        seed: f64,
    ) -> Option<Path> {
        let end = e.end();
        if matches!(end, Term::BlankNode(_)) || matches!(end,Term::NamedNode(n) if path.has(n)) {
            return None;
        }
        let p = &e.statement.predicate;
        let rel = self.relation(z, &e);
        if rel == 0. && matches!(p.as_ref(), rdf::TYPE | rdfs::LABEL | rdfs::COMMENT) {
            return None;
        }
        let evidence = z.lang.evidence(p);
        let fresh = !evidence.is_empty()
            && !path
                .trail
                .iter()
                .any(|a| evidence.is_subset(&z.lang.evidence(&a.statement.predicate)));
        let mut topical = rel;
        if !path.trail.is_empty() && !fresh {
            topical *= 0.25;
        }
        let target = self.schema.endpoint(p, e.inverse);
        let affinity = target.map_or(0., |t| self.schema.affinity(z, t));
        let mention = z.lang.mention(end);
        let mut score = path.weight + 0.24 * topical + 0.11 * affinity + z.lang.value(end) + seed;
        if self.schema.rules.is_some()
            && let Some(prev) = path.trail.last()
            && let (Some(a), Some(b)) = (
                self.schema
                    .endpoint(&prev.statement.predicate, prev.inverse),
                self.schema.endpoint(p, !e.inverse),
            )
        {
            if self.schema.disjoint(a, b) {
                self.stats.owl_conflicts += 1;
                score -= 0.20;
            } else if self.schema.subclass_of(a, b) {
                score += 0.05;
            }
        }
        if z.lang.form == Form::Ask {
            score += 0.12 * mention
        } else {
            score -= 0.15 * mention
        }
        if z.lang.enabled && e.inverse {
            score -= 0.022;
        }
        // A passive property names the agent at its object. Reversing it
        // answers a different question about the named agent's actions.
        if z.lang.enabled
            && e.inverse
            && iri_words(p).to_lowercase().ends_with(" by")
            && z.question.to_lowercase().starts_with("who ")
        {
            score -= 0.11;
        }
        if z.lang.enabled
            && let Term::Literal(l) = end
        {
            if z.lang.asks_for_date()
                && matches!(
                    l.datatype(),
                    oxrdf::vocab::xsd::DATE | oxrdf::vocab::xsd::DATE_TIME
                )
            {
                score += 0.09;
            }
            if l.value().len() > 240 && rel < 0.7 {
                score -= 0.16;
            }
        }
        if !path.trail.is_empty() && !fresh {
            score -= 0.10;
        }
        let mut trail = path.trail.clone();
        trail.push(e.clone());
        let next = Path {
            root: path.root.clone(),
            trail,
            weight: path.weight + 0.105 * topical - 0.074,
        };
        if let Some(policy) = &z.learned
            && policy.rank
        {
            let delta = policy.question.adjustment(&next.steps(), false);
            score += delta;
            self.stats.policy_ranked += usize::from(delta != 0.);
        }
        self.offer(z, &next, score);
        Some(next)
    }
    fn seed(&mut self, z: &SemanticZipper<'_>) {
        for (idx, h) in z.hits.iter().enumerate() {
            let t = &h.context.statement;
            for (inverse, root) in [(false, &t.subject), (true, &t.object)] {
                let Term::NamedNode(node) = root else {
                    continue;
                };
                let mention = z.lang.mention(root);
                let weight = h.score.clamp(0., 1.) + 0.22 * mention;
                let edge = Arc::new(Edge {
                    source: 0,
                    graph: z.sources[0].graph.clone(),
                    inverse,
                    statement: t.clone(),
                });
                self.consider(
                    z,
                    &Path {
                        root: node.clone(),
                        trail: vec![],
                        weight,
                    },
                    edge,
                    0.025 / (1. + idx as f64),
                );
            }
        }
        self.seeded = true;
    }
    fn absorb(&mut self, z: &mut SemanticZipper<'_>) {
        let Pending { action, items } = z.pending.take().unwrap();
        let mut path = action.path;
        if path.trail.is_empty() {
            path.weight += 0.10 * z.lang.mention(&Term::NamedNode(path.root.clone()));
        }
        if let Some(prev) = &self.last_path {
            if prev.root != path.root {
                self.stats.jumped += 1;
            } else if path.trail.len() < prev.trail.len()
                || prev
                    .trail
                    .iter()
                    .zip(&path.trail)
                    .any(|(a, b)| !Arc::ptr_eq(a, b))
            {
                self.stats.backtracked += 1;
            }
        }
        if !path.trail.is_empty() {
            self.stats.followed += 1;
        }
        self.stats.expanded += 1;
        let bonus = self.directions.as_mut().map_or(0., |d| d.bonus());
        for e in items.iter() {
            if let Some(next) = self.consider(z, &path, e.clone(), bonus)
                && let Term::NamedNode(node) = e.end()
            {
                // Priority affects the frontier only, never the score of a descendant.
                let mut gain = next.weight / (1. + 0.13 * next.trail.len() as f64);
                if let Some(policy) = &z.learned
                    && policy.navigate
                {
                    let delta = policy.question.adjustment(&next.steps(), true);
                    gain += delta;
                    self.stats.policy_moves += usize::from(delta != 0.);
                }
                z.branch(node, &next, gain);
            }
        }
        self.last_path = Some(path);
        self.rerank_due = matches!(self.stats.expanded, 2 | 8 | 32 | 128) || z.frontier.is_empty();
    }
    fn describe(&self, z: &SemanticZipper<'_>, proposal: &Proposal) -> String {
        let mut text = String::new();
        for edge in &proposal.path.trail {
            let p = &edge.statement.predicate;
            text.push_str(&z.labels.fact(edge));
            if let Some(class) = self.schema.endpoint(p, edge.inverse) {
                text.push_str(&format!(" Target type {}.", z.labels.name(class)));
            }
            if let Some(inv) = self.schema.inverse.get(p) {
                text.push_str(&format!(" Inverse {}.", z.labels.name(inv)));
            }
            text.push(' ');
        }
        text
    }
    // Keep the previous winner in the competition. Relevance is relative to
    // the contextual neighborhood and affects the next moves as well.
    fn rerank(&mut self, z: &mut SemanticZipper<'_>, deadline: Instant) -> Result<()> {
        self.rerank_due = false;
        let Some(model) = z.semantics.as_ref() else {
            return Ok(());
        };
        let query = usize::from(model.vector.is_none());
        let available = z
            .budget
            .max_embeddings
            .saturating_sub(z.cost.embeddings + query + 1);
        let cap = z.budget.moves_per_embedding.min(available);
        if cap == 0
            || query * model.query.dimensions() * 4
                > z.budget.max_memory.saturating_sub(z.cost.retained)
        {
            return Ok(());
        }
        let mut refs = Vec::new();
        // Once the winner has been scored, a new batch can only change the
        // answer if at least one unscored proposal is within the maximum bonus.
        if self.winner.as_ref().is_some_and(|w| {
            w.scored
                && !self
                    .queue
                    .iter()
                    .any(|p| !p.scored && p.score + 0.20 + self.shape_margin(p) > w.score)
        }) {
            return Ok(());
        }
        if self.winner.as_ref().is_some_and(|w| !w.scored) {
            refs.push(None);
        }
        for (i, candidate) in self.queue.iter().enumerate() {
            if refs.len() >= cap {
                break;
            }
            if !candidate.scored {
                refs.push(Some(i));
            }
        }
        if refs.is_empty() {
            return Ok(());
        }
        let mut docs = vec![String::new()];
        for idx in &refs {
            let candidate = match idx {
                Some(i) => &self.queue[*i],
                None => self.winner.as_ref().unwrap(),
            };
            docs.push(self.describe(z, candidate));
        }
        docs[0] = docs
            .iter()
            .skip(1)
            .take(4)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        let now = Instant::now();
        self.rerank_due = true;
        ensure!(now < deadline, Stop::Time);
        let sims = z
            .semantics
            .as_mut()
            .unwrap()
            .score(z.question, &docs, &mut z.cost, deadline);
        z.cost.model_us += now.elapsed().as_micros() as u64;
        let sims = sims?;
        self.rerank_due = false;
        self.stats.reranked += refs.len();
        for (idx, sim) in refs.into_iter().zip(&sims[1..]) {
            let p = match idx {
                Some(i) => &mut self.queue[i],
                None => self.winner.as_mut().unwrap(),
            };
            let shift = (1.6 * (sim - sims[0])).clamp(-0.20, 0.20);
            p.score += shift;
            p.scored = true;
            if idx.is_none()
                && let Some(best) = z.best.as_mut()
            {
                Arc::make_mut(best).score = p.score;
            }
            for m in &mut z.frontier {
                // Reward a semantic jump into an alternative root as well as
                // following the corresponding edge inside its neighborhood.
                if m.path.trail.is_empty()
                    && m.path.root == p.path.root
                    && m.key.source == p.source
                    && m.key.inverse == p.path.trail[0].inverse
                {
                    m.utility = (m.utility + shift).max(0.001);
                }
                if m.path.root == p.path.root
                    && m.path.trail.len() == p.path.trail.len()
                    && m.path.trail.iter().zip(&p.path.trail).all(|(a, b)| {
                        a.inverse == b.inverse
                            && a.statement.predicate == b.statement.predicate
                            && a.source == b.source
                    })
                {
                    m.utility = (m.utility + shift).max(0.001);
                }
            }
        }
        z.frontier.sort_by(|a, b| b.utility.total_cmp(&a.utility));
        self.queue.sort_by(Self::priority);
        Ok(())
    }
    fn shape_margin(&self, p: &Proposal) -> f64 {
        if p.validate
            && matches!(
                self.shapes,
                Some((_, ShapePolicy::Advisory | ShapePolicy::Grounded))
            )
        {
            0.06
        } else {
            0.
        }
    }
    fn next_proposal(&self, z: &SemanticZipper<'_>) -> Option<usize> {
        if self.tried.len() >= z.budget.beam {
            return None;
        }
        self.queue.iter().position(|p| {
            self.winner
                .as_ref()
                .is_none_or(|w| p.score + self.shape_margin(p) > w.score)
        })
    }
    fn ready(&self, z: &SemanticZipper<'_>) -> bool {
        self.next_proposal(z).is_some()
    }
    pub(super) fn waiting(&self, z: &SemanticZipper<'_>) -> bool {
        !self.seeded
            || self.rerank_due
            || self.due(z)
            || self.ready(z)
            || self.directions.as_ref().is_some_and(|d| d.waiting())
    }
    fn verify(&mut self, z: &mut SemanticZipper<'_>, deadline: Instant) -> Result<()> {
        let index = self.next_proposal(z).context("no pending verification")?;
        self.verify_at(z, deadline, index, false)
    }
    fn verify_at(
        &mut self,
        z: &mut SemanticZipper<'_>,
        deadline: Instant,
        index: usize,
        selected: bool,
    ) -> Result<()> {
        let p = &self.queue[index];
        let values = z.sources[p.source].verify(&p.query, deadline, &z.budget, &mut z.cost)?;
        // Do not remove a pending proposal if its validation is interrupted.
        let mut change = 0.;
        let mut reject = false;
        if let Some((shapes, policy)) = self.shapes
            && p.validate
            && !values.is_empty()
            && values.len() <= MAX_VALUES
            && !values.iter().any(|v| matches!(v, Term::BlankNode(_)))
        {
            let state = shapes::Check {
                schema: self.schema,
                source: &z.sources[p.source],
                deadline,
                budget: &z.budget,
                cost: &mut z.cost,
                stats: &mut self.stats,
                strict: policy == ShapePolicy::Strict,
            }
            .validate(shapes, p.path.trail.last().unwrap(), &values)?;
            match state {
                Validation::Conforms => {
                    self.stats.shape_pass += 1;
                    change = self.shape_margin(p);
                }
                Validation::Violation => {
                    self.stats.shape_violations += 1;
                    reject = policy == ShapePolicy::Strict;
                    change = -0.15;
                }
                Validation::Unknown => {
                    self.stats.shape_unknown += 1;
                    reject = policy == ShapePolicy::Strict;
                }
                Validation::NotApplicable => reject = policy == ShapePolicy::Strict,
            }
        }
        let mut p = self.queue.remove(index);
        p.score += change;
        self.stats.verified += 1;
        self.tried.insert((p.source, p.query.clone()));
        if reject
            || values.is_empty()
            || values.len() > MAX_VALUES
            || values.iter().any(|v| matches!(v, Term::BlankNode(_)))
        {
            self.stats.rejected += 1;
            return Ok(());
        }
        if let Some(r) = &mut self.recall {
            r.verified(z, &mut p, &values);
        }
        let loses = !selected && self.winner.as_ref().is_some_and(|w| p.score <= w.score);
        if loses && !self.recall.as_ref().is_some_and(|r| r.keep || r.capture) {
            self.remember(z, p);
            return Ok(());
        }
        let mut trails = Vec::new();
        if p.split {
            let mut prefix = p.path.trail.clone();
            let last = prefix.pop().unwrap();
            for t in &values {
                let mut edge = last.as_ref().clone();
                if edge.inverse {
                    edge.statement.subject = t.clone()
                } else {
                    edge.statement.object = t.clone()
                }
                let mut trail = prefix.clone();
                trail.push(Arc::new(edge));
                trails.push(trail);
            }
        }
        let answer = Arc::new(Answer {
            values,
            score: p.score,
            sparql: Some(p.query.clone()),
            trails,
        });
        if let Some(r) = &mut self.recall {
            r.remember(z, &p, &answer);
        }
        if loses {
            self.remember(z, p);
            return Ok(());
        }
        z.staged = Some(answer);
        if let Some(old) = self.winner.replace(p)
            && !selected
        {
            self.remember(z, old);
        }
        Ok(())
    }
    pub(super) fn step(&mut self, z: &mut SemanticZipper<'_>, deadline: Instant) -> Result<()> {
        if !self.seeded {
            self.seed(z);
        } else if z.pending.is_some() {
            self.absorb(z);
        } else if self.rerank_due {
            self.rerank(z, deadline)?;
        } else if self.due(z) {
            self.decide(z, deadline)?;
        } else if let Some(i) = self.challenger(z) {
            self.verify_at(z, deadline, i, false)?;
            self.recall.as_mut().unwrap().trace.extra_checks += 1;
        } else if self.verified_exit(z) {
            return Err(Stop::Verified.into());
        } else if let Some(i) = self.direct_candidate(z) {
            self.verify_at(z, deadline, i, false)?;
            self.stats.direct_attempts += 1;
        } else if self.steer(z, deadline)? {
            // A bounded, learned move consumed this turn.
        } else if self.ready(z) {
            self.verify(z, deadline)?;
        } else if let Some(d) = &mut self.directions {
            d.step(z, self.schema, deadline)?;
            if let Some((source, query, bonus)) = d.pilot.as_mut().and_then(|p| p.promote.take()) {
                // Only existing proposals can be promoted. The usual verification and
                // shape checks remain mandatory. A verified winner needs no new read.
                if let Some(w) = &mut self.winner
                    && w.source == source
                    && w.query == query
                {
                    d.pilot.as_mut().unwrap().trace.promoted += 1;
                    w.score += bonus;
                    if let Some(best) = &mut z.best {
                        Arc::make_mut(best).score = w.score;
                    }
                } else if let Some(p) = self
                    .queue
                    .iter_mut()
                    .find(|p| p.source == source && p.query == query)
                {
                    d.pilot.as_mut().unwrap().trace.promoted += 1;
                    p.score += bonus;
                    self.queue.sort_by(Self::priority);
                }
            }
        } else {
            z.expand(deadline)?;
        }
        Ok(())
    }
}
