//! Choose actual operations at cursor boundaries. Pending inventory and
//! verification work always finish before another choice.
use super::*;
use crate::policy::steering::attention::{Role, Scene, Token};
use crate::policy::steering::neural::{Memory, Observation, Vector};
use crate::policy::steering::{Action, Driver, OptionValue, Trace};

pub(super) struct Steering<'a> {
    driver: &'a dyn Driver,
    trace: Trace,
    stopped: bool,
    history: Vec<Token>,
}
impl<'a> SemanticZipper<'a> {
    /// Attach a learned or scripted driver to a fresh predicate walk.
    pub fn with_steering(mut self, driver: &'a dyn Driver) -> Result<Self> {
        let d = self
            .agent
            .as_mut()
            .and_then(|a| a.directions.as_mut())
            .context("enable predicate traversal")?;
        ensure!(
            !self.begun && !d.pages_only && d.steering.is_none() && self.learned.is_some(),
            "expected a fresh predicate walk with a question policy"
        );
        ensure!(
            driver.compatible(self.learned.as_ref().unwrap().question),
            "incompatible movement encoder"
        );
        d.steering = Some(Box::new(Steering {
            driver,
            trace: Trace::default(),
            stopped: false,
            history: Vec::new(),
        }));
        Ok(self)
    }
    pub fn steering_trace(&self) -> Option<&Trace> {
        Some(
            &self
                .agent
                .as_ref()?
                .directions
                .as_ref()?
                .steering
                .as_deref()?
                .trace,
        )
    }
}

struct Target<'a> {
    path: &'a Path,
    predicate: Option<&'a NamedNode>,
    inverse: bool,
    priority: f64,
    continuation: bool,
}
impl<'a> Target<'a> {
    fn proposal(p: &'a Proposal) -> Self {
        let last = p.path.trail.last().unwrap();
        Self {
            path: &p.path,
            predicate: Some(&last.statement.predicate),
            inverse: last.inverse,
            priority: p.score,
            continuation: false,
        }
    }
    fn movement(m: &'a Move, continuation: bool) -> Self {
        let e = m.path.trail.last();
        Self {
            path: &m.path,
            predicate: m
                .key
                .predicate
                .as_ref()
                .or_else(|| e.map(|e| &e.statement.predicate)),
            inverse: if m.key.predicate.is_some() {
                m.key.inverse
            } else {
                e.is_some_and(|e| e.inverse)
            },
            priority: m.utility,
            continuation,
        }
    }
}

impl Explorer<'_> {
    fn options(
        &self,
        z: &SemanticZipper<'_>,
        d: &Directions<'_>,
        context: Option<(Memory<'_>, &mut Vec<Vector>)>,
        attention: Option<(Memory<'_>, &mut Vec<Token>)>,
    ) -> Vec<(usize, OptionValue)> {
        let question = z.learned.as_ref().unwrap().question;
        let mut context = context;
        let mut attention = attention;
        let best = z.best.as_deref();
        let winner = self.winner.as_ref();
        let mut out = Vec::with_capacity(10);
        let base = winner.map(Target::proposal);
        let mut offer = |index: usize, action: Action, target: &Target<'_>| {
            let sim = |t: &Target<'_>| {
                t.predicate
                    .and_then(|p| question.centered_predicate(p))
                    .map(f64::from)
                    .unwrap_or(0.)
            };
            let score = base.as_ref().map_or(0., |t| t.priority);
            let similarity = base.as_ref().map_or(0., sim);
            let count = best.map_or(0, |a| a.values.len());
            let path = target.path;
            let last = self.last_path.as_ref();
            let probed = z.cost.probes as f64 / z.budget.max_probes.max(1) as f64;
            let current = sim(target);
            let moves = OptionValue {
                action,
                features: [
                    1.,
                    probed,
                    (self.stats.expanded as f64 / 8.).min(1.),
                    (self.stats.verified as f64 / 4.).min(1.),
                    f64::from(winner.is_some()),
                    score.clamp(-3., 3.),
                    similarity,
                    (count as f64).ln_1p() / 6.,
                    f64::from(count == 1),
                    target.priority.clamp(-3., 3.),
                    (target.priority - score).clamp(-3., 3.),
                    current,
                    current - similarity,
                    f64::from(target.inverse),
                    f64::from(target.continuation),
                    (path.trail.len() as f64 / 3.).min(1.),
                    f64::from(last.is_some_and(|l| l.root == path.root)),
                    f64::from(last.is_some_and(|l| l.trail.len() > path.trail.len())),
                    f64::from(base.as_ref().is_some_and(|b| b.path.root == path.root)),
                    f64::from(
                        base.as_ref()
                            .is_some_and(|b| b.predicate == target.predicate),
                    ),
                    f64::from(
                        path.trail
                            .last()
                            .is_some_and(|e| matches!(e.end(), Term::Literal(_))),
                    ),
                    question.adjustment(&path.steps(), true).clamp(-3., 3.),
                    self.queue
                        .first()
                        .map_or(0., |p| (p.score - score).clamp(-3., 3.)),
                    f64::from(d.pilot.as_ref().is_some_and(|p| p.waiting())),
                ],
            };
            if action == Action::Follow
                && let [edge] = path.trail.as_slice()
                && let Term::NamedNode(node) = edge.end()
                && let Some(driver) = &d.steering
            {
                driver.driver.observe_first_hop(
                    out.len(),
                    &edge.statement.predicate,
                    edge.inverse,
                    node,
                );
            }
            if context.is_some() || attention.is_some() {
                let name = match path.trail.last().map(|e| e.end()) {
                    Some(Term::NamedNode(n)) => z.labels.name(n),
                    Some(_) => String::new(),
                    None => z.labels.name(&path.root),
                };
                if let Some((memory, vectors)) = &mut context {
                    vectors.push(memory.edge(question, target.predicate, target.inverse, &name));
                }
                if let Some((memory, tokens)) = &mut attention {
                    tokens.push(
                        Token::edge(
                            question,
                            *memory,
                            Role::Candidate,
                            target.predicate,
                            target.inverse,
                            &name,
                        )
                        .candidate(&moves),
                    );
                }
            }
            out.push((index, moves));
        };
        if let Some(t) = &base
            && best.is_some()
        {
            offer(0, Action::Stop, t);
        }
        if self.tried.len() < z.budget.beam {
            for (i, p) in self
                .queue
                .iter()
                .enumerate()
                .filter(|(_, p)| !p.split)
                .take(3)
            {
                offer(i, Action::Verify, &Target::proposal(p));
            }
        }
        if let Some(origin) = d.pilot.as_ref().and_then(|p| p.return_from()) {
            offer(0, Action::Back, &Target::movement(origin, false));
        }
        if z.cost.probes < z.budget.max_probes && d.remaining().is_ok() {
            if let Some(pilot) = &d.pilot {
                for (i, child) in pilot.children(d, z) {
                    offer(i, Action::Follow, &Target::movement(&child, false));
                }
            }
            // Keep the three highest utility pages in bounded scratch space.
            let mut top: Vec<usize> = Vec::with_capacity(4);
            for (i, b) in d.ready.iter().enumerate() {
                let at = top.partition_point(|&j| d.ready[j].action.utility >= b.action.utility);
                if at < 3 {
                    top.insert(at, i);
                    top.truncate(3);
                }
            }
            for i in top {
                let b = &d.ready[i];
                offer(i, Action::Page, &Target::movement(&b.action, b.offset > 0));
            }
            if !d.pilot.as_ref().is_some_and(|p| p.waiting()) {
                let mut seen = Vec::new();
                for (i, m) in z.frontier.iter().enumerate() {
                    let key = (m.key.source, m.key.focus.clone());
                    if d.seen.contains(&key) || seen.contains(&key) {
                        continue;
                    }
                    offer(i, Action::Focus, &Target::movement(m, false));
                    seen.push(key);
                    if seen.len() == 2 {
                        break;
                    }
                }
            }
        }
        out
    }
    pub(in crate::zipper::agent) fn steer(
        &mut self,
        z: &mut SemanticZipper<'_>,
        deadline: Instant,
    ) -> Result<bool> {
        let Some(d) = self.directions.as_ref() else {
            return Ok(false);
        };
        let Some(driver) = d.steering.as_deref() else {
            return Ok(false);
        };
        ensure!(!driver.stopped, Stop::Verified);
        if d.pending.is_some()
            || driver.trace.steps.len() >= 12
            || self.stats.verified + d.stats.foci == 0
        {
            return Ok(false);
        }
        let start = Instant::now();
        let wide = driver.driver.uses_attention();
        let memory = if driver.driver.uses_context() || wide {
            Some(
                d.pilot
                    .as_ref()
                    .map(|p| p.model.cursor_memory())
                    .transpose()?
                    .unwrap_or_default(),
            )
        } else {
            None
        };
        let mut vectors = Vec::new();
        let mut candidates = Vec::new();
        let actions = self.options(
            z,
            d,
            memory.filter(|_| !wide).map(|m| (m, &mut vectors)),
            memory.filter(|_| wide).map(|m| (m, &mut candidates)),
        );
        if actions.is_empty() {
            return Ok(false);
        }
        let moves: Vec<_> = actions.iter().map(|(_, m)| *m).collect();
        let mut event = None;
        let chosen = if wide {
            let q = z.learned.as_ref().unwrap().question;
            let m = memory.unwrap();
            let label = |t: &Term| match t {
                Term::NamedNode(n) => z.labels.name(n),
                _ => String::new(),
            };
            let edge = |e: &Edge, role| {
                Token::edge(
                    q,
                    m,
                    role,
                    Some(&e.statement.predicate),
                    e.inverse,
                    &label(e.end()),
                )
            };
            let mut context = Vec::new();
            let current = d
                .pilot
                .as_ref()
                .and_then(|p| p.observed_focus())
                .map(|n| z.labels.name(n))
                .or_else(|| {
                    self.last_path.as_ref().map(|p| {
                        p.trail
                            .last()
                            .map_or_else(|| z.labels.name(&p.root), |e| label(e.end()))
                    })
                })
                .unwrap_or_default();
            let focus = Token::edge(q, m, Role::Focus, None, false, &current);
            if let Some(pilot) = &d.pilot {
                context.extend(
                    pilot
                        .observed_edges()
                        .take(8)
                        .map(|e| edge(e, Role::Neighbor)),
                );
            }
            if let Some(w) = &self.winner {
                context.extend(w.path.trail.iter().take(4).map(|e| edge(e, Role::Path)));
            }
            if let Some(best) = z.best.as_deref() {
                context.extend(
                    best.values
                        .iter()
                        .take(4)
                        .map(|t| Token::edge(q, m, Role::Answer, None, false, &label(t))),
                );
            }
            let usage = [
                z.cost.probes as f32 / z.budget.max_probes.max(1) as f32,
                z.cost.requests() as f32 / z.budget.max_gets.max(1) as f32,
                z.cost.bytes as f32 / z.budget.max_bytes.max(1) as f32,
                driver.trace.steps.len() as f32 / 12.,
            ];
            let scene = Scene::build(q, &driver.history, focus, context, candidates, usage)?;
            let choice = driver.driver.choose_scene(&moves, &scene)?;
            ensure!(
                choice.is_none_or(|i| i < moves.len()),
                "invalid attention action"
            );
            event = Some(scene.event(choice));
            choice
        } else if let Some(m) = memory {
            let q = z.learned.as_ref().unwrap().question;
            let mut neighborhood = Vector::default();
            if let Some(pilot) = &d.pilot {
                for e in pilot.observed_edges() {
                    let name = match e.end() {
                        Term::NamedNode(n) => z.labels.name(n),
                        _ => String::new(),
                    };
                    neighborhood.add(m.edge(q, Some(&e.statement.predicate), e.inverse, &name));
                }
            }
            let ctx = Observation::new(q, m, neighborhood, vectors);
            driver.driver.choose_in(&moves, &ctx)
        } else {
            driver.driver.choose(&moves)
        };
        z.cost.model_us += start.elapsed().as_micros() as u64;
        ensure!(
            chosen.is_none_or(|i| i < moves.len()),
            "invalid cursor action"
        );
        ensure!(Instant::now() < deadline, Stop::Time);
        let d = self.directions.as_mut().unwrap();
        let driver = d.steering.as_mut().unwrap();
        if let Some(t) = event {
            driver.history.push(t);
        }
        for m in &moves {
            driver.trace.offered[m.action as usize] += 1;
        }
        driver.trace.steps.push(chosen.map(|i| moves[i].action));
        let Some(i) = chosen else { return Ok(false) };
        let (slot, m) = actions[i];
        match m.action {
            Action::Stop => {
                driver.stopped = true;
                return Err(Stop::Verified.into());
            }
            Action::Verify => self.verify_at(z, deadline, slot, true)?,
            Action::Page => d.read_page(z, slot, deadline)?,
            Action::Focus => d.begin(z, z.frontier[slot].clone())?,
            Action::Follow => {
                let mut pilot = d.pilot.take().unwrap();
                let result = pilot.follow_sample(z, d, slot);
                d.pilot = Some(pilot);
                result?;
            }
            Action::Back => d.pilot.as_mut().unwrap().return_to_parent(z),
        }
        Ok(true)
    }
}
