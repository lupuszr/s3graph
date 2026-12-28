//! Keep competing verified answers until the end of a walk. A retrieval
//! hit is evidence for a path, never a substitute for its RDF bindings.
use super::*;
use crate::policy::answer::{AnswerModel, Kind, Prediction, select};

#[derive(Default, Debug, Serialize)]
pub struct RecallTrace {
    pub kept: usize,
    pub skipped: usize,
    pub supported: usize,
    pub extra_checks: usize,
    pub rescored: usize,
    pub switched: bool,
    pub model_modes: Option<[usize; 4]>,
    pub model_checks: usize,
}
struct Candidate {
    proposal: Proposal,
    answer: Arc<Answer>,
    rank: f64,
}

#[derive(Default)]
pub(super) struct Recall {
    pub(super) prediction: Option<Prediction>,
    pub(super) keep: bool,
    pub(super) capture: bool,
    saved: Vec<Candidate>,
    pub(super) trace: RecallTrace,
}
impl SemanticZipper<'_> {
    /// Retain the verified alternatives of this walk without changing
    /// traversal priorities, adding a challenger, or changing the winner.
    pub fn with_verified_alternatives(mut self) -> Result<Self> {
        let a = self.agent.as_mut().context("enable autonomous planning")?;
        ensure!(
            !self.begun && self.learned.is_some() && a.recall.is_none(),
            "expected a fresh autonomous cursor with a question policy"
        );
        a.recall = Some(Box::new(Recall {
            capture: true,
            ..Default::default()
        }));
        Ok(self)
    }

    /// Select from the answers already verified on this cursor. The incumbent
    /// includes any completed fact review. Returning None preserves that result.
    pub fn select_verified(
        &self,
        selector: &select::Selector,
        profile: &AnswerModel,
    ) -> Result<Option<&Answer>> {
        let agent = self.agent.as_ref().context("missing agent")?;
        let state = agent
            .recall
            .as_ref()
            .filter(|r| r.capture)
            .context("enable verified alternatives")?;
        let (Some(best), Some(winner)) = (&self.best, &agent.winner) else {
            return Ok(None);
        };
        if winner.split || self.staged.is_some() || best.sparql.as_deref() != Some(&winner.query) {
            return Ok(None);
        }
        let rivals: Vec<_> = state
            .saved
            .iter()
            .filter(|c| c.proposal.source == winner.source && c.proposal.query != winner.query)
            .collect();
        if rivals.is_empty() {
            return Ok(None);
        }
        let paths: Vec<_> = std::iter::once(winner.path.steps())
            .chain(rivals.iter().map(|c| c.proposal.path.steps()))
            .collect();
        let reviewed = self.reviewed_values();
        let views: Vec<_> = std::iter::once(reviewed.as_deref().unwrap_or(&best.values))
            .chain(rivals.iter().map(|c| c.answer.values.as_slice()))
            .zip(&paths)
            .map(|(values, path)| select::Candidate { values, path })
            .collect();
        let q = self
            .learned
            .as_ref()
            .context("missing question policy")?
            .question;
        let choice = selector.choose(profile, q, &views)?;
        Ok(choice
            .index
            .checked_sub(1)
            .map(|i| rivals[i].answer.as_ref()))
    }

    /// Cache complete verified results for final selection; optionally use
    /// an independently trained question-to-answer profile.
    pub fn with_answer_selection(
        mut self,
        retain: bool,
        model: Option<&AnswerModel>,
    ) -> Result<Self> {
        let a = self.agent.as_mut().context("enable autonomous planning")?;
        ensure!(
            !self.begun && a.recall.is_none() && (retain || model.is_some()),
            "expected fresh answer selection"
        );
        let prediction = model
            .map(|m| {
                m.bind(
                    self.learned
                        .as_ref()
                        .context("answer scoring needs the question vector")?
                        .question,
                )
            })
            .transpose()?;
        let mut state = Recall {
            prediction,
            keep: retain,
            ..Default::default()
        };
        state.trace.model_modes = state.prediction.as_ref().map(Prediction::modes);
        a.recall = Some(Box::new(state));
        Ok(self)
    }
    pub fn recall_trace(&self) -> Option<&RecallTrace> {
        Some(&self.agent.as_ref()?.recall.as_ref()?.trace)
    }
}

// Aggregate E5 support for the exact directed one-hop path. This is also
// available to a path rediscovered by the walker. Never conflate namespaces.
fn support(z: &SemanticZipper<'_>, path: &Path) -> f64 {
    let [edge] = path.trail.as_slice() else {
        return 0.;
    };
    if edge.source != 0 {
        return 0.;
    }
    let mut total = 0.;
    for (i, h) in z.hits.iter().enumerate() {
        let t = &h.context.statement;
        let root = if edge.inverse { &t.object } else { &t.subject };
        if t.predicate == edge.statement.predicate
            && matches!(root,Term::NamedNode(n) if n==&path.root)
        {
            total += 1. / (1. + i as f64);
        }
    }
    total.min(1.5) * (0.12 + 0.20 * z.lang.mention(&Term::NamedNode(path.root.clone())))
}

impl Recall {
    pub(super) fn preview(&self, z: &SemanticZipper<'_>, path: &Path) -> f64 {
        let e = path.trail.last().unwrap();
        let mut score = if self.keep {
            0.5 * support(z, path)
        } else {
            0.
        };
        if let Some(m) = &self.prediction {
            score += m.path(e.inverse, path.trail.len());
            if result_form(z.lang.form, e.end()) == Form::Select {
                score += m.kind(Kind::of(e.end()));
            }
        }
        score
    }
    pub(super) fn verified(&mut self, z: &SemanticZipper<'_>, p: &mut Proposal, values: &[Term]) {
        if let Some(m) = &self.prediction {
            let e = p.path.trail.last().unwrap();
            if result_form(z.lang.form, e.end()) == Form::Select {
                // Replace the sample estimate by a score for the whole set.
                p.score += m.set(values) - m.kind(Kind::of(e.end()));
                self.trace.model_checks += 1;
            }
        }
    }
    pub(super) fn remember(
        &mut self,
        z: &mut SemanticZipper<'_>,
        p: &Proposal,
        answer: &Arc<Answer>,
    ) {
        if !(self.keep || self.capture) || p.split {
            return;
        }
        let charge = size_of::<Candidate>()
            + size_of::<Answer>()
            + 2 * p.query.len()
            + p.path.root.as_str().len()
            + p.path
                .trail
                .iter()
                .map(|e| e.bytes() + size_of::<Arc<Edge>>())
                .sum::<usize>()
            + answer.values.capacity() * size_of::<Term>()
            + answer
                .values
                .iter()
                .map(|v| v.to_string().len())
                .sum::<usize>();
        if self.saved.len() >= z.budget.beam
            || charge > z.budget.max_memory.saturating_sub(z.cost.retained)
        {
            self.trace.skipped += 1;
            return;
        }
        let evidence = if self.keep { support(z, &p.path) } else { 0. };
        self.trace.supported += usize::from(evidence > 0.);
        self.trace.kept += 1;
        z.cost.retained += charge;
        self.saved.push(Candidate {
            proposal: p.clone(),
            answer: answer.clone(),
            rank: p.score + 0.5 * evidence,
        });
    }
}

impl Explorer<'_> {
    // Give one retrieval-supported rival a verification slot before the
    // controller consumes the exploration allowance.
    pub(super) fn challenger(&self, z: &SemanticZipper<'_>) -> Option<usize> {
        let r = self.recall.as_ref()?;
        if !r.keep
            || r.trace.extra_checks > 0
            || self.tried.len() >= z.budget.beam
            || self.stats.expanded > 0
        {
            return None;
        }
        let winner = self.winner.as_ref()?;
        let floor = support(z, &winner.path);
        self.queue
            .iter()
            .enumerate()
            .map(|(i, p)| (i, support(z, &p.path)))
            .filter(|(_, score)| *score > floor && *score > 0.0)
            .max_by(|(i, a), (j, b)| a.total_cmp(b).then_with(|| j.cmp(i)))
            .map(|(i, _)| i)
    }

    pub(in crate::zipper) fn finish_recall(&mut self, best: &mut Option<Arc<Answer>>) {
        let Some(r) = self.recall.as_mut().filter(|r| r.keep) else {
            return;
        };
        let Some(w) = self.winner.as_ref() else {
            return;
        };
        if !r
            .saved
            .iter()
            .any(|c| c.proposal.source == w.source && c.proposal.query == w.query)
        {
            return;
        }
        r.trace.rescored = r.saved.len();
        let Some(c) = r.saved.iter().max_by(|a, b| {
            a.rank
                .total_cmp(&b.rank)
                .then_with(|| b.proposal.query.cmp(&a.proposal.query))
        }) else {
            return;
        };
        if c.proposal.query != w.query || c.proposal.source != w.source {
            self.winner = Some(c.proposal.clone());
            *best = Some(c.answer.clone());
            r.trace.switched = true;
        }
    }
}
