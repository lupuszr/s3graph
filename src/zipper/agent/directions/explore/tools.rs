//! Review real page entries in place. Only "Finish" makes a review eligible
//! for the verified answer. Navigation can abandon the review at any point.
use super::*;
use crate::zipper::decision::{FactModel, FactRequest, ToolView};
use oxrdf::Literal;

const BATCH: usize = 16;

pub(super) struct Tools<'a> {
    pub model: &'a dyn FactModel,
    pub context: bool,
    pub hints: Option<&'a Shapes>,
    pub pending: Option<(usize, Observation)>,
    pub selected: Option<Selection>,
}
pub(super) struct Selection {
    source: usize,
    query: String,
    edges: Vec<Arc<Edge>>,
    scores: Vec<f64>,
}
impl<'a> SemanticZipper<'a> {
    /// Add actions to an existing exploration. The same provider can implement
    /// both interfaces. Shapes are advisory metadata and do not grant access.
    pub fn with_fact_tools(
        mut self,
        model: &'a dyn FactModel,
        hints: Option<&'a Shapes>,
        context: bool,
    ) -> Result<Self> {
        let pilot = self
            .agent
            .as_mut()
            .and_then(|a| a.directions.as_mut())
            .and_then(|d| d.pilot.as_mut())
            .context("enable exploration before fact tools")?;
        ensure!(
            !self.begun
                && pilot.tools.is_none()
                && pilot.options.turns >= 2
                && pilot.options.show_samples,
            "fact tools require fresh exploration with samples and at least two turns"
        );
        pilot.tools = Some(Tools {
            model,
            context,
            hints,
            pending: None,
            selected: None,
        });
        Ok(self)
    }

    /// A separate projection, leaving the verified answer and query intact.
    /// Never narrow all bindings of a join using one sampled branch.
    pub fn reviewed_values(&self) -> Option<Vec<Term>> {
        let agent = self.agent.as_ref()?;
        let selected = agent
            .directions
            .as_ref()?
            .pilot
            .as_ref()?
            .tools
            .as_ref()?
            .selected
            .as_ref()?;
        let winner = agent.winner.as_ref()?;
        let best = self.best.as_ref()?;
        if selected.source != winner.source
            || selected.query != winner.query
            || best.sparql.as_ref() != Some(&selected.query)
            || winner.split
            || winner.path.trail.len() != 1
        {
            return None;
        }
        let mut kept = HashSet::new();
        for (e, &score) in selected.edges.iter().zip(&selected.scores) {
            if score > 0.5 {
                kept.insert(e.end());
            }
        }
        if kept.is_empty() {
            return None;
        }
        match result_form(self.lang.form, winner.path.trail[0].end()) {
            Form::Ask => None,
            Form::Count => Some(vec![Term::Literal(Literal::from(kept.len() as i64))]),
            Form::Select => {
                let values: Vec<_> = best
                    .values
                    .iter()
                    .filter(|t| kept.contains(t))
                    .cloned()
                    .collect();
                (!values.is_empty()).then_some(values)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Review {
    edges: Vec<Arc<Edge>>,
    scores: Vec<f64>,
    discarded: bool,
}
impl Review {
    pub(super) fn capture(rows: &[Arc<Edge>], enabled: bool) -> Self {
        if !enabled {
            return Self::default();
        }
        Self {
            edges: rows.iter().take(BATCH).cloned().collect(),
            ..Self::default()
        }
    }
    pub(super) fn bytes(&self) -> usize {
        self.edges
            .iter()
            .map(|e| e.bytes() + std::mem::size_of::<Arc<Edge>>() + std::mem::size_of::<f64>())
            .sum()
    }
    fn kept(&self) -> usize {
        self.scores.iter().filter(|&&s| s > 0.5).count()
    }
    fn reviewed(&self) -> bool {
        !self.discarded && !self.scores.is_empty()
    }
}
impl Sample {
    fn complete(&self) -> bool {
        !self.more && self.count == self.review.scores.len() && self.review.reviewed()
    }
    pub(super) fn tool_action(
        &self,
        i: usize,
        description: &str,
        room: bool,
    ) -> Option<(Action, String)> {
        if self.review.discarded {
            return None;
        }
        if self.review.scores.is_empty() {
            return room.then(|| (Action::Inspect(i), format!("Inspect {description}")));
        }
        (self.complete() && self.review.kept() > 0).then(|| {
            (
                Action::Answer(i),
                format!("Finish via {description} ({} accepted)", self.review.kept()),
            )
        })
    }
    fn summary(&self, z: &SemanticZipper<'_>) -> String {
        let examples = self
            .review
            .edges
            .iter()
            .zip(&self.review.scores)
            .take(3)
            .map(|(e, &p)| {
                format!(
                    "{} {}",
                    if p > 0.5 { "accept" } else { "reject" },
                    endpoint(z, e)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{} {}/{} accepted{} [{}]",
            relation(z, &self.edge.statement.predicate, self.edge.inverse),
            self.review.kept(),
            self.review.scores.len(),
            if self.complete() { "" } else { " (sample)" },
            examples
        )
    }
}

impl Frame {
    pub(super) fn view(
        &self,
        z: &SemanticZipper<'_>,
        schema: &Ontology<'_>,
        hints: Option<&Shapes>,
    ) -> ToolView {
        let mut view = ToolView::default();
        for s in &self.samples {
            if self.schema_seen {
                let mut info = relation_schema(z, schema, &s.edge);
                if let Some(shapes) = hints {
                    for rule in shapes.edge_hints(&s.edge, &z.labels) {
                        info.push_str(" SHACL ");
                        info.push_str(&rule)
                    }
                }
                view.schema.push(info);
            }
            if s.review.reviewed() {
                view.evidence.push(s.summary(z))
            }
        }
        view
    }
    pub(super) fn offer_tools(&self, actions: &mut Vec<Action>, paths: &mut Vec<String>) {
        if !self.schema_seen {
            actions.push(Action::Ontology);
            paths.push("Inspect ontology and shape hints for these relations".into())
        }
        if self.samples.iter().any(|s| s.review.reviewed()) {
            actions.push(Action::Discard);
            paths.push("Discard current reviews and try a different relation".into())
        }
    }
    pub(super) fn discard(&mut self) {
        for sample in &mut self.samples {
            if sample.review.reviewed() {
                sample.review.discarded = true;
            }
        }
    }
    pub(super) fn commit_review(&mut self, k: usize, query: &str) -> Option<Selection> {
        let sample = &mut self.samples[k];
        if !self.origin.path.trail.is_empty() || !sample.complete() || sample.review.kept() == 0 {
            return None;
        }
        let review = std::mem::take(&mut sample.review);
        self.retained -= review.bytes();
        Some(Selection {
            query: query.into(),
            source: sample.edge.source,
            edges: review.edges,
            scores: review.scores,
        })
    }
}
impl Pilot<'_> {
    // A timeout leaves the chosen action pending. A subsequent think call
    // continues with the same evidence, without repeating the action choice.
    pub(super) fn score_pending(
        &mut self,
        z: &mut SemanticZipper<'_>,
        deadline: Instant,
    ) -> Result<bool> {
        let Some(tools) = self.tools.as_mut() else {
            return Ok(false);
        };
        let Some((i, observation)) = &tools.pending else {
            return Ok(false);
        };
        let frame = self.stack.last_mut().unwrap();
        let sample = &mut frame.samples[*i];
        let request = FactRequest {
            question: z.question.into(),
            focus: observation.focus.clone(),
            context: tools.context.then(|| observation.clone()),
            facts: sample
                .review
                .edges
                .iter()
                .map(|e| z.fact_text(&frame.origin.key.focus, e))
                .collect(),
        };
        let now = Instant::now();
        ensure!(now < deadline, Stop::Time);
        let result = tools.model.score(&request, deadline - now);
        z.cost.model_us += now.elapsed().as_micros() as u64;
        let scores = result?;
        request.validate(&scores)?;
        self.trace.review_calls += 1;
        self.trace.voted += scores.len();
        sample.review.scores = scores;
        self.trace.accepted += sample.review.kept();
        // A partial page, a nested branch or a tie cannot reject a full query.
        if let Some(rejected) = &mut self.rejected
            && frame.origin.path.trail.is_empty()
            && sample.complete()
            && sample.review.scores.iter().all(|v| *v < 0.5)
            && result_form(z.lang.form, sample.edge.end()) == Form::Select
        {
            let mut route = frame.origin.path.clone();
            route.trail.push(sample.edge.clone());
            if let Some((query, false)) = pattern(z, &route) {
                rejected.push((sample.edge.source, query));
            }
        }
        self.trace.events.push(sample.summary(z));
        tools.pending = None;
        Ok(true)
    }
}
