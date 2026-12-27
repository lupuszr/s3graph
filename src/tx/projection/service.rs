//! Local-only SERVICE with typed bindings for the asserted anchor.
mod answer;
use super::*;
use crate::planner::vector::{
    self, Scope,
    follow::{Follow, Step},
};
use crate::spareval::{QueryEvaluator, QuerySolutionIter, ServiceHandler};
use oxrdf::{Literal, vocab::xsd};
use spargebra::{
    algebra::{Expression, GraphPattern},
    term::{NamedNodePattern, TermPattern as T, TriplePattern},
};

const NS: &str = "urn:s3graph:vector:";
#[derive(PartialEq, Eq, Hash)]
struct Request {
    name: String,
    question: String,
    k: usize,
    candidates: Candidates,
    normalization: QueryNormalization,
    scope: Option<Scope>,
    follow: Option<Follow>,
    follow_graph: Option<String>,
}
#[derive(Default)]
struct Matches {
    anchors: Vec<Hit>,
    steps: Option<Vec<Step>>,
    graph: String,
}
struct Parameters {
    request: Request,
    vars: Vec<oxrdf::Variable>,
    fields: Vec<Field>,
}
struct PreparedScope {
    request: Request,
    result: Result<(Projection, Keys, VectorMetrics)>,
}
#[derive(Default)]
struct Memo {
    prepared: Option<PreparedScope>,
    questions: HashMap<(String, String), Vec<f32>>,
    results: HashMap<Request, Arc<Matches>>,
}
struct Search {
    registry: Registry,
    token: Option<CancellationToken>,
    memo: Mutex<Memo>,
    prefilter: bool,
}
impl Registry {
    pub(crate) fn metrics(&self) -> Option<VectorMetrics> {
        let m = *self.stats.lock().unwrap();
        (m.searches > 0 || m.probes > 0).then_some(m)
    }
    pub(crate) fn reset_metrics(&self) {
        *self.stats.lock().unwrap() = VectorMetrics::default();
    }
    #[cfg(feature = "lateral")]
    pub(crate) fn record_probe(&self) {
        self.stats.lock().unwrap().probes += 1;
    }
    fn record_search(&self, m: VectorMetrics) {
        let mut stats = self.stats.lock().unwrap();
        stats.searches += 1;
        stats.prefilters += m.prefilters;
        stats.rdf_rows += m.rdf_rows;
        stats.rdf_keys += m.rdf_keys;
        stats.rdf_reads += m.rdf_reads;
        stats.rdf_bytes += m.rdf_bytes;
        stats.cosines += m.cosines;
        stats.eligible += m.eligible;
        stats.linked_entities += m.linked_entities;
        stats.weak_entities += m.weak_entities;
        stats.boosted += m.boosted;
        stats.entity_fallbacks += m.entity_fallbacks;
        stats.ontology_cosines += m.ontology_cosines;
        stats.verified_paths += m.verified_paths;
        stats.masked_questions += m.masked_questions;
        stats.predicate_matches += m.predicate_matches;
        stats.follow_probes += m.follow_probes;
        stats.follow_rows += m.follow_rows;
        stats.follow_hits += m.follow_hits;
    }
    pub(crate) fn register(
        &self,
        eval: QueryEvaluator,
        reader: &Reader,
        query: &spargebra::Query,
        prefilter: bool,
    ) -> QueryEvaluator {
        // Compile the same normalized algebra that spareval will pass to
        // the handler. Delay errors until the service is actually invoked.
        let prepared = vector::mandatory(query).and_then(|pattern| {
            let normalized = GraphPattern::from(&sparopt::algebra::GraphPattern::from(pattern));
            let Parameters { request, .. } = Search::parse(&normalized).ok()?;
            let scope = request.scope.as_ref()?;
            let result = self.get(&request.name).and_then(|p| {
                let mut m = VectorMetrics::default();
                let keys = scope.execute(reader, &p.graph, &mut m)?;
                Ok((p, keys, m))
            });
            Some(PreparedScope { request, result })
        });
        eval.with_service_handler(
            NamedNode::new_unchecked("urn:s3graph:vector:answer"),
            answer::Answers::new(self, reader),
        )
        .with_service_handler(
            NamedNode::new_unchecked(vector::SERVICE),
            Search {
                registry: self.clone(),
                token: reader.cancellation.clone(),
                prefilter,
                memo: Mutex::new(Memo {
                    prepared,
                    ..Default::default()
                }),
            },
        )
    }
}

fn parameters<'a>(pattern: &'a GraphPattern, out: &mut Vec<&'a TriplePattern>) -> Result<()> {
    match pattern {
        GraphPattern::Bgp { patterns } => out.extend(patterns),
        GraphPattern::Join { left, right } => {
            parameters(left, out)?;
            parameters(right, out)?;
        }
        _ => bail!("expected local vector service parameters"),
    }
    Ok(())
}

enum Field {
    Subject,
    Predicate,
    Object,
    Graph,
    Score,
    Cosine,
    Text,
    Via,
    Next,
}
impl Field {
    fn value(&self, h: &Hit, step: Option<&Step>, graph: &str) -> Option<Term> {
        let edge = step.and_then(|s| s.edge.as_deref());
        let t = edge.map_or(&h.context.statement, |e| &e.statement);
        Some(match self {
            Self::Via => {
                edge?;
                NamedNode::new_unchecked(h.iri.clone()).into()
            }
            Self::Next => {
                if edge?.inverse {
                    t.subject.clone()
                } else {
                    t.object.clone()
                }
            }
            Self::Subject => t.subject.clone(),
            Self::Predicate => t.predicate.clone().into(),
            Self::Object => t.object.clone(),
            Self::Graph => NamedNode::new_unchecked(if edge.is_some() {
                graph.to_owned()
            } else {
                h.graph.clone()
            })
            .into(),
            Self::Cosine => Literal::from(h.cosine).into(),
            Self::Score => Literal::from(step.map_or(h.score, |s| s.score)).into(),
            Self::Text => Literal::new_simple_literal(h.context.text.clone()).into(),
        })
    }
}
impl Search {
    fn results(&self, request: Request) -> Result<Arc<Matches>> {
        let Request {
            ref name,
            ref question,
            k,
            candidates,
            normalization,
            ref scope,
            follow,
            ref follow_graph,
        } = request;
        let full = normalization.prepare(question)?;
        ensure!(k > 0, "topK must be positive");
        let token = self.token.as_ref();
        check(token)?;
        let mut memo = self
            .memo
            .lock()
            .map_err(|_| anyhow::anyhow!("interrupted search"))?;
        if let Some(hits) = memo.results.get(&request) {
            return Ok(hits.clone());
        }
        let (p, keys, mut metrics) =
            if let Some(planned) = memo.prepared.take_if(|x| x.request == request) {
                let (p, keys, m) = planned.result?;
                (p, Some(keys), m)
            } else {
                let p = self.registry.get(name)?;
                let mut m = VectorMetrics::default();
                let keys = if let Some(scope) = scope {
                    let mut reader =
                        self.registry.source.as_ref().context("no pinned source")?(&[&p.graph])?;
                    reader.cancellation = self.token.clone();
                    Some(scope.execute(&reader, &p.graph, &mut m)?)
                } else {
                    None
                };
                (p, keys, m)
            };
        if let Some(keys) = &keys {
            metrics.prefilters = u64::from(self.prefilter);
            if keys.len() == 0 {
                self.registry.record_search(metrics);
                let hits = Arc::new(Matches::default());
                memo.results.insert(request, hits.clone());
                return Ok(hits);
            }
        }
        let mut gate = Gate {
            keys: keys.as_ref(),
            prefilter: self.prefilter,
            metrics,
        };
        let idx = self.registry.load(&p, token)?;
        let plan = idx.retrieval(candidates, question, p.grounded, &mut gate, token)?;
        let original = (p.model.clone(), full.into_owned());
        let masked = plan
            .masked_question()
            .map(|text| (p.model.clone(), text.to_owned()));
        let missing: Vec<_> = std::iter::once(&original)
            .chain(masked.as_ref().filter(|key| **key != original))
            .filter(|key| !memo.questions.contains_key(*key))
            .collect();
        if !missing.is_empty() {
            let texts: Vec<_> = missing.iter().map(|k| k.1.as_str()).collect();
            let vectors = self.registry.embed(&p, &texts)?;
            memo.questions
                .extend(missing.into_iter().cloned().zip(vectors));
        }
        let vectors = QuestionVectors {
            original: &memo.questions[&original],
            masked: masked
                .as_ref()
                .map(|key| (key.1.as_str(), memo.questions[key].as_slice())),
        };
        let rows = idx.rank((&p).into(), vectors, k, plan, &mut gate, token)?;
        let graph = follow_graph.as_deref().unwrap_or(&p.graph);
        let steps = if let Some(mode) = follow
            && !rows.is_empty()
        {
            let mut rd = self
                .registry
                .source
                .as_ref()
                .context("no pinned RDF graph")?(&[graph])?;
            rd.cancellation = self.token.clone();
            Some(mode.execute(&rd, graph, question, &rows, k, &mut gate.metrics)?)
        } else {
            None
        };
        let hits = Arc::new(Matches {
            anchors: rows,
            steps,
            graph: graph.to_string(),
        });
        self.registry.record_search(gate.metrics);
        memo.results.insert(request, hits.clone());
        Ok(hits)
    }
    fn parse(pattern: &GraphPattern) -> Result<Parameters> {
        let mut args = Vec::new();
        let (parameters_pattern, scope) = match pattern {
            GraphPattern::Filter {
                inner,
                expr: Expression::Exists(scope),
            } => (inner.as_ref(), Some(scope.as_ref())),
            other => (other, None),
        };
        parameters(parameters_pattern, &mut args)?;
        let T::Variable(id) = &args.first().context("empty vec:search")?.subject else {
            bail!("expected a match variable")
        };
        let mut vars = vec![id.clone()];
        let mut fields = Vec::new();
        let (mut projection, mut question, mut k) = (None, None, None);
        let mut candidates = Candidates::Configured;
        let (mut follow, mut follow_graph) = (None, None);
        let mut normalization = QueryNormalization::None;
        let mut seen = HashSet::new();
        for t in args {
            ensure!(
                matches!(&t.subject,T::Variable(v) if v==id),
                "expected one match variable"
            );
            let NamedNodePattern::NamedNode(n) = &t.predicate else {
                bail!("expected a vec: parameter")
            };
            let key = n
                .as_str()
                .strip_prefix(NS)
                .context("invalid vec: parameter")?;
            ensure!(seen.insert(key), "repeated vec:{key}");
            match (key, &t.object) {
                ("projection", T::NamedNode(n)) => projection = Some(n.as_str()),
                ("follow", T::NamedNode(n)) => {
                    follow = Some(match n.as_str().strip_prefix(NS) {
                        Some("auto") => Follow::Auto,
                        Some("sameValue") => Follow::SameValue,
                        _ => bail!("invalid vec:follow"),
                    })
                }
                ("followGraph", T::NamedNode(n)) => follow_graph = Some(n.as_str().to_owned()),
                ("normalization", T::NamedNode(n)) => {
                    normalization = match n.as_str().strip_prefix(NS) {
                        Some("none") => QueryNormalization::None,
                        Some("stripQuestionMark") => QueryNormalization::StripQuestionMark,
                        Some("lowercase") => QueryNormalization::Lowercase,
                        Some("both") => QueryNormalization::Both,
                        _ => bail!("invalid vec:normalization"),
                    };
                }
                ("candidates", T::NamedNode(n)) => {
                    candidates = match n.as_str().strip_prefix(NS) {
                        Some("entities") => Candidates::Entities,
                        Some("ontology") => Candidates::Ontology,
                        Some("grounded") => Candidates::Grounded,
                        Some("matching") => Candidates::Matching,
                        Some("maskOnly") => Candidates::MaskOnly,
                        Some("masked") => Candidates::Masked,
                        Some("all") => Candidates::All,
                        Some("auto") => Candidates::Auto,
                        Some("relations") => Candidates::Relations,
                        Some("labels") => Candidates::Labels,
                        _ => bail!("invalid vec:candidates"),
                    }
                }
                ("query", T::Literal(l)) if l.datatype() == xsd::STRING => {
                    question = Some(l.value())
                }
                ("topK", T::Literal(l)) if l.datatype() == xsd::INTEGER => {
                    k = Some(l.value().parse::<usize>()?)
                }
                (_, T::Variable(v)) => {
                    ensure!(!vars.contains(v), "expected distinct output variables");
                    vars.push(v.clone());
                    fields.push(match key {
                        "next" => Field::Next,
                        "via" => Field::Via,
                        "subject" => Field::Subject,
                        "predicate" => Field::Predicate,
                        "object" => Field::Object,
                        "score" => Field::Score,
                        "cosine" => Field::Cosine,
                        "graph" => Field::Graph,
                        "context" => Field::Text,
                        _ => bail!("invalid vec:{key} output"),
                    });
                }
                _ => bail!("invalid vec:{key} parameter"),
            }
        }
        ensure!(
            follow.is_none() || scope.is_none(),
            "vec:follow cannot be combined with scoped EXISTS"
        );
        ensure!(
            follow.is_some()
                || (follow_graph.is_none()
                    && !fields.iter().any(|v| matches!(v, Field::Next | Field::Via))),
            "vec:next, vec:via and vec:followGraph require vec:follow"
        );
        let scope = scope
            .map(|inner| {
                let mut columns = [None, None, None];
                let mut graph = None;
                for (v, field) in vars[1..].iter().zip(&fields) {
                    match field {
                        Field::Subject => columns[0] = Some(v.clone()),
                        Field::Predicate => columns[1] = Some(v.clone()),
                        Field::Object => columns[2] = Some(v.clone()),
                        Field::Graph => graph = Some(v),
                        _ => {}
                    }
                }
                Scope::new(inner, columns, graph, &vars)
            })
            .transpose()?;
        let request = Request {
            name: projection.context("missing projection")?.to_owned(),
            question: question.context("missing query")?.to_owned(),
            k: k.context("missing topK")?,
            candidates,
            normalization,
            scope,
            follow,
            follow_graph,
        };
        Ok(Parameters {
            request,
            vars,
            fields,
        })
    }
    fn execute(&self, pattern: &GraphPattern) -> Result<QuerySolutionIter<'static>> {
        let Parameters {
            request,
            vars,
            fields,
        } = Self::parse(pattern)?;
        let hits = self.results(request)?;
        Ok(QuerySolutionIter::from_tuples(
            vars.into(),
            (0..hits.steps.as_ref().map_or(hits.anchors.len(), Vec::len)).map(move |i| {
                let step = hits.steps.as_ref().map(|s| &s[i]);
                let h = &hits.anchors[step.map_or(i, |s| s.anchor)];
                let iri = step
                    .and_then(|s| s.edge.as_ref())
                    .map_or(&h.iri, |e| &e.iri);
                let mut row = vec![Some(Term::from(NamedNode::new_unchecked(iri.clone())))];
                row.extend(fields.iter().map(|f| f.value(h, step, &hits.graph)));
                Ok(row)
            }),
        ))
    }
}
impl ServiceHandler for Search {
    type Error = std::io::Error;
    fn handle(
        &self,
        pattern: &GraphPattern,
        _base: Option<&oxiri::Iri<String>>,
    ) -> Result<QuerySolutionIter<'static>, Self::Error> {
        self.execute(pattern).map_err(std::io::Error::other)
    }
}
