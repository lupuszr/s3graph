//! Optional, bounded decisions after the ordinary walk. A model can refer only
//! to paths already observed by this cursor. It cannot provide queries or terms.
use super::*;
use crate::zipper::decision::{Decision, DecisionModel, Observation, Request, ReviewPhase};

/// Terminal ranking only. Exploration is common to all three policies.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub enum RelationRanker {
    /// Compare the question to the last predicate of each observed path.
    Cosine,
    /// Compare each path to the same reference in bounded groups.
    Model,
    /// Equal-weight sum of the two ranks with the planner breaking ties.
    Fusion,
}

#[derive(Default, Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Deliberation {
    /// Alternative to a margin-weighted planner vote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation_ranker: Option<RelationRanker>,
    /// Ask the model to choose among paths retained after exploration.
    pub final_choice: bool,
    /// Permit one explicit request for up to this many additional probes.
    pub extra_probes: usize,
    /// Lower the priority of direct paths whose entire page was rejected.
    pub negative_feedback: bool,
}

#[derive(Default, Clone, Debug, Serialize)]
pub struct DeliberationTrace {
    pub calls: usize,
    pub model_us: u64,
    pub extension_offered: bool,
    pub extended: bool,
    pub extra_probes: usize,
    pub candidates: usize,
    pub demoted: usize,
    pub winner_demoted: bool,
    pub selected_rank: Option<usize>,
    pub verified_change: bool,
    pub abstained: bool,
    pub weak_votes: usize,
    pub eligible_paths: usize,
    pub pool_sha256: Option<String>,
}

impl SemanticZipper<'_> {
    /// Run a fresh autonomous walk and its terminal decisions on one time,
    /// memory and I/O budget. Only the probe count may receive an extension.
    pub fn deliberate(
        &mut self,
        time: Duration,
        opts: Deliberation,
    ) -> Result<(Progress, DeliberationTrace)> {
        ensure!(!self.begun, "deliberation requires a fresh walk");
        let mut trace = DeliberationTrace::default();
        if opts == Deliberation::default() {
            return Ok((self.think(time)?, trace));
        }
        ensure!(
            !opts.final_choice || opts.relation_ranker.is_none(),
            "choose one final scoring rule"
        );
        ensure!(
            opts.relation_ranker.is_none() || self.learned.is_some(),
            "relation scoring requires predicate vectors"
        );
        let conclude =
            opts.final_choice || opts.negative_feedback || opts.relation_ranker.is_some();
        let deadline = Instant::now()
            .checked_add(time)
            .context("invalid deliberation time")?;
        let extended = self
            .budget
            .max_probes
            .checked_add(opts.extra_probes)
            .context("probe overflow")?;
        let agent = self.agent.as_mut().context("enable autonomous planning")?;
        let pilot = agent
            .directions
            .as_mut()
            .and_then(|d| d.pilot.as_mut())
            .context("enable exploration for deliberation")?;
        let model = pilot.model;
        if opts.negative_feedback {
            pilot.rejected = Some(Vec::new())
        }
        if conclude {
            agent.previous = Some(Vec::new())
        }
        let mut progress = self.think(deadline.saturating_duration_since(Instant::now()))?;
        let mut start = Instant::now();
        let outcome = (|| -> Result<()> {
            if opts.extra_probes > 0 && progress.stop == Stop::Probes && progress.pending > 0 {
                let a = self.agent.as_ref().unwrap();
                trace.extension_offered = true;
                let decision = a.vote(
                    self,
                    model,
                    ReviewPhase::Extend,
                    vec![
                        "Continue to look for a better relation".into(),
                        "Stop exploring and use the current evidence".into(),
                    ],
                    deadline,
                    &mut trace,
                )?;
                self.cost.elapsed_us += start.elapsed().as_micros() as u64;
                start = Instant::now();
                if matches!(decision, Some((0, _))) {
                    let before = self.cost.probes;
                    self.budget.max_probes = extended;
                    trace.extended = true;
                    progress = self.think(deadline.saturating_duration_since(Instant::now()))?;
                    trace.extra_probes = self.cost.probes - before;
                    start = Instant::now();
                }
            }
            if conclude
                && matches!(
                    progress.stop,
                    Stop::Drained | Stop::Probes | Stop::Exploration
                )
            {
                let mut a = self.agent.take().unwrap();
                let result = a.conclude(self, model, opts, deadline, &mut trace);
                self.agent = Some(a);
                result?;
            }
            Ok(())
        })();
        if let Err(e) = outcome {
            if let Some(stop) = e.downcast_ref::<Stop>() {
                progress.stop = *stop
            } else if e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_timeout())
            {
                progress.stop = Stop::Time
            } else {
                return Err(e);
            }
        }
        self.cost.elapsed_us += start.elapsed().as_micros() as u64;
        self.cost.model_us += trace.model_us;
        progress.cost = self.cost;
        progress.best = self.best.as_deref().cloned();
        Ok((progress, trace))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Winner,
    Pending(usize),
    Previous(usize),
}
const WIDTH: usize = 10;
const PENALTY: f64 = 0.30;
fn clip(text: &str) -> String {
    text.chars().take(110).collect()
}
impl Explorer<'_> {
    // Keep only a bounded set of verified alternatives. RDF edges are shared.
    pub(super) fn remember(&mut self, z: &mut SemanticZipper<'_>, p: Proposal) {
        let Some(previous) = &mut self.previous else {
            return;
        };
        let charge = std::mem::size_of::<Proposal>()
            + p.query.capacity()
            + p.path.root.as_str().len()
            + p.path
                .trail
                .iter()
                .map(|e| e.bytes() + std::mem::size_of::<Arc<Edge>>())
                .sum::<usize>();
        if previous.len() < z.budget.beam
            && charge <= z.budget.max_memory.saturating_sub(z.cost.retained)
        {
            z.cost.retained += charge;
            previous.push(p)
        }
    }
    fn at(&self, s: Slot) -> &Proposal {
        match s {
            Slot::Winner => self.winner.as_ref().unwrap(),
            Slot::Pending(i) => &self.queue[i],
            Slot::Previous(i) => &self.previous.as_ref().unwrap()[i],
        }
    }
    fn label(&self, z: &SemanticZipper<'_>, s: Slot) -> String {
        let p = self.at(s);
        let mut text = match result_form(z.lang.form, p.path.trail.last().unwrap().end()) {
            Form::Select => String::new(),
            Form::Count => "Count ".into(),
            Form::Ask => "Check ".into(),
        };
        text.push_str(&clip(&z.labels.name(&p.path.root)));
        for e in &p.path.trail {
            let relation = z.labels.name(&e.statement.predicate);
            let target = match e.end() {
                Term::NamedNode(t) => z.labels.name(t),
                Term::Literal(l) => clip(l.value()),
                _ => "blank node".into(),
            };
            let arrow = if e.inverse { "<-" } else { "->" };
            text.push_str(&format!(" {arrow} {relation} {arrow} {target}"));
            if text.len() > 220 {
                break;
            }
        }
        text.chars().take(200).collect()
    }
    fn vote(
        &self,
        z: &SemanticZipper<'_>,
        model: &dyn DecisionModel,
        phase: ReviewPhase,
        paths: Vec<String>,
        deadline: Instant,
        trace: &mut DeliberationTrace,
    ) -> Result<Option<(usize, f64)>> {
        let (probabilities, abstain) =
            self.distribution(z, model, phase, paths, deadline, trace)?;
        let mut leader = None;
        let mut first = abstain;
        let mut second = 0_f64;
        for (i, value) in probabilities.into_iter().enumerate() {
            if value > first {
                second = first;
                first = value;
                leader = Some(i);
            } else {
                second = second.max(value);
            }
        }
        Ok(leader
            .filter(|_| first > second)
            .map(|i| (i, first - second)))
    }
    fn distribution(
        &self,
        z: &SemanticZipper<'_>,
        model: &dyn DecisionModel,
        phase: ReviewPhase,
        paths: Vec<String>,
        deadline: Instant,
        trace: &mut DeliberationTrace,
    ) -> Result<(Vec<f64>, f64)> {
        let pilot = self.directions.as_ref().unwrap().pilot.as_ref().unwrap();
        let (winner, route) = self.winner.as_ref().map_or_else(
            || ("No verified answer".into(), Vec::new()),
            |w| {
                (
                    clip(&z.labels.name(&w.path.root)),
                    vec![self.label(z, Slot::Winner)],
                )
            },
        );
        let observation = Observation {
            phase: Some(phase),
            focus: winner,
            route,
            recent: pilot
                .trace
                .events
                .iter()
                .rev()
                .take(4)
                .rev()
                .map(|s| clip(s))
                .collect(),
            inspected: if phase == ReviewPhase::Extend {
                (0..self.queue.len().min(4))
                    .map(|i| self.label(z, Slot::Pending(i)))
                    .collect()
            } else {
                vec![]
            },
            turns_left: 0,
            probes_left: z.budget.max_probes.saturating_sub(z.cost.probes),
            tools: None,
            branch_evidence: None,
        };
        let request = Request {
            question: z.question.into(),
            context: Some(observation),
            paths,
            check: None,
        };
        let t = Instant::now();
        ensure!(t < deadline, Stop::Time);
        trace.calls += 1;
        let response = model.decide(&request, deadline - t);
        trace.model_us += t.elapsed().as_micros() as u64;
        let choice = response?;
        choice.validate(&request)?;
        ensure!(Instant::now() < deadline, Stop::Time);
        let Decision::Choice {
            probabilities,
            abstain,
        } = choice
        else {
            unreachable!()
        };
        Ok((probabilities, abstain))
    }
    fn conclude(
        &mut self,
        z: &mut SemanticZipper<'_>,
        model: &dyn DecisionModel,
        opts: Deliberation,
        deadline: Instant,
        trace: &mut DeliberationTrace,
    ) -> Result<()> {
        let Some(winner) = self.winner.as_ref() else {
            return Ok(());
        };
        if self.stats.verified >= z.budget.beam || z.question.len() > 4096 {
            return Ok(());
        }
        let rejected = self
            .directions
            .as_ref()
            .unwrap()
            .pilot
            .as_ref()
            .unwrap()
            .rejected
            .as_deref()
            .unwrap_or_default();
        let negative = |p: &Proposal| {
            rejected
                .iter()
                .any(|(s, q)| p.source == *s && p.query == *q)
        };
        trace.winner_demoted = negative(winner);
        let mut pending = vec![Slot::Winner];
        pending.extend((0..self.queue.len()).map(Slot::Pending));
        pending.extend((0..self.previous.as_ref().map_or(0, Vec::len)).map(Slot::Previous));
        pending.sort_by(|a, b| Self::priority(self.at(*a), self.at(*b)));
        let rank = |slot: Slot| pending.iter().position(|s| *s == slot).unwrap() + 1;
        trace.candidates = pending.len();
        trace.demoted = pending.iter().filter(|&&s| negative(self.at(s))).count();
        let score = |s: Slot| {
            let p = self.at(s);
            p.score - if negative(p) { PENALTY } else { 0. }
        };
        let mut ordered = pending.clone();
        ordered.sort_by(|a, b| score(*b).total_cmp(&score(*a)));
        let mut selected = if trace.winner_demoted && score(ordered[0]) > score(Slot::Winner) {
            ordered[0]
        } else {
            Slot::Winner
        };
        if let Some(scorer) = opts.relation_ranker {
            ordered.retain(|s| !negative(self.at(*s)));
            if let Some(path) = self.rank_relations(z, model, scorer, &ordered, deadline, trace)? {
                selected = path;
            } else {
                trace.abstained = true;
            }
        } else if opts.final_choice && ordered.len() > 1 {
            // Compare every group to the same incumbent. As in Finish,
            // an uncertain vote can only give a small boost to a path.
            let incumbent = selected;
            let mut best = score(incumbent);
            ordered.retain(|s| *s != incumbent && !negative(self.at(*s)));
            let mut any = false;
            for batch in ordered.chunks(WIDTH - 1) {
                let paths = std::iter::once(incumbent)
                    .chain(batch.iter().copied())
                    .map(|s| self.label(z, s))
                    .collect();
                if let Some((i, margin)) =
                    self.vote(z, model, ReviewPhase::Select, paths, deadline, trace)?
                {
                    any = true;
                    if i == 0 {
                        continue;
                    }
                    let candidate = batch[i - 1];
                    let adjusted = score(candidate) + PENALTY * margin;
                    if adjusted > best {
                        selected = candidate;
                        best = adjusted;
                    } else {
                        trace.weak_votes += 1;
                    }
                }
            }
            trace.abstained = !any && !ordered.is_empty();
        }
        ensure!(Instant::now() < deadline, Stop::Time);
        trace.selected_rank = Some(rank(selected));
        let index = match selected {
            Slot::Winner => return Ok(()),
            Slot::Pending(i) => i,
            Slot::Previous(i) => {
                self.queue
                    .push(self.previous.as_mut().unwrap().swap_remove(i));
                self.queue.len() - 1
            }
        };
        self.verify_at(z, deadline, index, true)?;
        if let Some(best) = z.staged.take() {
            z.best = Some(best);
            trace.verified_change = true
        }
        Ok(())
    }
}

// Compare ordinal positions, not a cosine value to a model probability.
// Ties share a rank. Input order is the existing deterministic planner order.
fn relation_index(scorer: RelationRanker, cosine: &[f64], relative: &[f64]) -> Option<usize> {
    let rank = |v: &[f64], i: usize| v.iter().filter(|&&s| s > v[i]).count();
    (0..cosine.len()).min_by_key(|&i| match scorer {
        RelationRanker::Cosine => rank(cosine, i),
        RelationRanker::Model => rank(relative, i),
        RelationRanker::Fusion => rank(cosine, i) + rank(relative, i),
    })
}
impl Explorer<'_> {
    fn rank_relations(
        &self,
        z: &SemanticZipper<'_>,
        model: &dyn DecisionModel,
        scorer: RelationRanker,
        ordered: &[Slot],
        deadline: Instant,
        trace: &mut DeliberationTrace,
    ) -> Result<Option<Slot>> {
        use sha2::{Digest, Sha256};
        let q = z
            .learned
            .as_ref()
            .context("missing predicate vectors")?
            .question;
        let mut hash = Sha256::new();
        let mut paths = Vec::new();
        let mut cosines = Vec::new();
        for &s in ordered {
            let p = self.at(s);
            let end = &p.path.trail.last().unwrap().statement.predicate;
            if let Some(score) = q.predicate_cosine(end) {
                hash.update((p.source as u64).to_le_bytes());
                hash.update((p.query.len() as u64).to_le_bytes());
                hash.update(p.query.as_bytes());
                paths.push(s);
                cosines.push(f64::from(score));
            }
        }
        trace.eligible_paths = paths.len();
        trace.pool_sha256 = Some(hex::encode(hash.finalize()));
        if paths.len() < 2 {
            return Ok(None);
        }
        let mut relative = vec![0.5];
        let mut endorsed = scorer == RelationRanker::Cosine;
        if scorer != RelationRanker::Cosine {
            // Raw probabilities from different menus have different denominators.
            // Reuse the first path as a common reference in each menu.
            for group in paths[1..].chunks(WIDTH - 1) {
                let menu = std::iter::once(paths[0])
                    .chain(group.iter().copied())
                    .map(|s| self.label(z, s))
                    .collect();
                let (probs, skip) =
                    self.distribution(z, model, ReviewPhase::Select, menu, deadline, trace)?;
                endorsed |= probs.iter().any(|&p| p > skip);
                let reference = probs[0].max(skip);
                for &p in &probs[1..] {
                    relative.push(if p + reference > 0. {
                        p / (p + reference)
                    } else {
                        0.5
                    });
                }
            }
        }
        let i = relation_index(scorer, &cosines, &relative).unwrap();
        Ok(endorsed.then_some(paths[i]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tied_evidence_keeps_planner_order_and_fusion_is_rank_based() {
        let cos = [0.97, 0.98, 0.95, 0.99];
        let model = [0.50, 0.72, 0.79, 0.36];
        assert_eq!(relation_index(RelationRanker::Cosine, &cos, &[]), Some(3));
        assert_eq!(relation_index(RelationRanker::Model, &cos, &model), Some(2));
        assert_eq!(
            relation_index(RelationRanker::Fusion, &cos, &model),
            Some(1)
        );
        assert_eq!(
            relation_index(RelationRanker::Fusion, &[0.7, 0.7], &[0.5, 0.5]),
            Some(0)
        );
    }
}
