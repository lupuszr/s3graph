//! A bounded interaction over observed edges. A peek uses the same inventory as
//! a later visit. All sampled pages still enter the ordinary proposal pipeline.
mod tools;
use super::*;
use crate::zipper::decision::Observation;
use tools::{Review, Tools};
pub(super) fn recent(events: &[String]) -> Vec<String> {
    events
        .iter()
        .rev()
        .take(4)
        .rev()
        .map(|s| s.chars().take(180).collect())
        .collect()
}
pub(super) fn relation_schema(z: &SemanticZipper<'_>, schema: &Ontology<'_>, e: &Edge) -> String {
    let p = &e.statement.predicate;
    let ty = |inverse| {
        schema
            .endpoint(p, inverse)
            .map(|c| short(&z.labels.name(c)))
            .unwrap_or_else(|| "?".into())
    };
    let mut hint = format!(
        "{} domain {} range {}",
        relation(z, p, e.inverse),
        ty(true),
        ty(false)
    );
    if let Some(inv) = schema.inverse.get(p) {
        hint.push_str(&format!(" inverse {}", short(&z.labels.name(inv))))
    }
    for (name, rev) in schema.property_consequences(p).into_iter().take(2) {
        hint.push_str(&format!(" implies {}", relation(z, name, rev ^ e.inverse)));
    }
    hint
}

/// At most one extra planner-selected branch when the initial choice is inconclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum OnDefer {
    #[default]
    Resume,
    Inspect,
    Follow,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Exploration {
    /// Number of decisions, independently of the probe and time budgets.
    pub turns: usize,
    /// Show one concrete endpoint and the observed page count per predicate.
    pub show_samples: bool,
    /// Include the last four recorded events in decision inputs.
    pub history: bool,
    /// Offer a return while a parent frame and another turn remain.
    pub backtrack: bool,
    /// Optional planner lookahead after the model declines the initial choice.
    pub on_defer: OnDefer,
    /// Ask whether a newly reached branch is useful before selecting an edge.
    pub branch_check: bool,
}
impl Default for Exploration {
    fn default() -> Self {
        Self {
            turns: 4,
            show_samples: true,
            history: true,
            backtrack: true,
            on_defer: OnDefer::Resume,
            branch_check: false,
        }
    }
}

#[derive(Default, Debug, Serialize)]
pub struct ExplorationTrace {
    pub calls: usize,
    pub review_calls: usize,
    pub voted: usize,
    pub accepted: usize,
    pub ontology_reads: usize,
    pub discarded: usize,
    pub pages: usize,
    pub peeks: usize,
    pub follows: usize,
    pub returns: usize,
    pub answers: usize,
    pub deferrals: usize,
    pub planner_peeks: usize,
    pub planner_follows: usize,
    pub back_offers: usize,
    pub checks: usize,
    pub stays: usize,
    pub promoted: usize,
    /// Bounded observations and selected actions, in execution order.
    pub events: Vec<String>,
}

impl<'a> SemanticZipper<'a> {
    /// Attach after with_predicates, before the first think call.
    pub fn with_exploration(
        mut self,
        model: &'a dyn DecisionModel,
        options: Exploration,
    ) -> Result<Self> {
        let d = self
            .agent
            .as_mut()
            .and_then(|a| a.directions.as_mut())
            .context("enable predicate traversal before exploration")?;
        ensure!(
            !self.begun
                && !d.pages_only
                && d.model.is_none()
                && d.pilot.is_none()
                && (!options.branch_check || options.backtrack)
                && (1..=16).contains(&options.turns),
            "invalid exploration configuration"
        );
        d.pilot = Some(Box::new(Pilot {
            model,
            options,
            trace: Default::default(),
            stack: vec![],
            peek: None,
            finished: false,
            promote: None,
            rejected: None,
            tools: None,
        }));
        Ok(self)
    }
    pub fn exploration_trace(&self) -> Option<&ExplorationTrace> {
        Some(
            &self
                .agent
                .as_ref()?
                .directions
                .as_ref()?
                .pilot
                .as_ref()?
                .trace,
        )
    }
}

const WIDTH: usize = 4;
struct Sample {
    edge: Arc<Edge>,
    count: usize,
    more: bool,
    inspected: Option<String>,
    visited: bool,
    review: Review,
}
struct Frame {
    origin: Move,
    checked: bool,
    schema_seen: bool,
    retained: usize,
    samples: Vec<Sample>,
}
impl Frame {
    fn child(&self, i: usize, node: &NamedNode) -> Move {
        let mut child = self.origin.clone();
        child.key.focus = node.clone();
        child.key.inverse = false;
        child.key.predicate = None;
        child.path.trail.push(self.samples[i].edge.clone());
        child.path.weight -= 0.074;
        child.utility *= 0.85;
        child
    }
    fn new(origin: Move) -> Self {
        Self {
            origin,
            checked: false,
            schema_seen: false,
            retained: 0,
            samples: vec![],
        }
    }
}
enum Action {
    Inspect(usize),
    Ontology,
    Discard,
    Answer(usize),
    Follow(usize),
    Explore(usize),
    Back,
    Stay,
    Defer,
}

pub(in crate::zipper::agent) struct Pilot<'a> {
    pub(in crate::zipper::agent) model: &'a dyn DecisionModel,
    pub(in crate::zipper::agent) rejected: Option<Vec<(usize, String)>>,
    tools: Option<Tools<'a>>,
    pub(super) options: Exploration,
    pub(in crate::zipper::agent) trace: ExplorationTrace,
    stack: Vec<Frame>,
    peek: Option<usize>,
    finished: bool,
    pub(in crate::zipper::agent) promote: Option<(usize, String, f64)>,
}
fn short(s: &str) -> String {
    s.split_whitespace()
        .take(12)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(64)
        .collect()
}
fn endpoint(z: &SemanticZipper<'_>, e: &Edge) -> String {
    match e.end() {
        Term::NamedNode(n) => short(&z.labels.name(n)),
        Term::Literal(l) => short(l.value()),
        Term::BlankNode(_) => "blank node".into(),
    }
}
fn relation(z: &SemanticZipper<'_>, p: &NamedNode, inverse: bool) -> String {
    let name = short(&z.labels.name(p));
    if inverse {
        format!("<-[{name}]-")
    } else {
        format!("-[{name}]->")
    }
}
pub(super) fn step_label(z: &SemanticZipper<'_>, e: &Edge) -> String {
    format!(
        "{} {}",
        relation(z, &e.statement.predicate, e.inverse),
        endpoint(z, e)
    )
}

impl Pilot<'_> {
    pub(super) fn observed_focus(&self) -> Option<&NamedNode> {
        self.stack.last().map(|f| &f.origin.key.focus)
    }
    pub(super) fn observed_edges(&self) -> impl Iterator<Item = &Edge> {
        self.stack
            .last()
            .into_iter()
            .flat_map(|frame| frame.samples.iter().map(|sample| sample.edge.as_ref()))
    }
    pub(super) fn waiting(&self) -> bool {
        !self.finished && !self.stack.is_empty()
    }
    pub(super) fn observed(&mut self, z: &SemanticZipper<'_>, origin: &Move, branches: &[Branch]) {
        if self.finished {
            return;
        }
        if self.stack.is_empty() {
            self.stack.push(Frame::new(origin.clone()));
        }
        let summary = branches
            .iter()
            .take(WIDTH)
            .map(|b| {
                let k = &b.action.key;
                relation(z, k.predicate.as_ref().unwrap(), k.inverse)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let inventory = format!(
            "{} has {} directions [{}]",
            short(&z.labels.name(&origin.key.focus)),
            branches.len(),
            summary
        );
        if let Some(i) = self.peek.take() {
            self.stack.last_mut().unwrap().samples[i].inspected = Some(inventory.clone());
        }
        self.trace.events.push(inventory);
    }
    fn idle(&self) -> bool {
        self.active()
            && self.peek.is_none()
            && self.tools.as_ref().is_none_or(|t| t.pending.is_none())
    }
    pub(super) fn return_from(&self) -> Option<&Move> {
        (self.idle() && self.options.backtrack && self.stack.len() > 1)
            .then(|| &self.stack.last().unwrap().origin)
    }
    // Sampled edges are already visible to the cursor. Opening a child
    // consumes the ordinary predicate inventory and page budgets.
    pub(super) fn children(
        &self,
        d: &Directions<'_>,
        z: &SemanticZipper<'_>,
    ) -> Vec<(usize, Move)> {
        let Some(frame) = self.stack.last() else {
            return vec![];
        };
        if !self.idle()
            || self.trace.calls + 1 >= self.options.turns
            || frame.origin.path.trail.len() + 1 >= z.budget.max_depth
        {
            return vec![];
        }
        let mut nodes = HashSet::new();
        let mut children = vec![];
        for (i, s) in frame.samples.iter().enumerate() {
            let Term::NamedNode(node) = s.edge.end() else {
                continue;
            };
            let known = s.inspected.is_some();
            if s.visited
                || !nodes.insert(node)
                || (!known && d.seen.contains(&(frame.origin.key.source, node.clone())))
                || z.budget.max_probes.saturating_sub(z.cost.probes) < if known { 1 } else { 3 }
            {
                continue;
            }
            children.push((i, frame.child(i, node)));
            if children.len() == 2 {
                break;
            }
        }
        children
    }
    pub(super) fn follow_sample(
        &mut self,
        z: &mut SemanticZipper<'_>,
        d: &mut Directions<'_>,
        i: usize,
    ) -> Result<()> {
        let frame = self.stack.last_mut().context("missing focus")?;
        let sample = &frame.samples[i];
        let Term::NamedNode(node) = sample.edge.end() else {
            anyhow::bail!("invalid child")
        };
        let child = frame.child(i, node);
        if sample.inspected.is_none() {
            d.begin(z, child.clone())?;
        }
        frame.samples[i].visited = true;
        self.stack.push(Frame::new(child));
        self.trace.events.push("Followed sampled edge".into());
        self.trace.follows += 1;
        Ok(())
    }
    pub(super) fn return_to_parent(&mut self, z: &mut SemanticZipper<'_>) {
        z.cost.retained -= self.stack.pop().unwrap().retained;
        self.trace.returns += 1;
        self.trace.events.push("Returned to parent".into());
    }
    fn active(&self) -> bool {
        !self.finished && self.trace.calls < self.options.turns
    }
    // Edges are shared with proposals. Only this cursor's sample charge
    // expires on return. Ordinary queued predicate branches keep their charge.
    fn finish(&mut self, z: &mut SemanticZipper<'_>) {
        self.finished = true;
        for frame in self.stack.drain(..) {
            z.cost.retained -= frame.retained;
        }
    }

    // True if we performed a step. False hands the frontier back to best-first search.
    pub(super) fn step(
        &mut self,
        d: &mut Directions<'_>,
        z: &mut SemanticZipper<'_>,
        schema: &Ontology<'_>,
        deadline: Instant,
    ) -> Result<bool> {
        if self.score_pending(z, deadline)? {
            return Ok(true);
        }
        if !self.active() || z.question.len() > 4096 {
            self.finish(z);
            return Ok(false);
        }
        let Some(frame) = self.stack.last_mut() else {
            return Ok(false);
        };
        let key = &frame.origin.key;
        let remaining = z.budget.max_probes.saturating_sub(z.cost.probes);
        let next = d.ready.iter().position(|b| {
            b.offset == 0 && b.action.key.source == key.source && b.action.key.focus == key.focus
        });
        if frame.samples.len() < WIDTH
            && let Some(i) = next
            && remaining > 0
        {
            d.read_page(z, i, deadline)?;
            let Some(page) = z.pending.as_ref() else {
                // The individual relation ran out of reads. Try the next one.
                return Ok(true);
            };
            self.trace.pages += 1;
            if let Some(edge) = page.items.iter().find(|e| {
                !matches!(e.end(), Term::BlankNode(_))
                    && !matches!(e.end(),Term::NamedNode(n) if frame.origin.path.has(n))
            }) {
                let more = d.ready.iter().any(|b| b.action.key == page.action.key);
                let sample = Sample {
                    edge: edge.clone(),
                    count: page.items.len(),
                    more,
                    inspected: None,
                    visited: false,
                    review: Review::capture(&page.items, self.tools.is_some()),
                };
                let bytes =
                    sample.edge.bytes() + std::mem::size_of::<Sample>() + sample.review.bytes();
                if bytes > z.budget.max_memory.saturating_sub(z.cost.retained) {
                    // The normal planner still consumes this page.
                    self.finish(z);
                } else {
                    Directions::reserve(z, bytes)?;
                    frame.retained += bytes;
                    frame.samples.push(sample);
                }
            }
            return Ok(true);
        }
        if remaining == 0 && frame.samples.is_empty() && next.is_some() {
            return Err(Stop::Probes.into());
        }
        let mut actions = vec![];
        let mut paths = vec![];
        let mut inspected = vec![];
        let can_move = self.trace.calls + 1 < self.options.turns
            && frame.origin.path.trail.len() + 1 < z.budget.max_depth;
        for (i, s) in frame.samples.iter().enumerate() {
            let e = &s.edge;
            let p = &e.statement.predicate;
            let rel = relation(z, p, e.inverse);
            let kind = schema
                .endpoint(p, e.inverse)
                .map(|t| short(&z.labels.name(t)))
                .unwrap_or_else(|| "value".into());
            let details = if self.options.show_samples {
                format!(
                    " (example {}, {}{} seen)",
                    endpoint(z, e),
                    s.count,
                    if s.more { "+" } else { "" }
                )
            } else {
                String::new()
            };
            let mut proposal = frame.origin.path.clone();
            proposal.trail.push(e.clone());
            if pattern(z, &proposal).is_some() {
                let description = format!("{rel} {kind}{details}");
                if self.tools.is_some() {
                    if let Some((action, label)) =
                        s.tool_action(i, &description, self.trace.calls + 1 < self.options.turns)
                    {
                        actions.push(action);
                        paths.push(label);
                    }
                } else {
                    actions.push(Action::Answer(i));
                    paths.push(format!("Answer via {description}"));
                }
            }
            if let Some(info) = &s.inspected {
                inspected.push(info.clone())
            }
        }
        if self.tools.is_some()
            && self.trace.calls + 1 < self.options.turns
            && !frame.samples.is_empty()
        {
            frame.offer_tools(&mut actions, &mut paths);
        }
        let mut nodes = HashSet::new();
        if can_move {
            for (i, s) in frame.samples.iter().enumerate() {
                let Term::NamedNode(node) = s.edge.end() else {
                    continue;
                };
                if s.visited || !nodes.insert(node) {
                    continue;
                }
                let known = s.inspected.is_some();
                if !known && d.seen.contains(&(key.source, node.clone())) {
                    continue;
                }
                let label = if self.options.show_samples {
                    step_label(z, &s.edge)
                } else {
                    relation(z, &s.edge.statement.predicate, s.edge.inverse)
                };
                if remaining >= if known { 1 } else { 3 } {
                    actions.push(Action::Follow(i));
                    paths.push(format!("Follow {label}"));
                }
                if !known && remaining >= 2 {
                    actions.push(Action::Explore(i));
                    paths.push(format!("Explore relations of {label}"));
                }
                if nodes.len() == 3 || actions.len() >= 10 {
                    break;
                }
            }
        }
        let mut branch_evidence = None;
        if self.options.backtrack
            && self.stack.len() > 1
            && self.trace.calls + 1 < self.options.turns
        {
            let parent = &self.stack[self.stack.len() - 2];
            if self.options.branch_check && !self.stack.last().unwrap().checked {
                branch_evidence = Some(
                    paths
                        .iter()
                        .zip(&actions)
                        .filter(|(_, action)| {
                            matches!(action, Action::Answer(_) | Action::Inspect(_))
                        })
                        .map(|(line, _)| {
                            line.strip_prefix("Answer via ").unwrap_or(line).to_owned()
                        })
                        .collect(),
                );
                actions = vec![Action::Stay];
                paths = vec!["Stay on this branch".into()];
            }
            paths.push(format!(
                "Back to {} and try another branch",
                short(&z.labels.name(&parent.origin.key.focus))
            ));
            actions.push(Action::Back);
        }
        if actions.is_empty() {
            self.finish(z);
            return Ok(true);
        }
        if actions.len() == 1 {
            paths.push("Continue ordinary search".into());
            actions.push(Action::Defer);
        }
        let frame = self.stack.last().unwrap();
        let focus = short(&z.labels.name(&frame.origin.key.focus));
        let route = frame
            .origin
            .path
            .trail
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|e| step_label(z, e))
            .collect();
        let history = if self.options.history {
            recent(&self.trace.events)
        } else {
            vec![]
        };
        let req = Request {
            question: z.question.into(),
            paths,
            check: None,
            context: Some(Observation {
                phase: None,
                focus: focus.clone(),
                tools: self.tools.as_ref().map(|t| frame.view(z, schema, t.hints)),
                branch_evidence,
                route,
                inspected,
                recent: history,
                probes_left: remaining,
                turns_left: self.options.turns - self.trace.calls,
            }),
        };
        let start = Instant::now();
        ensure!(start < deadline, Stop::Time);
        let result = self.model.decide(&req, deadline - start);
        z.cost.model_us += start.elapsed().as_micros() as u64;
        let choice = result?;
        choice.validate(&req)?;
        let Decision::Choice {
            probabilities,
            abstain,
        } = choice
        else {
            unreachable!()
        };
        self.trace.calls += 1;
        self.trace.checks += usize::from(actions.iter().any(|a| matches!(a, Action::Stay)));
        let i = (0..actions.len())
            .max_by(|&a, &b| probabilities[a].total_cmp(&probabilities[b]))
            .unwrap();
        let other = probabilities
            .iter()
            .enumerate()
            .filter_map(|(j, p)| (j != i).then_some(*p))
            .fold(abstain, f64::max);
        let margin = probabilities[i] - other;
        self.trace.back_offers += usize::from(actions.iter().any(|a| matches!(a, Action::Back)));
        let deferred = margin <= 0. || matches!(actions[i], Action::Defer);
        let (action, description) = if deferred {
            self.trace.deferrals += 1;
            // Only the first turn may initiate an automatic lookahead. Leave
            // subsequent model choices and any manual return fully explicit.
            let alternative = (self.trace.calls == 1)
                .then(|| {
                    actions.iter().position(|a| {
                        matches!(
                            (self.options.on_defer, a),
                            (OnDefer::Follow, Action::Follow(_))
                                | (OnDefer::Inspect, Action::Explore(_))
                        )
                    })
                })
                .flatten();
            if let Some(k) = alternative {
                (
                    &actions[k],
                    format!("defer, planner chose {}", req.paths[k]),
                )
            } else {
                (&Action::Defer, "defer".into())
            }
        } else {
            (&actions[i], req.paths[i].clone())
        };
        self.trace.events.push(format!("{focus}: {description}"));
        match *action {
            Action::Inspect(k) => {
                let mut observation = req.context.unwrap();
                observation.turns_left -= 1;
                if self.options.history {
                    observation.recent = recent(&self.trace.events)
                }
                self.tools.as_mut().unwrap().pending = Some((k, observation));
            }
            Action::Ontology => {
                self.stack.last_mut().unwrap().schema_seen = true;
                self.trace.ontology_reads += 1;
            }
            Action::Discard => {
                if self.stack.len() == 1
                    && let Some(rejected) = &mut self.rejected
                {
                    rejected.clear();
                }
                self.stack.last_mut().unwrap().discard();
                self.trace.discarded += 1;
            }
            Action::Defer => self.finish(z),
            Action::Stay => {
                self.trace.stays += 1;
                self.stack.last_mut().unwrap().checked = true;
            }
            Action::Back => {
                if self.options.show_samples {
                    let evidence = frame
                        .samples
                        .iter()
                        .take(2)
                        .map(|s| step_label(z, &s.edge))
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.trace
                        .events
                        .push(format!("Left {focus} after seeing [{evidence}]"));
                }
                z.cost.retained -= self.stack.pop().unwrap().retained;
                self.trace.returns += 1;
            }
            Action::Answer(k) => {
                let mut path = frame.origin.path.clone();
                let e = &frame.samples[k].edge;
                path.trail.push(e.clone());
                if let Some((query, _)) = pattern(z, &path) {
                    let source = e.source;
                    if let Some(t) = self.tools.as_mut() {
                        t.selected = self.stack.last_mut().unwrap().commit_review(k, &query);
                    }
                    self.promote = Some((source, query, 0.30 * margin));
                }
                self.trace.answers += 1;
                self.finish(z);
            }
            Action::Follow(k) | Action::Explore(k) => {
                let frame = self.stack.last_mut().unwrap();
                let s = &frame.samples[k];
                let Term::NamedNode(node) = s.edge.end() else {
                    unreachable!()
                };
                let child = frame.child(k, node);
                let s = &mut frame.samples[k];
                if s.inspected.is_none() {
                    d.begin(z, child.clone())?
                }
                if matches!(action, Action::Explore(_)) {
                    self.peek = Some(k);
                    if deferred {
                        self.trace.planner_peeks += 1
                    } else {
                        self.trace.peeks += 1
                    }
                } else {
                    s.visited = true;
                    self.stack.push(Frame::new(child));
                    if deferred {
                        self.trace.planner_follows += 1
                    } else {
                        self.trace.follows += 1
                    }
                }
            }
        }
        Ok(true)
    }
}
