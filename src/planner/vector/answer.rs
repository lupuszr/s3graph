//! Generate a bounded set of read-only SPARQL queries, rank them without
//! reference answers, and evaluate them against the original snapshot.
pub(crate) mod language;

use super::VectorMetrics;
use crate::{
    query::{NeighborBatch, Probe},
    reader::Reader,
    spareval::{QueryEvaluator, QueryResults, QueryableDataset},
    tx::projection::{Hit, Statement},
};
use anyhow::{Context, Result, bail};
use language::{Form, Language};
use oxrdf::{
    Literal, NamedNode, NamedNodeRef, Term,
    vocab::{rdf, rdfs},
};
use spargebra::SparqlParser;
use std::collections::{HashMap, HashSet};

const FANOUT: usize = 256;
const BEAM: usize = 16;
const MAX_VALUES: usize = 512;
const MAX_QUERY: usize = 32 * 1024;
pub(crate) const MAX_PLANS: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnswerStrategy {
    /// Only use predicates and endpoints of the vector seeds.
    Direct,
    /// Consider adjacent relations, class constraints and two-edge joins too.
    #[default]
    Auto,
}

/// The SPARQL text is executable on the same snapshot. The ranking score
/// includes symbolic evidence and is not a probability.
#[derive(Clone, Debug)]
pub struct AnswerPlan {
    pub sparql: String,
    pub score: f64,
    pub answers: Vec<Term>,
}

#[derive(Clone)]
struct Draft {
    query: String,
    score: f64,
}

#[derive(Default)]
struct Beam(Vec<Draft>);
impl Beam {
    fn offer(&mut self, query: String, score: f64) {
        if query.len() > MAX_QUERY {
            return;
        }
        if let Some(i) = self.0.iter().position(|p| p.query == query) {
            if self.0[i].score >= score {
                return;
            }
            self.0.remove(i);
        }
        let pos = self
            .0
            .partition_point(|p| p.score > score || (p.score == score && p.query < query));
        if pos < BEAM {
            self.0.insert(pos, Draft { query, score });
            self.0.truncate(BEAM);
        }
    }

    fn run(
        self,
        rd: &Reader,
        limit: usize,
        metrics: &mut VectorMetrics,
    ) -> Result<Vec<AnswerPlan>> {
        let start = std::time::Instant::now();
        let [reads, gets, bytes, _] = rd.traversal_io();
        let result = self.execute(rd, limit, metrics);
        let after = rd.traversal_io();
        metrics.verification_reads += after[0] - reads;
        metrics.verification_gets += after[1] - gets;
        metrics.verification_bytes += after[2] - bytes;
        metrics.verification_us += start.elapsed().as_micros() as u64;
        result
    }

    fn execute(
        self,
        rd: &Reader,
        limit: usize,
        metrics: &mut VectorMetrics,
    ) -> Result<Vec<AnswerPlan>> {
        let mut eval = QueryEvaluator::new();
        if let Some(token) = &rd.cancellation {
            eval = eval.with_cancellation_token(token.clone());
        }
        let mut plans = vec![];
        metrics.plans_generated += self.0.len() as u64;
        for d in self.0 {
            rd.check_cancelled()?;
            let q = SparqlParser::new()
                .parse_query(&d.query)
                .context("invalid generated answer plan")?;
            metrics.plans_executed += 1;
            let mut answers = vec![];
            match eval.prepare(&q).execute(rd)? {
                QueryResults::Boolean(v) => answers.push(Literal::from(v).into()),
                QueryResults::Solutions(rows) => {
                    for r in rows.take(MAX_VALUES + 1) {
                        rd.check_cancelled()?;
                        answers.push(
                            r?.get("answer")
                                .context("unbound generated answer")?
                                .clone(),
                        );
                    }
                }
                _ => bail!("expected a read-only answer plan"),
            }
            if answers.len() > MAX_VALUES {
                metrics.plans_too_broad += 1;
                continue;
            }
            if answers.is_empty() {
                continue;
            }
            plans.push(AnswerPlan {
                sparql: d.query,
                score: d.score,
                answers,
            });
            if plans.len() == limit {
                break;
            }
        }
        Ok(plans)
    }
}

// Only oxrdf constants, fixed variable names and fixed syntax are serialized.
// Question text, inferred words and labels never become SPARQL syntax.
fn pattern(graph: NamedNodeRef<'_>, root: &str, p: &NamedNode, inverse: bool, end: &str) -> String {
    if inverse {
        format!("GRAPH {graph} {{ {end} {p} {root} . }}")
    } else {
        format!("GRAPH {graph} {{ {root} {p} {end} . }}")
    }
}

type Expansion = (Term, Option<(Term, NamedNode)>);

struct Generator<'a> {
    lang: Language<'a>,
    primary: NamedNodeRef<'a>,
    adjacent: NamedNodeRef<'a>,
    beam: Beam,
    rd: &'a Reader,
    metrics: &'a mut VectorMetrics,
    classes: HashMap<Term, Option<NamedNode>>,
}
impl Generator<'_> {
    fn offer(&mut self, body: String, score: f64, sample: &Term) {
        let query = match self.lang.form {
            Form::Count if !matches!(sample, Term::Literal(_)) => {
                format!("SELECT (COUNT(DISTINCT ?item) AS ?answer) WHERE {{ {body} }}")
            }
            Form::Ask => return, // handled by ask() with fully bound endpoints
            _ => format!("SELECT DISTINCT (?item AS ?answer) WHERE {{ {body} }}"),
        };
        self.beam.offer(query, score);
    }

    fn typed(&mut self, t: &Term) -> Result<Option<NamedNode>> {
        if !matches!(t, Term::NamedNode(_)) {
            return Ok(None);
        }
        if let Some(class) = self.classes.get(t) {
            return Ok(class.clone());
        }
        if self.classes.len() >= 96 {
            return Ok(None);
        }
        self.metrics.plan_probes += 1;
        let graph = self.adjacent.into_owned().into();
        let mut best = None;
        let mut score = 0.;
        for quad in self
            .rd
            .internal_quads_for_pattern(
                Some(t),
                Some(&rdf::TYPE.into_owned().into()),
                None,
                Some(Some(&graph)),
            )
            .take(24)
        {
            self.rd.check_cancelled()?;
            self.metrics.plan_rows += 1;
            let Term::NamedNode(class) = quad?.object else {
                continue;
            };
            let weight = self.lang.relation(&class);
            if weight > score {
                score = weight;
                best = Some(class);
            }
        }
        self.classes.insert(t.clone(), best.clone());
        Ok(best)
    }

    fn with_class(&mut self, body: String, score: f64, sample: &Term) -> Result<()> {
        if self.lang.plural
            && let Some(class) = self.typed(sample)?
        {
            self.offer(
                format!("{body} GRAPH {} {{ ?item a {class} . }}", self.adjacent),
                score + 0.065,
                sample,
            );
        }
        self.offer(body, score, sample);
        Ok(())
    }

    fn ask(&mut self, t: &Statement, score: f64, mentions: &[&Term]) {
        let rel = self.lang.relation(&t.predicate);
        if rel == 0. || matches!(t.predicate.as_ref(), rdfs::LABEL | rdfs::COMMENT) {
            return;
        }
        for inverse in [false, true] {
            let (root, other) = if inverse {
                (&t.object, &t.subject)
            } else {
                (&t.subject, &t.object)
            };
            if !mentions.contains(&root) {
                continue;
            }
            for &end in mentions {
                if end == root || (inverse && matches!(end, Term::Literal(_))) {
                    continue;
                }
                let body = pattern(
                    self.primary,
                    &root.to_string(),
                    &t.predicate,
                    inverse,
                    &end.to_string(),
                );
                let evidence = if end == other { 0.08 } else { 0.0 };
                self.beam.offer(
                    format!("ASK WHERE {{ {body} }}"),
                    score + 0.11 * rel + evidence,
                );
            }
        }
    }

    fn direct(&mut self, t: &Statement, score: f64, wide: bool) -> Result<()> {
        let rel = self.lang.relation(&t.predicate);
        for inverse in [false, true] {
            let (root, result) = if inverse {
                (&t.object, &t.subject)
            } else {
                (&t.subject, &t.object)
            };
            let anchored = self.lang.mention(root);
            if matches!(root, Term::BlankNode(_)) || (inverse && anchored == 0.) {
                continue;
            }
            let other = self.lang.mention(result);
            let mut rank = score + 0.12 * anchored + 0.11 * rel + self.lang.value(result);
            rank -= 0.09 * other;
            if inverse {
                rank -= 0.003;
            }
            if matches!(
                t.predicate.as_ref(),
                rdfs::LABEL | rdf::TYPE | rdfs::COMMENT
            ) && rel == 0.
            {
                rank -= 0.07
            }
            let body = pattern(
                self.primary,
                &root.to_string(),
                &t.predicate,
                inverse,
                "?item",
            );
            self.offer(body, rank, result);
            if wide && self.lang.same && !inverse && anchored > 0. {
                let head = pattern(self.primary, &root.to_string(), &t.predicate, false, "?via");
                let tail = pattern(self.adjacent, "?via", &t.predicate, true, "?item");
                let body = format!("{head} {tail} FILTER(!sameTerm(?item, {root}))");
                let shared_score = score + 0.18 * anchored + 0.13 * rel + 0.13;
                self.offer(body.clone(), shared_score, root);
                // A class that actually occurs on a peer is a useful constraint.
                let g = self.adjacent.into_owned().into();
                self.metrics.plan_probes += 1;
                for row in self
                    .rd
                    .internal_quads_for_pattern(
                        None,
                        Some(&t.predicate.clone().into()),
                        Some(result),
                        Some(Some(&g)),
                    )
                    .take(FANOUT)
                {
                    self.rd.check_cancelled()?;
                    self.metrics.plan_rows += 1;
                    let peer = row?.subject;
                    if &peer != root
                        && let Some(class) = self.typed(&peer)?
                    {
                        self.offer(
                            format!("{body} GRAPH {} {{ ?item a {class} . }}", self.adjacent),
                            shared_score + 0.09,
                            &peer,
                        );
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn expansion(&self, seed: &Statement, reverse: bool) -> Option<Expansion> {
        let (root, pivot) = if reverse {
            (&seed.object, &seed.subject)
        } else {
            (&seed.subject, &seed.object)
        };
        if !matches!(pivot, Term::NamedNode(_)) {
            return None;
        }
        let named = self.lang.mention(pivot);
        let chain = self.lang.mention(root) > named
            && !matches!(root, Term::BlankNode(_))
            && !self.lang.evidence(&seed.predicate).is_empty();
        (chain || named > 0.).then(|| {
            (
                pivot.clone(),
                chain.then(|| (root.clone(), seed.predicate.clone())),
            )
        })
    }

    fn probes(&self, seeds: &[Hit]) -> Vec<Probe> {
        let mut probes = vec![];
        let mut seen = HashSet::new();
        for hit in seeds {
            for reverse in [false, true] {
                if let Some((pivot, _)) = self.expansion(&hit.context.statement, reverse)
                    && seen.insert(pivot.clone())
                {
                    probes.push((pivot.clone(), false));
                    if self.lang.mention(&pivot) > 0. {
                        probes.push((pivot, true));
                    }
                }
            }
        }
        probes
    }

    fn extend(
        &mut self,
        seed: &Statement,
        score: f64,
        reverse: bool,
        seen: &mut HashSet<Expansion>,
        batch: Option<&NeighborBatch>,
    ) -> Result<()> {
        let Some(key) = self.expansion(seed, reverse) else {
            return Ok(());
        };
        let chain = key.1.is_some();
        if !seen.insert(key) {
            return Ok(());
        }
        let (root, pivot) = if reverse {
            (&seed.object, &seed.subject)
        } else {
            (&seed.subject, &seed.object)
        };
        let Term::NamedNode(entity) = pivot else {
            return Ok(());
        };
        let anchor = self.lang.mention(root);
        let named = self.lang.mention(pivot);
        let first_terms = self.lang.evidence(&seed.predicate);
        let g = self.adjacent.into_owned().into();
        let first = self.lang.relation(&seed.predicate);
        let name_terms = self.lang.evidence(entity);
        for inverse in [false, true] {
            // Walk forward from an intermediate resource. Reverse lookup on
            // a named entity is still allowed, as are explicit shared values.
            if inverse && named == 0. {
                continue;
            }
            self.metrics.plan_probes += 1;
            let (s, o) = if inverse {
                (None, Some(pivot))
            } else {
                (Some(pivot), None)
            };
            let rows: Box<dyn Iterator<Item = std::io::Result<(Term, Term)>> + '_> =
                if let Some(cached) = batch.and_then(|map| map.get(&(pivot.clone(), inverse))) {
                    Box::new(cached.iter().map(|pair| Ok(pair.as_ref().clone())))
                } else {
                    Box::new(
                        self.rd
                            .internal_quads_for_pattern(s, None, o, Some(Some(&g)))
                            .take(FANOUT)
                            .map(|row| {
                                row.map(|q| {
                                    (q.predicate, if inverse { q.subject } else { q.object })
                                })
                            }),
                    )
                };
            let mut properties = HashMap::new();
            for row in rows {
                self.rd.check_cancelled()?;
                let (p, value) = row?;
                self.metrics.plan_rows += 1;
                let Term::NamedNode(p) = p else { continue };
                if matches!(p.as_ref(), rdfs::LABEL | rdfs::COMMENT | rdf::TYPE) {
                    continue;
                }
                if value == *pivot || value == *root {
                    continue;
                }
                let (rel, independent, second) =
                    *properties.entry(p.clone()).or_insert_with(|| {
                        let rel = self.lang.relation(&p);
                        if rel == 0. {
                            return (0., false, false);
                        }
                        let words = self.lang.evidence(&p);
                        // A word in an entity name alone is weak evidence of a new predicate.
                        let independent = words.is_empty() || !words.is_subset(&name_terms);
                        (rel, independent, !words.is_subset(&first_terms))
                    });
                if rel == 0. {
                    continue;
                }
                let other = self.lang.mention(&value);
                let hint = self.lang.value(&value) - 0.09 * other;
                if named > 0. && independent {
                    let body = pattern(self.adjacent, &pivot.to_string(), &p, inverse, "?item");
                    self.with_class(
                        body,
                        score + 0.12 * named + 0.11 * rel + hint - 0.025,
                        &value,
                    )?;
                }
                if chain && !inverse && p != seed.predicate && second {
                    let head = pattern(
                        self.primary,
                        &root.to_string(),
                        &seed.predicate,
                        reverse,
                        "?via",
                    );
                    let tail = pattern(self.adjacent, "?via", &p, inverse, "?item");
                    self.with_class(
                        format!("{head} {tail}"),
                        score + 0.12 * anchor + 0.10 * (first + rel) + hint - 0.025,
                        &value,
                    )?;
                }
            }
        }
        Ok(())
    }
}

impl Reader {
    /// Try a verified, grounded one-edge SELECT before walking the neighborhood.
    /// This is a heuristic for natural-language questions only.
    pub fn set_direct_first(&mut self, enabled: bool) {
        self.direct_first = enabled;
    }
    /// Bound speculative navigation in the automatic answer planner. One read
    /// is one range request on S3 or one local equivalent. Verification always
    /// runs separately with the original reader and cursor limits.
    pub fn set_expansion_budget(&mut self, reads: Option<u64>) {
        self.expansion_reads = reads;
    }
    /// Opt in to heuristic early answers and/or exact batching for Auto plans.
    /// Explicit SPARQL patterns and Direct plans keep their original semantics.
    pub fn set_answer_expansion(&mut self, lazy: bool, batch: bool) {
        self.lazy_expansion = lazy;
        self.batch_expansion = batch;
    }
}

pub(crate) struct Options<'a> {
    pub strategy: AnswerStrategy,
    pub count: usize,
    pub policy: Option<&'a crate::policy::Question<'a>>,
    pub bridges: &'a [crate::tx::projection::anchors::Bridge],
}

pub(crate) fn generate(
    rd: &Reader,
    graph: &str,
    text: &str,
    seeds: &[Hit],
    schema: &[Statement],
    options: Options<'_>,
    metrics: &mut VectorMetrics,
) -> Result<Vec<AnswerPlan>> {
    if seeds.is_empty() && options.bridges.is_empty() {
        return Ok(vec![]);
    }
    let lang = Language::new(text, schema, seeds);
    let mut generator = Generator {
        lang,
        primary: NamedNodeRef::new(seeds.first().map_or(graph, |seed| seed.graph.as_str()))?,
        adjacent: NamedNodeRef::new(graph)?,
        beam: Beam::default(),
        rd,
        metrics,
        classes: HashMap::new(),
    };
    for b in options.bridges {
        let var = if b.tail.is_some() { "?via" } else { "?item" };
        let mut body = pattern(
            generator.primary,
            &b.left.0.to_string(),
            &b.left.1,
            b.left.2,
            var,
        );
        if let Some((p, inverse)) = &b.tail {
            body.push(' ');
            body.push_str(&pattern(generator.primary, "?via", p, *inverse, "?item"));
        }
        body.push(' ');
        body.push_str(&pattern(
            generator.primary,
            &b.right.0.to_string(),
            &b.right.1,
            b.right.2,
            "?item",
        ));
        generator.offer(body, b.score, &b.sample);
    }
    let mut mentions = Vec::new();
    if generator.lang.form == Form::Ask {
        for hit in seeds {
            let t = &hit.context.statement;
            for term in [&t.subject, &t.object] {
                if generator.lang.mention(term) == 1.0 && !mentions.contains(&term) {
                    mentions.push(term);
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let wide = options.strategy == AnswerStrategy::Auto;
    // One direct result is sufficient only for unambiguous scalar requests.
    // An empty/oversized answer falls through to the full beam.
    let early = options.bridges.is_empty()
        && wide
        && (rd.lazy_expansion || rd.direct_first)
        && options.count == 1
        && generator.lang.form == Form::Select
        && !generator.lang.same
        && (rd.direct_first || !generator.lang.plural);
    if early {
        let mut confident: HashMap<String, (bool, HashSet<&Term>)> = HashMap::new();
        for (i, hit) in seeds.iter().enumerate() {
            rd.check_cancelled()?;
            let t = &hit.context.statement;
            generator.direct(t, hit.score - 0.006 * i as f64, false)?;
            if (rd.direct_first || generator.lang.relation(&t.predicate) >= 0.7)
                && !generator.lang.evidence(&t.predicate).is_empty()
                && !matches!(
                    t.predicate.as_ref(),
                    rdfs::LABEL | rdf::TYPE | rdfs::COMMENT
                )
            {
                for (root, end, inverse) in [
                    (&t.subject, &t.object, false),
                    (&t.object, &t.subject, true),
                ] {
                    if generator.lang.mention(root) == 1.
                        && generator.lang.mention(end) == 0.
                        && generator.lang.compatible_answer(end)
                        && generator.lang.covers(root, &t.predicate)
                    {
                        let body = pattern(
                            generator.primary,
                            &root.to_string(),
                            &t.predicate,
                            inverse,
                            "?item",
                        );
                        confident
                            .entry(format!(
                                "SELECT DISTINCT (?item AS ?answer) WHERE {{ {body} }}"
                            ))
                            .or_insert_with(|| (inverse, HashSet::new()))
                            .1
                            .insert(end);
                    }
                }
            }
        }
        let direct = &generator.beam;
        // Restrict the shortcut to relations that cover the question. Competing
        // unrelated draft plans do not disqualify a grounded interpretation.
        if rd.direct_first
            && let Some(best) = direct.0.iter().find(|d| confident.contains_key(&d.query))
            && let (inverse,values)=&confident[&best.query]
            // Alternative predicates that disagree on direction or have no
            // common witness represent an ambiguity. Keep exploring.
            && confident.values().all(|(rev,others)| rev==inverse && !values.is_disjoint(others))
        {
            generator.metrics.direct_attempts += 1;
            let result = Beam(vec![best.clone()]).run(rd, 1, generator.metrics)?;
            if let [plan] = result.as_slice()
                && plan
                    .answers
                    .iter()
                    .all(|v| generator.lang.compatible_answer(v))
            {
                generator.metrics.direct_exits += 1;
                return Ok(result);
            }
        } else if !rd.direct_first
            && rd.lazy_expansion
            && let Some(best) = direct.0.first()
            && confident.contains_key(&best.query)
            && direct
                .0
                .get(1)
                .is_none_or(|next| best.score - next.score >= 0.025)
        {
            let result = Beam(vec![best.clone()]).run(rd, 1, generator.metrics)?;
            if let [plan] = result.as_slice()
                && let [value] = plan.answers.as_slice()
                && generator.lang.compatible_answer(value)
            {
                rd.record(|m| m.lazy_exits += 1);
                return Ok(result);
            }
        }
    }
    let before = rd.traversal_io();
    let cap = rd
        .expansion_reads
        .filter(|_| wide && generator.lang.form != Form::Ask);
    let stopped = if let Some(cap) = cap {
        // Prepare a complete direct fallback before spending any I/O. Each
        // inspected edge can propose a plan, never a partial result set.
        if !early {
            for (i, h) in seeds.iter().enumerate() {
                generator.direct(&h.context.statement, h.score - 0.006 * i as f64, false)?;
            }
        }
        crate::zipper::probes::explore(rd, cap, || {
            if generator.lang.same {
                for (i, h) in seeds.iter().enumerate() {
                    generator.direct(&h.context.statement, h.score - 0.006 * i as f64, true)?;
                }
            }
            let mut moves = Vec::new();
            let mut estimates = HashMap::new();
            for (i, hit) in seeds.iter().enumerate() {
                rd.check_cancelled()?;
                let stmt = &hit.context.statement;
                let score = hit.score - 0.006 * i as f64;
                for reverse in [false, true] {
                    let Some((pivot, chain)) = generator.expansion(stmt, reverse) else {
                        continue;
                    };
                    let weight = score
                        + 0.12 * generator.lang.mention(&pivot)
                        + if chain.is_some() {
                            0.1 * generator.lang.relation(&stmt.predicate)
                        } else {
                            0.
                        };
                    let count = *estimates.entry(pivot.clone()).or_insert_with(|| {
                        crate::zipper::probes::fanout(rd, &pivot, false)
                            + if generator.lang.mention(&pivot) > 0. {
                                crate::zipper::probes::fanout(rd, &pivot, true)
                            } else {
                                0
                            }
                    });
                    moves.push((weight / (1. + count as f64).sqrt(), stmt, score, reverse));
                }
            }
            moves.sort_by(|a, b| b.0.total_cmp(&a.0));
            // A fused scan would keep every speculative result behind its last
            // read. Stream when that scan is unlikely to fit in the budget.
            let estimate = estimates.values().sum::<usize>() as u64;
            let batch = if rd.batch_expansion && estimate.saturating_mul(6) <= cap {
                rd.batch_neighbors(graph, generator.probes(seeds), FANOUT)?
            } else {
                None
            };
            for (_, stmt, score, reverse) in moves {
                generator.extend(stmt, score, reverse, &mut seen, batch.as_ref())?;
            }
            Ok(())
        })
    } else {
        (|| -> Result<bool> {
            let batch = if wide && rd.batch_expansion && generator.lang.form != Form::Ask {
                rd.batch_neighbors(graph, generator.probes(seeds), FANOUT)?
            } else {
                None
            };
            for (i, hit) in seeds.iter().enumerate() {
                rd.check_cancelled()?;
                let score = hit.score - 0.006 * i as f64;
                let t = &hit.context.statement;
                if generator.lang.form == Form::Ask {
                    generator.ask(t, score, &mentions);
                    continue;
                }
                if !early {
                    generator.direct(t, score, wide)?;
                }
                if wide {
                    generator.extend(t, score, false, &mut seen, batch.as_ref())?;
                    generator.extend(t, score, true, &mut seen, batch.as_ref())?;
                }
            }

            Ok(false)
        })()
    };
    let after = rd.traversal_io();
    generator.metrics.expansion_reads += after[0] - before[0];
    generator.metrics.expansion_gets += after[1] - before[1];
    generator.metrics.expansion_bytes += after[2] - before[2];
    generator.metrics.expansion_stops += u64::from(stopped?);
    if let Some(policy) = options.policy
        && generator.beam.0.len() > 1
    {
        let drafts = &mut generator.beam.0;
        let first = drafts[0].query.clone();
        for d in drafts.iter_mut() {
            rd.check_cancelled()?;
            let bonus = policy.plan(&d.query)?;
            if bonus != 0. {
                generator.metrics.policy_scored += 1;
            }
            d.score += bonus;
        }
        drafts.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.query.cmp(&b.query))
        });
        generator.metrics.policy_reordered += u64::from(first != drafts[0].query);
    }
    generator.beam.run(rd, options.count, metrics)
}
