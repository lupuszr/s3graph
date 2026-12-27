//! Local-only SERVICE with typed bindings for the asserted anchor.
use super::*;
use crate::planner::vector::{self, Scope};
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
    results: HashMap<Request, Arc<[Hit]>>,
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
}
impl Field {
    fn value(&self, h: &Hit) -> Term {
        let t = &h.context.statement;
        match self {
            Self::Subject => t.subject.clone(),
            Self::Predicate => t.predicate.clone().into(),
            Self::Object => t.object.clone(),
            Self::Graph => NamedNode::new_unchecked(h.graph.clone()).into(),
            Self::Cosine => Literal::from(h.cosine).into(),
            Self::Score => Literal::from(h.score).into(),
            Self::Text => Literal::new_simple_literal(h.context.text.clone()).into(),
        }
    }
}
impl Search {
    fn results(&self, request: Request) -> Result<Arc<[Hit]>> {
        let Request {
            ref name,
            ref question,
            k,
            candidates,
            normalization,
            ref scope,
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
                let hits: Arc<[Hit]> = Arc::from([]);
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
        let key = (p.model.clone(), full.into_owned());
        let vector = match memo.questions.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let mut rows = self.registry.embed(&p, &[&e.key().1])?;
                e.insert(rows.pop().context("missing query vector")?)
            }
        };
        let hits: Arc<[Hit]> = idx
            .rank(&p, vector, k, candidates, &mut gate, token)?
            .into();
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
        let mut candidates = Candidates::All;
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
                        Some("all") => Candidates::All,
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
            (0..hits.len()).map(move |i| {
                let h = &hits[i];
                let mut row = vec![Some(Term::from(NamedNode::new_unchecked(h.iri.clone())))];
                row.extend(fields.iter().map(|f| Some(f.value(h))));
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
