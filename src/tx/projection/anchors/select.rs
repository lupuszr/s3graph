use super::*;
use crate::planner::VectorMetrics;
use crate::planner::vector::answer::language::Language;
use crate::planner::{AnswerPlan, AnswerStrategy};
use crate::zipper::probes;
use std::collections::BTreeSet;

/// The old E5 top ten are the control. Each experiment changes only its named stage.
#[derive(Default, Clone, Copy, Debug, Serialize)]
pub struct AnchorOptions {
    pub entities: bool,
    pub ontology: bool,
    pub bidirectional: bool,
    pub diversity: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hint {
    #[serde(serialize_with = "term")]
    pub node: NamedNode,
    pub score: f64,
    pub lexical: f64,
}

#[derive(Default, Debug, Serialize)]
pub struct AnchorStats {
    pub name_comparisons: usize,
    pub ontology_comparisons: usize,
    pub probes: usize,
    pub probe_rows: usize,
    pub budget_stopped: bool,
    pub bridges: usize,
    pub distinct_predicates: usize,
    pub entities: Vec<Hint>,
    pub predicates: Vec<Hint>,
    pub classes: Vec<Hint>,
}

/// All candidate input must describe the same frozen named graph. The wider pool
/// is optional, in descending E5 order, with the original top ten at the front.
pub struct AnchorInput<'a> {
    pub graph: &'a str,
    pub question: &'a str,
    pub schema: &'a [Statement],
    pub ranked: &'a [Hit],
    pub frontier: &'a [Statement],
    pub vector: Option<(&'a AnchorIndex, &'a str, &'a [f32])>,
    pub options: AnchorOptions,
    /// Physical range reads for extra candidate discovery only.
    pub extra_reads: u64,
}

/// Both arms of a join must have shared a real witness. Re-execute the complete
/// pattern to obtain the answer set instead of emitting that witness.
pub(crate) struct Bridge {
    pub left: (NamedNode, NamedNode, bool),
    pub right: (NamedNode, NamedNode, bool),
    pub tail: Option<(NamedNode, bool)>,
    pub sample: Term,
    pub score: f64,
}
pub struct AnchorBatch<'a> {
    reader: &'a Reader,
    text: &'a str,
    graph: &'a str,
    schema: &'a [Statement],
    hits: Vec<Hit>,
    bridges: Vec<Bridge>,
    stats: AnchorStats,
}
impl AnchorBatch<'_> {
    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }
    pub fn stats(&self) -> &AnchorStats {
        &self.stats
    }
    /// Continue from the same checked bridges, graph and ten selected hits.
    /// Candidate discovery and the zipper each use their own read budget.
    pub fn zipper(
        &self,
        budget: crate::zipper::SearchBudget,
    ) -> Result<crate::zipper::SemanticZipper<'_>> {
        use crate::zipper::{SemanticZipper, Source};
        SemanticZipper::new(
            self.text,
            self.schema,
            &self.hits,
            vec![Source::local(self.reader, self.graph)?],
            budget,
        )?
        .with_anchors(self)
    }
    pub fn plans(
        &self,
        count: usize,
        policy: Option<&crate::policy::Question<'_>>,
        metrics: &mut VectorMetrics,
    ) -> Result<Vec<AnswerPlan>> {
        use crate::planner::vector::answer;
        ensure!(
            (1..=answer::MAX_PLANS).contains(&count),
            "invalid plan count"
        );
        ensure!(
            policy.is_none_or(|p| p.text() == self.text),
            "policy question mismatch"
        );
        answer::generate(
            self.reader,
            self.graph,
            self.text,
            &self.hits,
            self.schema,
            answer::Options {
                strategy: AnswerStrategy::Auto,
                count,
                policy,
                bridges: &self.bridges,
            },
            metrics,
        )
    }
}

fn phrase(q: &[String], label: &[String]) -> bool {
    !label.is_empty() && q.windows(label.len()).any(|w| w == label)
}
fn keep(list: &mut Vec<Hint>, item: Hint, k: usize) {
    if let Some(i) = list.iter().position(|h| h.node == item.node) {
        if list[i].score >= item.score {
            return;
        }
        list.remove(i);
    }
    let i = list
        .partition_point(|h| h.score > item.score || (h.score == item.score && h.node < item.node));
    if i < k {
        list.insert(i, item);
        list.truncate(k)
    }
}
fn content(w: &str) -> bool {
    w.len() >= 2
        && !matches!(
            w,
            "which"
                | "what"
                | "are"
                | "for"
                | "from"
                | "the"
                | "who"
                | "where"
                | "when"
                | "how"
                | "in"
                | "is"
                | "was"
                | "an"
                | "and"
                | "of"
                | "on"
                | "many"
                | "were"
                | "did"
                | "to"
                | "me"
                | "has"
                | "all"
                | "give"
        )
}
impl AnchorIndex {
    fn hints(
        &self,
        input: &AnchorInput<'_>,
        model: &str,
        q: &[f32],
        out: &mut AnchorStats,
    ) -> Result<()> {
        ensure!(
            input.graph == self.graph && model == self.model,
            "wrong anchor graph or model"
        );
        let norm = provider::norm(self.dim, q)?;
        let q: Vec<_> = q.iter().map(|x| (f64::from(*x) / norm) as f32).collect();
        let (qs, qt) = q.as_chunks::<8>();
        let words = words(input.question);
        let mut entities = BTreeSet::new();
        if input.options.entities {
            for w in words.iter().filter(|w| content(w)) {
                if let Some(rows) = self.posts.get(w) {
                    entities.extend(rows.iter().copied());
                }
            }
        }
        let concepts = if input.options.ontology {
            &self.concepts[..]
        } else {
            &[]
        };
        for id in entities.into_iter().chain(concepts.iter().copied()) {
            let e = &self.entries[id];
            if e.words.is_empty() {
                continue;
            }
            let exact = phrase(&words, &e.words);
            let matched = e
                .words
                .iter()
                .filter(|w| content(w) && words.contains(w))
                .count();
            let width = e.words.len();
            let lexical = if exact {
                1.
            } else {
                0.62 * matched as f64 / width as f64
            };
            let v = &self.rows[e.row * self.dim..(e.row + 1) * self.dim];
            let (vs, vt) = v.as_chunks::<8>();
            let mut acc = [0f32; 8];
            for (xs, ys) in vs.iter().zip(qs) {
                for i in 0..8 {
                    acc[i] += xs[i] as i8 as f32 * ys[i];
                }
            }
            let mut dot = acc.into_iter().sum::<f32>();
            for (&x, &y) in vt.iter().zip(qt) {
                dot += x as i8 as f32 * y;
            }
            let cos = f64::from((dot / e.norm).clamp(-1., 1.));
            let (list, k, score) = match e.kind {
                Kind::Entity => {
                    out.name_comparisons += 1;
                    if !exact && (matched * 2 < width || (matched == 1 && cos < 0.80)) {
                        continue;
                    }
                    (
                        &mut out.entities,
                        3,
                        lexical * 0.48
                            + cos * 0.52
                            + 0.035 * matched.min(4) as f64
                            + if e.redirect { 0.025 } else { 0. },
                    )
                }
                Kind::Class | Kind::Predicate => {
                    out.ontology_comparisons += 1;
                    let score = cos
                        + 0.10 * lexical
                        + if exact {
                            0.025 * width.min(3) as f64
                        } else {
                            0.
                        };
                    if e.kind == Kind::Class {
                        (&mut out.classes, 4, score)
                    } else {
                        (&mut out.predicates, 10, score)
                    }
                }
            };
            keep(
                list,
                Hint {
                    node: e.node.clone(),
                    score,
                    lexical,
                },
                k,
            );
        }
        Ok(())
    }
}
fn contains(t: &Statement, n: &NamedNode) -> bool {
    matches!(&t.subject,Term::NamedNode(x) if x==n)
        || matches!(&t.object,Term::NamedNode(x) if x==n)
}
fn roots(input: &AnchorInput<'_>, stats: &AnchorStats, lang: &Language<'_>) -> Vec<Hint> {
    let mut names = stats.entities.clone();
    for t in input.ranked.iter().take(10).map(|h| &h.context.statement) {
        for e in [&t.subject, &t.object] {
            if let Term::NamedNode(n) = e {
                let lexical = lang.mention(e);
                if lexical > 0. {
                    keep(
                        &mut names,
                        Hint {
                            node: n.clone(),
                            score: lexical * 0.85,
                            lexical,
                        },
                        3,
                    );
                }
            }
        }
    }
    names
}

struct Search<'a> {
    rd: &'a Reader,
    graph: Term,
    probes: usize,
    rows: usize,
}
impl Search<'_> {
    fn probe(
        &mut self,
        root: &NamedNode,
        p: Option<&NamedNode>,
        inverse: bool,
        limit: usize,
    ) -> Result<Vec<Statement>> {
        if self.probes >= 16 {
            return Ok(vec![]);
        }
        self.probes += 1;
        let focus = Term::from(root.clone());
        let (s, o) = if inverse {
            (None, Some(&focus))
        } else {
            (Some(&focus), None)
        };
        let bound = p.cloned().map(Term::from);
        let mut items = Vec::new();
        for row in self
            .rd
            .internal_quads_for_pattern(s, bound.as_ref(), o, Some(Some(&self.graph)))
            .take(limit)
        {
            self.rd.check_cancelled()?;
            let row = row?;
            self.rows += 1;
            let Term::NamedNode(predicate) = row.predicate else {
                bail!("non-IRI predicate")
            };
            items.push(Statement {
                subject: row.subject,
                predicate,
                object: row.object,
            });
        }
        Ok(items)
    }
}

fn importance(t: &Statement, stats: &AnchorStats) -> f64 {
    let entity = stats
        .entities
        .iter()
        .enumerate()
        .find(|(_, e)| contains(t, &e.node))
        .map_or(0., |(i, e)| 0.064 * e.lexical / (1. + i as f64));
    let concept = stats
        .predicates
        .iter()
        .enumerate()
        .find(|(_, p)| p.node == t.predicate)
        .map_or(0., |(i, p)| {
            (0.042 + 0.075 * p.lexical) / (1. + i as f64 * 0.28)
        });
    let class = if t.predicate == rdf::TYPE
        && stats
            .classes
            .iter()
            .any(|c| matches!(&t.object,Term::NamedNode(n) if n==&c.node))
    {
        0.045
    } else {
        0.
    };
    entity + concept + class
}
fn diverse(hits: &mut [Hit]) {
    // Keep the original best. Reward new predicate and subject-predicate
    // combinations, but never fill a slot with an arbitrarily weak tail.
    for i in 1..hits.len().min(10) {
        let (chosen, rest) = hits.split_at_mut(i);
        let mut best = 0;
        let mut maximum = f64::NEG_INFINITY;
        for (j, h) in rest.iter().enumerate() {
            let t = &h.context.statement;
            let mut score = h.score;
            for prev in chosen.iter() {
                let u = &prev.context.statement;
                if u.predicate == t.predicate {
                    score -= if t.subject == u.subject || t.object == u.object {
                        0.050
                    } else {
                        0.023
                    };
                }
            }
            if score > maximum {
                maximum = score;
                best = j
            }
        }
        rest[..=best].rotate_right(1);
    }
}

fn endpoint(t: &Statement, inverse: bool) -> &Term {
    if inverse { &t.subject } else { &t.object }
}
fn adjacent(rd: &mut Search<'_>, root: &NamedNode, rows: usize) -> Result<Vec<(Statement, bool)>> {
    let mut v = vec![];
    for inv in [false, true] {
        for item in rd.probe(root, None, inv, rows)? {
            if item.predicate != rdf::TYPE
                && item.predicate != rdfs::LABEL
                && item.predicate != rdfs::COMMENT
                && matches!(endpoint(&item, inv), Term::NamedNode(_))
            {
                v.push((item, inv))
            }
        }
    }
    Ok(v)
}
fn targets(schema: &[Statement], lang: &Language<'_>, stats: &AnchorStats) -> Vec<Hint> {
    let mut classes = Vec::new();
    for h in &stats.classes {
        if h.lexical > 0. || lang.relation(&h.node) > 0. {
            keep(&mut classes, h.clone(), 2);
        }
    }
    // The traversal-only arm can identify an explicitly named class even
    // when the neural ontology index is disabled.
    if classes.is_empty() {
        for row in schema {
            if row.predicate == rdf::TYPE
                && matches!(&row.object,Term::NamedNode(n) if n.as_str()=="http://www.w3.org/2002/07/owl#Class" || n.as_ref()==rdfs::CLASS)
                && let Term::NamedNode(n) = &row.subject
            {
                let score = lang.relation(n);
                if !lang.evidence(n).is_empty() && score >= 0.95 {
                    keep(
                        &mut classes,
                        Hint {
                            node: n.clone(),
                            score,
                            lexical: score,
                        },
                        2,
                    );
                }
            }
        }
    }
    classes
}
/// Meet at an answer variable or at an intermediate resource. Only named
/// witnesses are used to propose paths. The plan contains no sampled answers.
fn connect(
    search: &mut Search<'_>,
    roots: &[Hint],
    classes: &[Hint],
    lang: &Language<'_>,
    joins: &mut Vec<Bridge>,
) -> Result<()> {
    let Some(left) = roots.first().filter(|h| h.lexical >= 0.5) else {
        return Ok(());
    };
    let right = roots
        .iter()
        .skip(1)
        .find(|h| h.lexical >= 0.85 && h.node != left.node);
    if right.is_none() && classes.is_empty() {
        return Ok(());
    }
    let first = adjacent(search, &left.node, 128)?;
    if first.is_empty() {
        return Ok(());
    }
    let mut front = HashMap::<&Term, Vec<_>>::new();
    for (t, inv) in &first {
        front
            .entry(endpoint(t, *inv))
            .or_default()
            .push((&t.predicate, *inv));
    }
    let mut ends = Vec::new();
    if let Some(r) = right {
        for (t, inv) in adjacent(search, &r.node, 128)? {
            let sample = endpoint(&t, inv).clone();
            ends.push((r.node.clone(), t.predicate, inv, sample, false));
        }
    }
    for c in classes {
        for t in search.probe(&c.node, Some(&rdf::TYPE.into_owned()), true, 64)? {
            if matches!(t.subject, Term::NamedNode(_)) {
                ends.push((c.node.clone(), t.predicate, true, t.subject, true));
            }
        }
    }
    let mut dedup = BTreeSet::new();
    let mut deeper = 0;
    for (end, q, rev, witness, typed) in ends {
        if matches!(&witness,Term::NamedNode(n) if n==&left.node) || end == left.node {
            continue;
        }
        let mut meet = |focus: &Term, tail: Option<(NamedNode, bool)>| {
            let Some(edges) = front.get(focus) else {
                return;
            };
            for &(p, inv) in edges {
                let support = lang.relation(p)
                    + if typed { 0. } else { lang.relation(&q) }
                    + tail.as_ref().map_or(0., |(n, _)| lang.relation(n));
                if support == 0. && (typed || tail.is_some()) {
                    continue;
                }
                let key = (p.clone(), inv, end.clone(), q.clone(), rev, tail.clone());
                if joins.len() < 32 && dedup.insert(key) {
                    joins.push(Bridge {
                        left: (left.node.clone(), p.clone(), inv),
                        right: (end.clone(), q.clone(), rev),
                        tail: tail.clone(),
                        sample: witness.clone(),
                        score: 1.065 + 0.105 * support.min(2.) + 0.04 * left.lexical
                            - if tail.is_some() { 0.035 } else { 0. },
                    });
                }
            }
        };
        meet(&witness, None);
        if typed
            && !front.contains_key(&witness)
            && deeper < 2
            && let Term::NamedNode(member) = &witness
        {
            deeper += 1;
            for (from, inv) in adjacent(search, member, 32)? {
                meet(endpoint(&from, inv), Some((from.predicate.clone(), !inv)));
            }
        }
    }
    Ok(())
}

impl Reader {
    /// Produce at most ten candidate statements before symbolic verification.
    /// The input embeddings and retrieval pool must come from a trusted caller.
    pub fn anchors<'a>(&'a self, input: AnchorInput<'a>) -> Result<AnchorBatch<'a>> {
        let o = input.options;
        ensure!(!input.question.trim().is_empty(), "empty question");
        ensure!(
            input
                .ranked
                .iter()
                .all(|h| h.graph == input.graph && h.score.is_finite() && h.cosine.is_finite()),
            "invalid or mixed anchors"
        );
        let graph = NamedNode::new(input.graph)?;
        self.check_cancelled()?;
        let mut stats = AnchorStats::default();
        if o.entities || o.ontology {
            let (index, model, q) = input
                .vector
                .context("anchor vocabulary and question vector required")?;
            index.hints(&input, model, q, &mut stats)?;
        }
        let selected = &input.ranked[..input.ranked.len().min(if o.diversity { 64 } else { 10 })];
        let mut hits = selected.to_vec();
        let mut bridges = vec![];
        let mut search = Search {
            rd: self,
            graph: graph.into(),
            rows: 0,
            probes: 0,
        };
        if o.entities || o.ontology || o.bidirectional {
            let lang = Language::new(
                input.question,
                input.schema,
                &selected[..selected.len().min(10)],
            );
            let names = roots(&input, &stats, &lang);
            let prior = hits.first().map_or(0.8, |h| h.score);
            let mut extra = Vec::new();
            stats.budget_stopped = probes::explore(self, input.extra_reads, || {
                if o.bidirectional {
                    connect(
                        &mut search,
                        &names,
                        &targets(input.schema, &lang, &stats),
                        &lang,
                        &mut bridges,
                    )?;
                }
                if o.entities {
                    for root in stats.entities.iter().take(2).filter(|e| e.lexical >= 0.5) {
                        for inv in [false, true] {
                            extra.extend(search.probe(&root.node, None, inv, 64)?);
                        }
                    }
                }
                if o.ontology
                    && let Some(root) = names.first()
                {
                    for h in stats.predicates.iter().take(3) {
                        if input
                            .frontier
                            .iter()
                            .any(|t| t.predicate == h.node && contains(t, &root.node))
                        {
                            continue;
                        }
                        for inv in [false, true] {
                            extra.extend(search.probe(&root.node, Some(&h.node), inv, 2)?);
                        }
                    }
                }
                Ok(())
            })?;
            if o.entities || o.ontology {
                for h in &mut hits {
                    h.score += importance(&h.context.statement, &stats);
                }
                let mut known: HashSet<String> = hits.iter().map(|h| h.iri.clone()).collect();
                for t in input.frontier.iter().chain(&extra) {
                    let delta = importance(t, &stats);
                    if delta <= 0. || !names.iter().any(|h| contains(t, &h.node)) {
                        continue;
                    }
                    let rel = lang.relation(&t.predicate);
                    if rel == 0. && !stats.predicates.iter().any(|h| h.node == t.predicate) {
                        continue;
                    }
                    let iri = t.iri(input.graph);
                    if !known.insert(iri.clone()) {
                        continue;
                    }
                    let score = prior - 0.072 + delta + 0.032 * rel;
                    hits.push(Hit {
                        iri,
                        graph: input.graph.into(),
                        cosine: 0.,
                        score,
                        context: TripleContext {
                            statement: t.clone(),
                            text: String::new(),
                            dependencies: vec![],
                        },
                    });
                }
                hits.sort_by(|a, b| b.score.total_cmp(&a.score));
            }
        }
        if o.diversity {
            diverse(&mut hits);
        }
        hits.truncate(10);
        stats.bridges = bridges.len();
        stats.probes = search.probes;
        stats.probe_rows = search.rows;
        stats.distinct_predicates = hits
            .iter()
            .map(|h| &h.context.statement.predicate)
            .collect::<HashSet<_>>()
            .len();
        Ok(AnchorBatch {
            reader: self,
            text: input.question,
            graph: input.graph,
            schema: input.schema,
            hits,
            bridges,
            stats,
        })
    }
}
