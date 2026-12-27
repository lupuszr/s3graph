//! Query-time ranking of candidate statements supplied by a retrieval pass.
//! No transaction, durable projection, graph-wide vector table or model download.
use super::*;
use crate::planner::{AnswerPlan, AnswerStrategy, vector::answer};

pub struct Reranker<'a> {
    schema: Vec<Statement>,
    passage: &'a dyn Embedder,
    question: &'a dyn Embedder,
    encoding: VectorEncoding,
}

impl<'a> Reranker<'a> {
    pub fn new(
        schema: Vec<Statement>,
        passage: &'a dyn Embedder,
        question: &'a dyn Embedder,
        encoding: VectorEncoding,
    ) -> Result<Self> {
        provider::validate_model(passage.model(), passage.dimensions())?;
        ensure!(
            passage.model() == question.model() && passage.dimensions() == question.dimensions(),
            "incompatible encoders"
        );
        Ok(Self {
            schema: context::filter_schema(schema)?,
            passage,
            question,
            encoding,
        })
    }

    fn encode(&self, input: &[&str]) -> Result<Vec<Bytes>> {
        let mut out = Vec::with_capacity(input.len());
        for batch in input.chunks(64) {
            let vectors = self.passage.embed(batch)?;
            ensure!(vectors.len() == batch.len(), "incorrect passage count");
            for v in vectors {
                provider::norm(self.passage.dimensions(), &v)?;
                out.push(self.encoding.pack(&v));
            }
        }
        Ok(out)
    }

    /// Use the same statement preparation, ontology grounding, masked question
    /// and score ordering as an indexed search. The caller supplies one graph.
    pub fn rerank(
        &self,
        graph: &str,
        text: &str,
        mut facts: Vec<Statement>,
        k: usize,
    ) -> Result<Vec<Hit>> {
        NamedNodeRef::new(graph)?;
        ensure!(k > 0 && !text.trim().is_empty());
        if facts.is_empty() {
            return Ok(vec![]);
        }
        facts.sort_by_cached_key(Statement::key);
        facts.dedup();
        let data = Documents::render_all(facts, self.schema.clone(), None)?;
        let vectors = self.encode(
            &data
                .documents
                .iter()
                .map(|d| d.text.as_str())
                .collect::<Vec<_>>(),
        )?;
        let labels = data.concept_texts();
        let concepts = self.encode(&labels.values().map(String::as_str).collect::<Vec<_>>())?;
        let index = Index {
            data,
            vectors,
            concepts: labels.into_keys().zip(concepts).collect(),
            source: [0; 32],
            links: Default::default(),
            paths: Default::default(),
        };
        let mut gate = Gate::default();
        let plan = index.retrieval(Candidates::Masked, text, true, &mut gate, None)?;
        let full = QueryNormalization::StripQuestionMark.prepare(text)?;
        let mask = plan.masked_question().map(str::to_owned);
        let mut inputs = vec![full.as_ref()];
        if let Some(m) = mask.as_deref()
            && m != full
        {
            inputs.push(m)
        }
        let q = self.question.embed(&inputs)?;
        ensure!(q.len() == inputs.len(), "incorrect question count");
        let config = Ranking {
            graph,
            encoding: self.encoding,
            dimensions: self.passage.dimensions(),
        };
        let vectors = QuestionVectors {
            original: &q[0],
            masked: mask.as_deref().map(|m| (m, q.last().unwrap().as_slice())),
        };
        index.rank(config, vectors, k, plan, &mut gate, None)
    }
}

impl Reader {
    /// Plan from ranked anchors and execute the probes and SPARQL on this reader.
    /// Callers transferring anchors between machines must check their snapshot pin.
    pub fn answer_from_hits(
        &self,
        text: &str,
        hits: &[Hit],
        schema: &[Statement],
        metrics: &mut VectorMetrics,
    ) -> Result<Vec<AnswerPlan>> {
        self.rank_answer_plans(text, hits, schema, 1, None, metrics)
    }

    /// Choose from the bounded set of plans before verification. A learned
    /// score cannot replace the answer or cause partial results to be emitted.
    pub fn rank_answer_plans(
        &self,
        text: &str,
        hits: &[Hit],
        schema: &[Statement],
        count: usize,
        policy: Option<&crate::policy::Question<'_>>,
        metrics: &mut VectorMetrics,
    ) -> Result<Vec<AnswerPlan>> {
        ensure!(
            (1..=answer::MAX_PLANS).contains(&count),
            "invalid plan count"
        );
        ensure!(
            policy.is_none_or(|p| p.text() == text),
            "policy question mismatch"
        );
        let Some(first) = hits.first() else {
            return Ok(vec![]);
        };
        ensure!(
            hits.iter()
                .all(|h| h.graph == first.graph && h.score.is_finite()),
            "mixed or invalid anchors"
        );
        answer::generate(
            self,
            &first.graph,
            text,
            hits,
            schema,
            answer::Options {
                strategy: AnswerStrategy::Auto,
                count,
                policy,
                bridges: &[],
            },
            metrics,
        )
    }
}
