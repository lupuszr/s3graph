//! A closed decision per observed triple. A candidate label is never used to
//! reconstruct the RDF term or to address storage.
use super::*;
use crate::zipper::decision::{FactModel, FactRequest, Observation, ToolView};
use oxrdf::Literal;

/// A single source always refers to the snapshot already held by this zipper.
pub enum FactScope {
    /// The next ranked focus, before any query planning.
    Focus,
    Node {
        source: usize,
        node: NamedNode,
    },
    Predicate {
        source: usize,
        node: NamedNode,
        predicate: NamedNode,
        inverse: bool,
    },
    /// Restrict to the winning one-hop direction of an existing search.
    /// Returns None for joins, ASK or an absent winner.
    Winner,
    /// Identical one-hop scope, including recent exploration and schema in each vote.
    ContextualWinner,
}

#[derive(Clone, Copy, Debug)]
pub struct FactOptions {
    /// Optional cap on the whole selection. Defaults to the cursor budgets only.
    pub limit: usize,
    /// Model calls contain 1–16 votes each. Larger scopes take multiple calls.
    pub batch: usize,
    pub threshold: f64,
}
impl Default for FactOptions {
    fn default() -> Self {
        Self {
            limit: usize::MAX,
            batch: 16,
            threshold: 0.5,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct FactVote {
    pub edge: Edge,
    /// Position in the policy-ordered directed predicate inventory.
    pub direction: usize,
    pub probability: f64,
    pub accepted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FactOperation {
    Select,
    Ask,
    Count,
}

#[derive(Debug, Serialize)]
pub struct FactSelection {
    pub focus: String,
    pub directions: usize,
    pub exhausted: usize,
    pub calls: usize,
    pub stop: Stop,
    pub votes: Vec<FactVote>,
    pub operation: FactOperation,
    #[serde(skip)]
    pub cost: Cost,
}
impl FactSelection {
    pub fn complete(&self) -> bool {
        self.stop == Stop::Drained && self.exhausted == self.directions
    }
    /// Multiple accepted predicates can point at the same item. Preserve RDF
    /// identity and first occurrence, including datatype, language and node kind.
    pub fn distinct(&self) -> Vec<&Term> {
        self.items(None)
    }

    fn items(&self, direction: Option<usize>) -> Vec<&Term> {
        let mut seen = HashSet::new();
        self.votes
            .iter()
            .filter(|v| v.accepted && direction.is_none_or(|d| d == v.direction))
            .map(|v| v.edge.end())
            .filter(|t| seen.insert(*t))
            .collect()
    }

    /// COUNT needs a complete scope. A missing witness does not establish a
    /// negative ASK under open-world semantics. SELECT can expose partial rows.
    pub fn values(&self) -> Vec<Term> {
        self.aggregate(self.distinct(), self.complete())
    }

    /// Control for mixing unrelated predicates. Take the direction of the
    /// highest accepted vote (first on ties) and all accepted items from it.
    /// Its count is scoped to that direction and needs its final page.
    pub fn strongest_direction(&self) -> Option<usize> {
        self.votes
            .iter()
            .rev()
            .filter(|v| v.accepted)
            .max_by(|a, b| a.probability.total_cmp(&b.probability))
            .map(|v| v.direction)
    }

    pub fn strongest_values(&self) -> Vec<Term> {
        let Some(d) = self.strongest_direction() else {
            return vec![];
        };
        self.aggregate(self.items(Some(d)), d < self.exhausted)
    }

    fn aggregate(&self, values: Vec<&Term>, complete: bool) -> Vec<Term> {
        match self.operation {
            FactOperation::Count if complete => {
                vec![Term::Literal(Literal::from(values.len() as i64))]
            }
            FactOperation::Ask if !values.is_empty() => vec![Term::Literal(Literal::from(true))],
            FactOperation::Select => values.into_iter().cloned().collect(),
            _ => vec![],
        }
    }
}

impl SemanticZipper<'_> {
    /// Inspect one focus without generating SPARQL. Local sources use RDF index
    /// pages. A remote Source may use its existing pinned transport. The returned
    /// votes are caller-owned. Probes, time and I/O accumulate on this cursor.
    pub fn select_facts(
        &mut self,
        scope: FactScope,
        model: &dyn FactModel,
        options: FactOptions,
        time: Duration,
    ) -> Result<Option<FactSelection>> {
        ensure!(
            options.limit > 0
                && (1..=16).contains(&options.batch)
                && (0.0..=1.0).contains(&options.threshold),
            "invalid fact budget or threshold"
        );
        let agent = self
            .agent
            .as_ref()
            .context("fact selection requires an autonomous zipper")?;
        let schema = agent.schema;
        let mut form = self.lang.form;
        let contextual = matches!(scope, FactScope::ContextualWinner);
        let (source, node, only) = match scope {
            FactScope::Focus => {
                let Some(i) = self.next() else {
                    return Ok(None);
                };
                let k = &self.frontier[i].key;
                (k.source, k.focus.clone(), None)
            }
            FactScope::Node { source, node } => (source, node, None),
            FactScope::Predicate {
                source,
                node,
                predicate,
                inverse,
            } => (source, node, Some((predicate, inverse))),
            FactScope::Winner | FactScope::ContextualWinner => {
                let Some(w) = agent.winner.as_ref() else {
                    return Ok(None);
                };
                if w.split
                    || w.path.trail.len() != 1
                    || self.lang.form == Form::Ask
                    || self.best.as_ref().and_then(|a| a.sparql.as_ref()) != Some(&w.query)
                {
                    return Ok(None);
                }
                let e = &w.path.trail[0];
                form = result_form(form, e.end());
                (
                    w.source,
                    w.path.root.clone(),
                    Some((e.statement.predicate.clone(), e.inverse)),
                )
            }
        };
        ensure!(source < self.sources.len(), "unknown fact source");
        let start = Instant::now();
        let deadline = start.checked_add(time).context("invalid time budget")?;
        let mut context = if contextual {
            let winner = agent.winner.as_ref().unwrap();
            let edge = &winner.path.trail[0];
            let history = self
                .exploration_trace()
                .context("contextual winner requires exploration")?;
            Some(Observation {
                phase: None,
                focus: self.labels.name(&node),
                route: Vec::new(),
                recent: explore::recent(&history.events),
                inspected: vec![],
                branch_evidence: None,
                turns_left: 0,
                probes_left: 0,
                tools: Some(ToolView {
                    schema: vec![explore::relation_schema(self, schema, edge)],
                    evidence: vec![
                        "Verified one-hop candidate. Check each endpoint against the question."
                            .into(),
                    ],
                }),
            })
        } else {
            None
        };
        let mut out = FactSelection {
            focus: node.as_str().to_owned(),
            directions: 0,
            exhausted: 0,
            calls: 0,
            stop: Stop::Drained,
            votes: vec![],
            operation: match form {
                Form::Count => FactOperation::Count,
                Form::Select => FactOperation::Select,
                Form::Ask => FactOperation::Ask,
            },
            cost: self.cost,
        };
        let retained = self.cost.retained;
        let mut scored = 0;
        let result = (|| -> Result<()> {
            let mut predicates = Vec::new();
            let single = only.is_some();
            if let Some((p, inverse)) = only {
                predicates.push((0., p, inverse));
            } else {
                for inverse in [false, true] {
                    ensure!(Instant::now() < deadline, Stop::Time);
                    Directions::probe(self)?;
                    for p in self.sources[source].predicates(
                        &node,
                        inverse,
                        deadline,
                        &self.budget,
                        &mut self.cost,
                    )? {
                        Directions::reserve(
                            self,
                            std::mem::size_of::<(f64, NamedNode, bool)>() + p.as_str().len(),
                        )?;
                        let m = Move {
                            key: Key {
                                source,
                                focus: node.clone(),
                                predicate: Some(p.clone()),
                                inverse,
                            },
                            path: Path {
                                root: node.clone(),
                                trail: vec![],
                                weight: 1.,
                            },
                            utility: 0.,
                        };
                        predicates.push((Directions::priority(self, schema, &m), p, inverse));
                    }
                }
                predicates.sort_by(|a, b| b.0.total_cmp(&a.0));
            }
            out.directions = predicates.len();
            for (_, predicate, inverse) in predicates {
                let key = Key {
                    source,
                    focus: node.clone(),
                    predicate: Some(predicate),
                    inverse,
                };
                let mut offset = 0;
                loop {
                    if out.votes.len() == options.limit
                        || self.cost.probes >= self.budget.max_probes
                    {
                        self.judge(
                            &mut out,
                            &mut scored,
                            &node,
                            model,
                            (options.threshold, &mut context),
                            deadline,
                        )?;
                        out.stop = if out.votes.len() == options.limit {
                            Stop::Paused
                        } else {
                            Stop::Probes
                        };
                        return Ok(());
                    }
                    ensure!(Instant::now() < deadline, Stop::Time);
                    Directions::probe(self)?;
                    self.cost.predicate_probes += 1;
                    let mut limits = self.budget;
                    limits.fanout = limits.fanout.min(options.limit - out.votes.len());
                    let mut page = self.sources[source].edges(
                        &key,
                        Some(offset),
                        deadline,
                        &limits,
                        &mut self.cost,
                    )?;
                    let more = page.len() > limits.fanout;
                    if more {
                        page.pop();
                    }
                    offset += page.len();
                    for edge in page {
                        // A self-loop belongs to both inventories, but is one fact.
                        if !single && inverse && edge.statement.subject == edge.statement.object {
                            continue;
                        }
                        Directions::reserve(
                            self,
                            edge.bytes() + std::mem::size_of::<FactVote>()
                                - std::mem::size_of::<Edge>(),
                        )?;
                        out.votes.push(FactVote {
                            direction: out.exhausted,
                            edge,
                            probability: 0.,
                            accepted: false,
                        });
                        if out.votes.len() - scored == options.batch {
                            self.judge(
                                &mut out,
                                &mut scored,
                                &node,
                                model,
                                (options.threshold, &mut context),
                                deadline,
                            )?;
                        }
                    }
                    if !more {
                        out.exhausted += 1;
                        break;
                    }
                }
            }
            self.judge(
                &mut out,
                &mut scored,
                &node,
                model,
                (options.threshold, &mut context),
                deadline,
            )
        })();
        self.cost.retained = retained;
        self.cost.elapsed_us += start.elapsed().as_micros() as u64;
        out.cost = self.cost;
        if let Err(e) = result {
            if let Some(stop) = e.downcast_ref::<Stop>() {
                out.stop = *stop
            } else if e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|err| err.is_timeout())
            {
                out.stop = Stop::Time
            } else {
                return Err(e);
            }
            // Never publish pending votes as model rejections.
            out.votes.truncate(scored);
            // A stopped scan may have unscored rows in a formerly exhausted direction.
            out.exhausted = 0;
        }
        Ok(Some(out))
    }
    fn judge(
        &mut self,
        out: &mut FactSelection,
        scored: &mut usize,
        node: &NamedNode,
        model: &dyn FactModel,
        settings: (f64, &mut Option<Observation>),
        deadline: Instant,
    ) -> Result<()> {
        let (threshold, context) = settings;
        let pending = &mut out.votes[*scored..];
        if pending.is_empty() {
            return Ok(());
        }
        if let Some(c) = context.as_mut() {
            c.probes_left = self.budget.max_probes.saturating_sub(self.cost.probes);
        }
        let facts = pending
            .iter()
            .map(|v| self.fact_text(node, &v.edge))
            .collect();
        let q = FactRequest {
            question: self.question.into(),
            focus: self.labels.name(node),
            facts,
            context: context.clone(),
        };
        let start = Instant::now();
        ensure!(start < deadline, Stop::Time);
        out.calls += 1;
        let scores = model.score(&q, deadline - start);
        self.cost.model_us += start.elapsed().as_micros() as u64;
        let scores = scores?;
        q.validate(&scores)?;
        ensure!(Instant::now() < deadline, Stop::Time);
        for (v, s) in pending.iter_mut().zip(scores) {
            v.probability = s;
            v.accepted = s > threshold;
        }
        if let Some(c) = context.as_mut() {
            c.recent.push(format!(
                "Reviewed {} facts, accepted {}",
                pending.len(),
                pending.iter().filter(|v| v.accepted).count()
            ));
            c.recent = explore::recent(&c.recent);
        }
        *scored = out.votes.len();
        Ok(())
    }
    pub(super) fn fact_text(&self, node: &NamedNode, e: &Edge) -> String {
        let end = match e.end() {
            Term::NamedNode(n) => self.labels.name(n),
            Term::Literal(l) => l.to_string().chars().take(160).collect(),
            Term::BlankNode(_) => "blank node".into(),
        };
        let relation = self.labels.name(&e.statement.predicate);
        let focus = self.labels.name(node);
        if e.inverse {
            format!("{end} — {relation} → {focus}")
        } else {
            format!("{focus} — {relation} → {end}")
        }
    }
}
