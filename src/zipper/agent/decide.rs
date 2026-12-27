//! A single decision point. No model output is used as a graph term or query.
use super::*;
use crate::zipper::decision::{Decision, DecisionModel, DecisionOptions, DecisionStats, Request};

pub(in crate::zipper) struct Guide<'a> {
    model: &'a dyn DecisionModel,
    options: DecisionOptions,
    stats: DecisionStats,
    // The next step checks a previous choice without repeating it after a pause.
    pending: Option<Vec<f64>>,
    complete: bool,
}
impl<'a> SemanticZipper<'a> {
    pub fn with_decisions(
        mut self,
        model: &'a dyn DecisionModel,
        options: DecisionOptions,
    ) -> Result<Self> {
        ensure!(
            !self.begun && (options.rank || options.navigate) && (2..=12).contains(&options.paths),
            "invalid decision configuration"
        );
        let explorer = self
            .agent
            .as_mut()
            .context("decisions require an autonomous cursor")?;
        ensure!(
            explorer.guide.is_none() && explorer.directions.is_none(),
            "decision provider already attached"
        );
        explorer.guide = Some(Guide {
            model,
            options,
            stats: DecisionStats::default(),
            pending: None,
            complete: false,
        });
        Ok(self)
    }
    pub fn decision_stats(&self) -> Option<&DecisionStats> {
        self.agent.as_ref()?.guide.as_ref().map(|g| &g.stats)
    }
}

impl Explorer<'_> {
    pub(super) fn due(&self, z: &SemanticZipper<'_>) -> bool {
        self.guide.as_ref().is_some_and(|g| {
            !g.complete
                && self.seeded
                && z.pending.is_none()
                // After a pause the caller can add roots or probes. Finish assessing
                // the original candidates before processing any new neighborhood.
                && (g.pending.is_some()
                    || self.stats.expanded >= g.options.after_expansions
                    || z.frontier.is_empty()
                    || z.cost.probes >= z.budget.max_probes)
        })
    }
    fn route(&self, z: &SemanticZipper<'_>, p: &Proposal) -> String {
        let mut path = z.labels.name(&p.path.root);
        for e in &p.path.trail {
            let predicate = &e.statement.predicate;
            let name = z.labels.name(predicate);
            let target = self
                .schema
                .endpoint(predicate, e.inverse)
                .map(|n| z.labels.name(n))
                .unwrap_or_else(|| match e.end() {
                    Term::Literal(v) => iri_words(&v.datatype().into_owned()),
                    _ => "entity".to_owned(),
                });
            let edge = if e.inverse {
                format!(" <-[{name}]- ")
            } else {
                format!(" -[{name}]-> ")
            };
            path.push_str(&edge);
            path.push_str(&target);
            if path.len() > 512 {
                break;
            }
        }
        path.chars().take(224).collect()
    }

    pub(super) fn decide(&mut self, z: &mut SemanticZipper<'_>, deadline: Instant) -> Result<()> {
        let config = self.guide.as_ref().unwrap().options;
        let get = |i: Option<usize>| match i {
            None => self.winner.as_ref().unwrap(),
            Some(i) => &self.queue[i],
        };
        let mut candidates = (0..self.queue.len()).map(Some).collect::<Vec<_>>();
        if self.winner.is_some() {
            candidates.push(None)
        }
        candidates.sort_by(|a, b| Self::priority(get(*a), get(*b)));
        let mut groups = Vec::<Vec<Option<usize>>>::new();
        let mut paths = Vec::new();
        // Several RDF properties can have identical human-readable labels.
        // Expose each description once, then share its bounded bonus.
        for i in candidates {
            let label = self.route(z, get(i));
            if let Some(j) = paths.iter().position(|s| s == &label) {
                groups[j].push(i);
            } else if paths.len() < config.paths {
                paths.push(label);
                groups.push(vec![i]);
            }
        }
        let g = self.guide.as_mut().unwrap();
        g.stats.paths = paths.len();
        if paths.len() < 2 || z.question.len() > 4096 {
            g.complete = true;
            return Ok(());
        }
        let request = Request {
            question: z.question.into(),
            paths,
            check: g.stats.preferred,
            context: None,
        };
        let start = Instant::now();
        ensure!(start < deadline, Stop::Time);
        g.stats.requests += 1;
        let response = g.model.decide(&request, deadline - start);
        let spent = start.elapsed().as_micros() as u64;
        g.stats.elapsed_us += spent;
        z.cost.model_us += spent;
        let response = response?;
        response.validate(&request)?;
        let (weights, factor) = match response {
            Decision::Choice {
                probabilities,
                abstain,
            } => {
                let best = (0..probabilities.len())
                    .max_by(|&i, &j| probabilities[i].total_cmp(&probabilities[j]))
                    .unwrap();
                let peak = probabilities[best];
                let next = probabilities
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &p)| (i != best).then_some(p))
                    .fold(abstain, f64::max);
                if peak <= next {
                    g.stats.abstained = true;
                    g.complete = true;
                    return Ok(());
                }
                g.stats.preferred = Some(best);
                let weights = probabilities
                    .into_iter()
                    .map(|p| (p - next).max(0.))
                    .collect();
                if config.assess {
                    g.pending = Some(weights);
                    return Ok(());
                }
                (weights, 1.)
            }
            Decision::Assessment { relevant, coverage } => {
                let weights = g.pending.take().context("missing prior decision")?;
                if relevant <= 0.5 || coverage <= 0.5 {
                    g.stats.abstained = true;
                    g.complete = true;
                    return Ok(());
                }
                (weights, relevant * coverage)
            }
        };
        g.complete = true;
        let mut moves = vec![0.0_f64; z.frontier.len()];
        for (group, weight) in groups.into_iter().zip(weights) {
            let shift = 0.30 * weight * factor;
            if shift <= 0. {
                continue;
            }
            for idx in group {
                let p = match idx {
                    Some(i) => &mut self.queue[i],
                    None => self.winner.as_mut().unwrap(),
                };
                if config.rank {
                    p.score += shift;
                    g.stats.shifts += 1;
                    if idx.is_none()
                        && let Some(answer) = &mut z.best
                    {
                        Arc::make_mut(answer).score = p.score;
                    }
                }
                if config.navigate {
                    for (m, delta) in z.frontier.iter().zip(moves.iter_mut()) {
                        if m.path.root != p.path.root {
                            continue;
                        }
                        let path = &p.path.trail;
                        let depth = m.path.trail.len();
                        if depth > path.len()
                            || !m.path.trail.iter().zip(path).all(|(a, b)| {
                                a.inverse == b.inverse
                                    && a.source == b.source
                                    && a.statement.predicate == b.statement.predicate
                            })
                        {
                            continue;
                        }
                        if let Some(edge) = path.get(depth)
                            && (m.key.source != edge.source
                                || m.key.inverse != edge.inverse
                                || m.key
                                    .predicate
                                    .as_ref()
                                    .is_some_and(|v| v != &edge.statement.predicate))
                        {
                            continue;
                        }
                        *delta = delta.max(shift);
                    }
                }
            }
        }
        for (m, shift) in z.frontier.iter_mut().zip(moves) {
            if shift > 0. {
                m.utility += shift;
                g.stats.moves += 1;
            }
        }
        if g.stats.moves > 0 {
            z.frontier.sort_by(|a, b| b.utility.total_cmp(&a.utility));
        }
        if g.stats.shifts > 0 {
            self.queue.sort_by(Self::priority);
            let best = self
                .queue
                .first()
                .is_some_and(|p| self.winner.as_ref().is_none_or(|w| p.score > w.score));
            let previous = if best {
                Some(&self.queue[0])
            } else {
                self.winner.as_ref()
            };
            let changed = previous.is_some_and(|p| self.route(z, p) != request.paths[0]);
            self.guide.as_mut().unwrap().stats.changed_leader = changed;
        }
        Ok(())
    }
}
