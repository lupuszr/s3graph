//! Optional, independent policies for a predicate walk. Navigation is
//! speculative. Its read allowance never applies to answer verification.
use super::*;
use crate::zipper::decision::Observation;

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Routing {
    /// Verify a grounded one-edge proposal before exploring competing paths.
    pub direct_first: bool,
    /// Merge outgoing and incoming predicate probes by section on local readers.
    pub batch_expansion: bool,
    /// Stop on an unambiguous one-edge answer after normal verification.
    pub verified_exit: bool,
    /// Ask the exploration provider to narrow a focus before reading its edges.
    pub choose_first: bool,
    /// Total local ranges / S3 GETs / HTTP requests spent on exploration.
    pub exploration_reads: Option<u64>,
}

impl SemanticZipper<'_> {
    /// Configure after attaching the predicate walker and any exploration model.
    /// Exact entity routing is installed separately on each snapshot's reader.
    pub fn with_routing(mut self, options: Routing) -> Result<Self> {
        let d = self
            .agent
            .as_mut()
            .and_then(|a| a.directions.as_mut())
            .context("routing requires predicate traversal")?;
        ensure!(
            !self.begun && !d.pages_only,
            "expected a fresh predicate walker"
        );
        ensure!(
            !options.choose_first || d.pilot.is_some(),
            "choose-first needs an exploration model"
        );
        d.routing = options;
        Ok(self)
    }
}

fn grounded(z: &SemanticZipper<'_>, p: &Proposal) -> bool {
    let [e] = p.path.trail.as_slice() else {
        return false;
    };
    let root = Term::NamedNode(p.path.root.clone());
    let predicate = &e.statement.predicate;
    z.lang.enabled
        && !p.split
        && z.lang.form == Form::Select
        && !z.lang.same
        && !matches!(predicate.as_ref(), rdf::TYPE | rdfs::LABEL | rdfs::COMMENT)
        && z.lang.mention(&root) == 1.
        && z.lang.mention(e.end()) == 0.
        && z.lang.compatible_answer(e.end())
        && z.lang.covers(&root, predicate)
}

impl Explorer<'_> {
    // Only reorder the initial proposals. No answer is accepted from a seed.
    pub(in crate::zipper::agent) fn direct_candidate(
        &self,
        z: &SemanticZipper<'_>,
    ) -> Option<usize> {
        if !self.tried.is_empty() || !self.directions.as_ref()?.routing.direct_first {
            return None;
        }
        let mut options = self
            .queue
            .iter()
            .enumerate()
            .filter(|(_, p)| grounded(z, p));
        let (i, first) = options.next()?;
        let edge = &first.path.trail[0];
        options
            .all(|(_, other)| {
                let rival = &other.path.trail[0];
                other.source == first.source
                    && other.path.root == first.path.root
                    && rival.inverse == edge.inverse
                    && rival.end() == edge.end()
            })
            .then_some(i)
    }

    pub(in crate::zipper::agent) fn verified_exit(&mut self, z: &SemanticZipper<'_>) -> bool {
        let (Some(d), Some(w), Some(best)) = (&self.directions, &self.winner, &z.best) else {
            return false;
        };
        if self.stats.direct_exits + self.stats.lazy_exits > 0 {
            return true;
        }
        if !(d.routing.verified_exit || d.routing.direct_first)
            || !grounded(z, w)
            || best.values.is_empty()
            || !best
                .values
                .iter()
                .all(|v| z.lang.mention(v) == 0. && z.lang.compatible_answer(v))
        {
            return false;
        }
        if d.routing.verified_exit
            && !z.lang.plural
            && best.values.len() == 1
            && self
                .queue
                .iter()
                .all(|q| w.score - q.score - self.shape_margin(q) >= 0.025)
        {
            self.stats.lazy_exits += 1;
            if let Some(rd) = z.sources[w.source].reader() {
                rd.record(|m| m.lazy_exits += 1);
            }
            return true;
        }
        if self.stats.direct_attempts == 1
            && self.stats.verified == 1
            && best.values.contains(w.path.trail[0].end())
        {
            self.stats.direct_exits += 1;
            return true;
        }
        false
    }
}

impl Directions<'_> {
    pub(super) fn remaining(&self) -> Result<Option<u64>> {
        let n = self
            .routing
            .exploration_reads
            .map(|cap| cap.saturating_sub(self.stats.inventory_reads + self.stats.page_reads));
        ensure!(n != Some(0), Stop::Exploration);
        Ok(n)
    }
}

fn sides(z: &SemanticZipper<'_>, origin: &Move) -> [usize; 2] {
    let key = &origin.key;
    let Some(rd) = z.sources[key.source].reader() else {
        return [1, 1];
    };
    let node = Term::NamedNode(key.focus.clone());
    [false, true].map(|inverse| probes::fanout(rd, &node, inverse))
}

impl Survey {
    // A choice names either an already observed directed predicate or one
    // side of the node. A tie or abstention leaves both sides available.
    pub(super) fn plan(
        &mut self,
        z: &mut SemanticZipper<'_>,
        schema: &Ontology<'_>,
        pilot: Option<&explore::Pilot<'_>>,
        stats: &mut DirectionStats,
        routing: Routing,
        deadline: Instant,
    ) -> Result<()> {
        let counts = sides(z, &self.origin);
        if routing.exploration_reads.is_some() && counts[1] < counts[0] {
            self.order = [true, false];
        }
        let Some(pilot) = pilot.filter(|p| {
            routing.choose_first && stats.route_calls < p.options.turns && z.question.len() <= 4096
        }) else {
            return Ok(());
        };
        let origin = &self.origin;
        let key = &origin.key;
        let mut actions: Vec<Move> = Vec::new();
        if key.source == 0 {
            for h in z.hits {
                let t = &h.context.statement;
                for (inverse, term) in [(false, &t.subject), (true, &t.object)] {
                    if !matches!(term, Term::NamedNode(n) if n == &key.focus)
                        || actions.iter().any(|a| {
                            a.key.inverse == inverse
                                && a.key.predicate.as_ref() == Some(&t.predicate)
                        })
                    {
                        continue;
                    }
                    let mut a = origin.clone();
                    a.key.predicate = Some(t.predicate.clone());
                    a.key.inverse = inverse;
                    a.utility += Directions::priority(z, schema, &a);
                    if self.semantic
                        && let Some(cos) = z
                            .learned
                            .as_ref()
                            .and_then(|p| p.question.centered_predicate(&t.predicate))
                    {
                        a.utility += f64::from(cos);
                        stats.anchor_scores += 1;
                    }
                    actions.push(a);
                    actions.sort_by(|a, b| b.utility.total_cmp(&a.utility));
                    actions.truncate(8);
                }
            }
        }
        let mut paths = actions
            .iter()
            .map(|a| Directions::describe(z, schema, a))
            .collect::<Vec<_>>();
        paths.push("Inspect outgoing relations of the focus".into());
        paths.push("Inspect incoming relations of the focus".into());
        let input = Request {
            question: z.question.into(),
            paths,
            check: None,
            context: Some(Observation {
                phase: None,
                tools: None,
                branch_evidence: None,
                focus: z.labels.name(&key.focus).chars().take(128).collect(),
                route: origin
                    .path
                    .trail
                    .iter()
                    .rev()
                    .take(4)
                    .map(|e| explore::step_label(z, e))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect(),
                recent: explore::recent(&pilot.trace.events),
                inspected: vec![],
                probes_left: z.budget.max_probes.saturating_sub(z.cost.probes),
                turns_left: pilot.options.turns.saturating_sub(stats.route_calls),
            }),
        };
        let start = Instant::now();
        ensure!(start < deadline, Stop::Time);
        stats.route_calls += 1;
        let answer = pilot.model.decide(&input, deadline - start);
        z.cost.model_us += start.elapsed().as_micros() as u64;
        let answer = answer?;
        answer.validate(&input)?;
        let Decision::Choice {
            probabilities,
            abstain,
        } = answer
        else {
            unreachable!()
        };
        let Some(i) = probabilities.iter().enumerate().position(|(i, v)| {
            *v > abstain
                && probabilities
                    .iter()
                    .enumerate()
                    .all(|(j, other)| i == j || *v > *other)
        }) else {
            return Ok(());
        };
        if i < actions.len() {
            let b = Branch {
                action: actions.swap_remove(i),
                offset: 0,
                bonus: 0.,
            };
            Directions::reserve(z, b.size())?;
            self.first = Some(b);
            stats.direct_routes += 1;
        } else {
            self.order[0] = i > actions.len();
            self.order[1] = !self.order[0];
            self.chosen_side = true;
            stats.side_routes += 1;
        }
        Ok(())
    }
}
