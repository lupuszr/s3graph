//! Enumerate predicates before spending any probes on their values.
//! The search beam limits candidate nodes, not the predicate set of a focus.
mod beam;
mod explore;
mod facts;
mod routing;
mod steer;
use super::*;
use crate::zipper::decision::{Decision, DecisionModel, Request};
pub use explore::{Exploration, ExplorationTrace, OnDefer};
pub use facts::{FactOperation, FactOptions, FactScope, FactSelection, FactVote};
pub use routing::Routing;

#[derive(Default, Debug, Clone, Serialize)]
pub struct DirectionStats {
    pub beam_peak: usize,
    pub beam_layers: usize,
    pub beam_foci: usize,
    pub beam_pages: usize,
    pub anchor_scores: usize,
    pub semantic_scores: usize,
    pub semantic_reorders: usize,
    pub relation_stops: usize,
    pub max_relation_reads: u64,
    pub inventory_reads: u64,
    pub page_reads: u64,
    pub partial_inventories: usize,
    pub route_calls: usize,
    pub direct_routes: usize,
    pub side_routes: usize,
    pub foci: usize,
    pub inventories: usize,
    pub predicates: usize,
    pub pages: usize,
    pub continuations: usize,
    pub queued: usize,
    pub model_foci: usize,
    pub model_options: usize,
    pub calls: usize,
    pub choices: usize,
    pub followed_choices: usize,
}

struct Branch {
    action: Move,
    offset: usize,
    bonus: f64,
}
impl Branch {
    fn size(&self) -> usize {
        let a = &self.action;
        std::mem::size_of::<Self>()
            + a.key.focus.as_str().len()
            + a.key.predicate.as_ref().map_or(0, |n| n.as_str().len())
            + a.path.root.as_str().len()
            + a.path.trail.iter().map(|e| e.bytes()).sum::<usize>()
    }
}
struct Survey {
    semantic: bool,
    origin: Move,
    planned: bool,
    order: [bool; 2],
    first: Option<Branch>,
    chosen_side: bool,
    scanned: usize,
    branches: Vec<Branch>,
    judged: usize,
}
pub(super) struct Directions<'a> {
    pub(super) pilot: Option<Box<explore::Pilot<'a>>>,
    steering: Option<Box<steer::Steering<'a>>>,
    beam: Option<beam::Beam>,
    routing: Routing,
    semantic: bool,
    relation_limit: Option<u64>,
    relation_used: HashMap<Key, u64>,
    pages_only: bool,
    model: Option<&'a dyn DecisionModel>,
    rounds: usize,
    promote: bool,
    pending: Option<Survey>,
    // A directed predicate can have more pages even when node discovery is done.
    ready: Vec<Branch>,
    seen: HashSet<(usize, NamedNode)>,
    stats: DirectionStats,
    bonus: f64,
}
impl<'a> SemanticZipper<'a> {
    /// Continue unbound neighborhoods page by page. Useful as a paging control.
    pub fn with_paging(self) -> Result<Self> {
        self.traversal(true)
    }
    /// Enumerate both directions of each selected focus before following predicates.
    pub fn with_predicates(self) -> Result<Self> {
        self.traversal(false)
    }
    fn traversal(mut self, pages_only: bool) -> Result<Self> {
        let agent = self
            .agent
            .as_mut()
            .context("traversal requires autonomous mode")?;
        ensure!(
            !self.begun && agent.directions.is_none() && agent.guide.is_none(),
            "expected a fresh autonomous cursor"
        );
        agent.directions = Some(Directions {
            beam: None,
            steering: None,
            routing: Routing::default(),
            semantic: false,
            relation_limit: None,
            relation_used: HashMap::new(),
            pilot: None,
            pages_only,
            model: None,
            rounds: 0,
            promote: false,
            pending: None,
            ready: vec![],
            seen: HashSet::new(),
            stats: DirectionStats::default(),
            bonus: 0.,
        });
        Ok(self)
    }
    /// During the first `rounds` nonempty surveys, compare all directed
    /// predicates in batches. Promotion also affects verified path ranking.
    pub fn with_direction_model(
        mut self,
        model: &'a dyn DecisionModel,
        rounds: usize,
        promote: bool,
    ) -> Result<Self> {
        let walker = self
            .agent
            .as_mut()
            .and_then(|a| a.directions.as_mut())
            .context("enable predicate traversal first")?;
        ensure!(
            !self.begun
                && !walker.pages_only
                && walker.model.is_none()
                && walker.pilot.is_none()
                && rounds > 0,
            "invalid direction model"
        );
        walker.model = Some(model);
        walker.rounds = rounds;
        walker.promote = promote;
        Ok(self)
    }
    /// Reorder directed predicates before value reads and/or limit physical
    /// reads per (source, focus, direction, predicate) for this entire cursor.
    /// Final answer verification uses the independent outer budget.
    pub fn with_predicate_options(
        mut self,
        semantic: bool,
        relation_limit: Option<u64>,
    ) -> Result<Self> {
        ensure!(
            !self.begun && (!semantic || self.learned.is_some()),
            "semantic routing requires a question policy before traversal"
        );
        ensure!(relation_limit != Some(0), "zero relation allowance");
        let d = self
            .agent
            .as_mut()
            .and_then(|a| a.directions.as_mut())
            .context("enable predicate traversal first")?;
        ensure!(!d.pages_only, "predicate traversal required");
        d.semantic = semantic;
        d.relation_limit = relation_limit;
        Ok(self)
    }
    pub fn direction_stats(&self) -> Option<&DirectionStats> {
        self.agent.as_ref()?.directions.as_ref().map(|d| &d.stats)
    }
}
impl Directions<'_> {
    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some()
            || self.beam.as_ref().is_some_and(beam::Beam::waiting)
            || !self.ready.is_empty()
            || self.pilot.as_ref().is_some_and(|p| p.waiting())
    }
    pub(super) fn bonus(&mut self) -> f64 {
        std::mem::take(&mut self.bonus)
    }
    fn reserve(z: &mut SemanticZipper<'_>, bytes: usize) -> Result<()> {
        ensure!(
            bytes <= z.budget.max_memory.saturating_sub(z.cost.retained),
            Stop::Memory
        );
        z.cost.retained += bytes;
        Ok(())
    }
    fn probe(z: &mut SemanticZipper<'_>) -> Result<()> {
        ensure!(z.cost.probes < z.budget.max_probes, Stop::Probes);
        z.cost.probes += 1;
        Ok(())
    }
    fn priority(z: &SemanticZipper<'_>, schema: &Ontology<'_>, a: &Move) -> f64 {
        let p = a.key.predicate.as_ref().unwrap();
        let mut value = z.lang.relation(p).max(z.lang.role_match(p)) * 0.24;
        if let Some(t) = schema.endpoint(p, a.key.inverse) {
            value += 0.11 * schema.affinity(z, t)
        }
        if let Some(policy) = &z.learned {
            let mut steps = a.path.steps();
            steps.push(crate::policy::Step {
                predicate: p.clone(),
                inverse: a.key.inverse,
            });
            value += policy.question.adjustment(&steps, true);
        }
        value
            + if z.lang.enabled && a.key.inverse {
                -0.022
            } else {
                0.
            }
    }
    fn describe(z: &SemanticZipper<'_>, schema: &Ontology<'_>, a: &Move) -> String {
        let k = &a.key;
        let p = k.predicate.as_ref().unwrap();
        let mut text = z.labels.name(&a.path.root);
        for edge in &a.path.trail {
            let label = z.labels.name(&edge.statement.predicate);
            let next = if let Term::NamedNode(n) = edge.end() {
                z.labels.name(n)
            } else {
                "value".into()
            };
            text.push_str(&if edge.inverse {
                format!(" <-[{label}]- {next}")
            } else {
                format!(" -[{label}]-> {next}")
            });
        }
        let label = z.labels.name(p);
        let end = schema
            .endpoint(p, k.inverse)
            .map(|n| z.labels.name(n))
            .unwrap_or_else(|| "value".into());
        let arrow = if k.inverse {
            format!(" <-[{label}]- {end}")
        } else {
            format!(" -[{label}]-> {end}")
        };
        // Keep the actual decision edge when the preceding path is long.
        text.chars()
            .rev()
            .take(96)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .chain(arrow.chars().take(152))
            .collect()
    }
    fn survey(
        &mut self,
        z: &mut SemanticZipper<'_>,
        schema: &Ontology<'_>,
        deadline: Instant,
    ) -> Result<()> {
        let remaining = self.remaining()?;
        let survey = self.pending.as_mut().unwrap();
        if !survey.planned {
            if self.routing.choose_first || remaining.is_some() {
                survey.plan(
                    z,
                    schema,
                    self.pilot.as_deref(),
                    &mut self.stats,
                    self.routing,
                    deadline,
                )?;
            }
            survey.planned = true;
        }
        // A model can prioritize an actual relation, never erase the rest
        // of the neighborhood. Resume discovery if verification is inconclusive.
        if let Some(branch) = survey.first.take() {
            let i = self.ready.len();
            self.ready.push(branch);
            let res = self.read_page(z, i, deadline);
            // Keep the subsequent inventory canonical. A later pilot may
            // inspect this relation again, including its continuation.
            if self.ready.len() > i {
                z.cost.retained -= self.ready.remove(i).size();
            }
            self.stats.queued = self.ready.len();
            return res;
        }
        let origin = &survey.origin;
        if survey.scanned < 2 {
            let key = &origin.key;
            let batch = self.routing.batch_expansion
                && survey.scanned == 0
                && !survey.chosen_side
                && z.sources[key.source].reader().is_some()
                && z.cost.probes + 1 < z.budget.max_probes;
            let count = if batch { 2 } else { 1 };
            let sides = &survey.order[survey.scanned..survey.scanned + count];
            for _ in sides {
                Self::probe(z)?;
            }
            // Reserve at least half the remaining reads for testing specific
            // predicates. A partial inventory is only a source of proposals.
            let allowance =
                remaining.map(|n| n.div_ceil(2 * (2 - survey.scanned) as u64 / count as u64));
            let before = z.cost.reads + z.cost.http;
            let result = z.sources[key.source].predicate_prefix(
                &key.focus,
                sides,
                deadline,
                &z.budget,
                &mut z.cost,
                allowance,
            );
            self.stats.inventory_reads += z.cost.reads + z.cost.http - before;
            let (mut names, partial) = result?;
            self.stats.partial_inventories += usize::from(partial);
            let mut added = Vec::new();
            let mut size = 0;
            for &inverse in sides {
                for predicate in std::mem::take(&mut names[inverse as usize]) {
                    let mut a = origin.clone();
                    a.key.inverse = inverse;
                    a.key.predicate = Some(predicate);
                    a.utility += Self::priority(z, schema, &a);
                    let branch = Branch {
                        action: a,
                        offset: 0,
                        bonus: 0.,
                    };
                    size += branch.size();
                    ensure!(
                        size <= z.budget.max_memory.saturating_sub(z.cost.retained),
                        Stop::Memory
                    );
                    added.push(branch);
                }
            }
            Self::reserve(z, size)?;
            self.stats.predicates += added.len();
            self.stats.inventories += count;
            survey.branches.extend(added);
            survey.scanned += count;
            if survey.scanned == 2 {
                survey
                    .branches
                    .sort_by(|a, b| b.action.utility.total_cmp(&a.action.utility));
                if self.semantic {
                    let q = z
                        .learned
                        .as_ref()
                        .context("missing question vector")?
                        .question;
                    let old = survey.branches.first().map(|b| b.action.key.clone());
                    for b in &mut survey.branches {
                        if let Some(cos) =
                            q.centered_predicate(b.action.key.predicate.as_ref().unwrap())
                        {
                            b.action.utility += f64::from(cos);
                            self.stats.semantic_scores += 1;
                        }
                    }
                    survey
                        .branches
                        .sort_by(|a, b| b.action.utility.total_cmp(&a.action.utility));
                    if survey.branches.first().map(|b| &b.action.key) != old.as_ref() {
                        self.stats.semantic_reorders += 1;
                    }
                }
            }
            return Ok(());
        }
        let n = survey.branches.len();
        if let Some(model) = self.model
            && self.stats.model_foci < self.rounds
            && n > 1
            && survey.judged < n
            && z.question.len() <= 4096
        {
            // Save pending choices for a grant instead of scoring a direction we cannot read.
            ensure!(z.cost.probes < z.budget.max_probes, Stop::Probes);
            // No singleton tail. No predicate is removed before inference.
            let left = n - survey.judged;
            let end = survey.judged + if left == 13 { 11 } else { left.min(12) };
            let group = &mut survey.branches[survey.judged..end];
            let input = Request {
                question: z.question.into(),
                paths: group
                    .iter()
                    .map(|b| Self::describe(z, schema, &b.action))
                    .collect(),
                check: None,
                context: None,
            };
            let start = Instant::now();
            ensure!(start < deadline, Stop::Time);
            self.stats.calls += 1;
            let decision = model.decide(&input, deadline - start);
            z.cost.model_us += start.elapsed().as_micros() as u64;
            let result = decision?;
            result.validate(&input)?;
            let Decision::Choice {
                probabilities,
                abstain,
            } = result
            else {
                unreachable!()
            };
            let best = (0..group.len())
                .max_by(|&i, &j| probabilities[i].total_cmp(&probabilities[j]))
                .unwrap();
            let runner = probabilities
                .iter()
                .enumerate()
                .filter_map(|(i, &v)| (i != best).then_some(v))
                .fold(abstain, f64::max);
            let margin = (probabilities[best] - runner).max(0.);
            if margin > 0. {
                group[best].bonus = 0.30 * margin;
                group[best].action.utility += group[best].bonus;
                self.stats.choices += 1;
            }
            self.stats.model_options += group.len();
            survey.judged = end;
            return Ok(());
        }
        if survey.judged > 0 {
            self.stats.model_foci += 1;
        }
        let survey = self.pending.take().unwrap();
        if let Some(pilot) = &mut self.pilot {
            pilot.observed(z, &survey.origin, &survey.branches);
        }
        self.ready.extend(survey.branches);
        self.stats.queued = self.ready.len();
        self.stats.foci += 1;
        Ok(())
    }
    pub(super) fn step(
        &mut self,
        z: &mut SemanticZipper<'_>,
        schema: &Ontology<'_>,
        deadline: Instant,
    ) -> Result<()> {
        if self.pending.is_some() {
            return self.survey(z, schema, deadline);
        }
        if let Some(mut pilot) = self.pilot.take() {
            let result = pilot.step(self, z, schema, deadline);
            self.pilot = Some(pilot);
            if result? {
                return Ok(());
            }
        }
        if self.beam_step(z, deadline)? {
            return Ok(());
        }
        // The last layer can consist entirely of foci already visited by
        // the pilot. Let the cursor report Drained instead of a GET limit.
        if self.beam.is_some() && z.frontier.is_empty() && !self.waiting() {
            return Ok(());
        }
        let next = z.next();
        let best = self
            .ready
            .iter()
            .enumerate()
            .max_by(|(i, a), (j, b)| {
                a.action
                    .utility
                    .total_cmp(&b.action.utility)
                    .then_with(|| j.cmp(i))
            })
            .map(|(i, _)| i);
        if let Some(i) = next
            && best.is_none_or(|j| z.frontier[i].utility > self.ready[j].action.utility)
        {
            let origin = z.frontier[i].clone();
            if self.pages_only {
                let b = Branch {
                    action: origin,
                    offset: 0,
                    bonus: 0.,
                };
                Self::reserve(z, b.size())?;
                z.frontier.remove(i);
                self.ready.push(b);
            } else {
                self.begin(z, origin)?;
            }
            return Ok(());
        }
        self.read_page(z, best.context(Stop::Requests)?, deadline)
    }
    fn begin(&mut self, z: &mut SemanticZipper<'_>, origin: Move) -> Result<()> {
        let key = &origin.key;
        let id = (key.source, key.focus.clone());
        if !self.seen.contains(&id) {
            Self::reserve(z, std::mem::size_of_val(&id) + id.1.as_str().len())?;
            self.seen.insert(id);
            self.pending = Some(Survey {
                semantic: self.semantic,
                origin: origin.clone(),
                planned: false,
                order: [false, true],
                first: None,
                chosen_side: false,
                scanned: 0,
                branches: vec![],
                judged: 0,
            });
        }
        z.frontier
            .retain(|a| a.key.source != key.source || a.key.focus != key.focus);

        Ok(())
    }
    fn discard(&mut self, z: &mut SemanticZipper<'_>, i: usize) {
        z.cost.retained -= self.ready.remove(i).size();
        self.stats.relation_stops += 1;
        self.stats.queued = self.ready.len();
    }
    fn read_page(&mut self, z: &mut SemanticZipper<'_>, i: usize, deadline: Instant) -> Result<()> {
        let remaining = self.remaining()?;
        let branch = &self.ready[i];
        let key = &branch.action.key;
        let allowance = if let Some(cap) = self.relation_limit.filter(|_| key.predicate.is_some()) {
            if !self.relation_used.contains_key(key) {
                Self::reserve(
                    z,
                    size_of::<(Key, u64)>()
                        + key.focus.as_str().len()
                        + key.predicate.as_ref().unwrap().as_str().len(),
                )?;
                self.relation_used.insert(key.clone(), 0);
            }
            let left = cap.saturating_sub(self.relation_used[key]);
            if left == 0 {
                self.discard(z, i);
                return Ok(());
            }
            Some(left.min(remaining.unwrap_or(u64::MAX)))
        } else {
            remaining
        };
        Self::probe(z)?;
        z.cost.predicate_probes += usize::from(key.predicate.is_some());
        let rd = z.sources[key.source].reader();
        let before = z.cost.reads + z.cost.http;
        let mut fetch = || {
            z.sources[key.source].edges(key, Some(branch.offset), deadline, &z.budget, &mut z.cost)
        };
        let result = if let (Some(rd), Some(n)) = (rd, allowance) {
            probes::bounded(rd, n, fetch)
        } else {
            fetch()
        };
        let spent = z.cost.reads + z.cost.http - before;
        self.stats.page_reads += spent;
        if let Some(used) = self.relation_used.get_mut(key) {
            *used += spent;
            self.stats.max_relation_reads = self.stats.max_relation_reads.max(*used);
            if *used == self.relation_limit.unwrap()
                && remaining.is_none_or(|n| spent < n)
                && result
                    .as_ref()
                    .is_err_and(|e| e.downcast_ref::<Stop>() == Some(&Stop::Exploration))
            {
                // A truncated probe cannot be reviewed as a complete relation.
                self.discard(z, i);
                return Ok(());
            }
        }
        let mut rows = result?;
        let action = branch.action.clone();
        if self.promote {
            self.bonus = branch.bonus;
        }
        if branch.bonus > 0. && branch.offset == 0 {
            self.stats.followed_choices += 1;
        }
        self.stats.pages += 1;
        self.stats.continuations += usize::from(branch.offset > 0);
        if rows.len() > z.budget.fanout {
            rows.pop();
            let branch = &mut self.ready[i];
            branch.offset = branch
                .offset
                .checked_add(rows.len())
                .context("page overflow")?;
            branch.action.utility -= 0.05;
        } else {
            z.cost.retained -= self.ready.remove(i).size();
        }
        self.stats.queued = self.ready.len();
        z.sequence += 1;
        z.pending = Some(Pending {
            action,
            items: rows.into_iter().map(Arc::new).collect(),
        });
        Ok(())
    }
}
