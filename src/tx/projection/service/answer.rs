//! A separate answer service keeps the anchor contract of vec:search intact.
use super::*;
use crate::planner::{
    AnswerPlan, AnswerStrategy,
    vector::answer::{self, MAX_PLANS},
};

#[derive(PartialEq, Eq, Hash)]
struct Key {
    name: String,
    text: String,
    graph: Option<String>,
    strategy: AnswerStrategy,
    count: usize,
}

pub(super) struct Answers {
    search: Search,
    plans: Mutex<HashMap<Key, Arc<Vec<AnswerPlan>>>>,
}
impl Answers {
    pub(super) fn new(registry: &Registry, reader: &Reader) -> Self {
        Self {
            search: Search {
                registry: registry.clone(),
                token: reader.cancellation.clone(),
                prefilter: true,
                memo: Mutex::default(),
            },
            plans: Mutex::default(),
        }
    }

    fn generate(&self, key: &Key) -> Result<Vec<AnswerPlan>> {
        ensure!(
            (1..=MAX_PLANS).contains(&key.count),
            "vec:plans must be between 1 and {MAX_PLANS}"
        );
        let reg = &self.search.registry;
        let p = reg.get(&key.name)?;
        let request = Request {
            name: key.name.clone(),
            question: key.text.clone(),
            k: 10,
            candidates: if p.grounded {
                Candidates::Masked
            } else {
                Candidates::Auto
            },
            normalization: QueryNormalization::StripQuestionMark,
            scope: None,
            follow: None,
            follow_graph: None,
        };
        let matches = self.search.results(request)?;
        let index = reg.load(&p, self.search.token.as_ref())?;
        let graph = match key.strategy {
            AnswerStrategy::Direct => p.graph.as_str(),
            AnswerStrategy::Auto => key.graph.as_deref().unwrap_or(&p.graph),
        };
        NamedNode::new(graph)?;
        let mut rd = reg.source.as_ref().context("no pinned RDF graph")?(&[&p.graph, graph])?;
        rd.cancellation = self.search.token.clone();
        let mut m = VectorMetrics::default();
        let plans = answer::generate(
            &rd,
            graph,
            &key.text,
            &matches.anchors,
            &index.data.schema,
            answer::Options {
                strategy: key.strategy,
                count: key.count,
                policy: None,
                bridges: &[],
            },
            &mut m,
        )?;
        let reads = rd.stats.borrow();
        let mut stats = reg.stats.lock().unwrap();
        stats.rdf_reads += reads.reads;
        stats.rdf_bytes += reads.bytes;
        stats.plans_generated += m.plans_generated;
        stats.plans_executed += m.plans_executed;
        stats.plans_too_broad += m.plans_too_broad;
        stats.plan_rows += m.plan_rows;
        stats.plan_probes += m.plan_probes;
        Ok(plans)
    }
    fn resolve(&self, key: Key) -> Result<Arc<Vec<AnswerPlan>>> {
        let mut cache = self
            .plans
            .lock()
            .map_err(|_| anyhow::anyhow!("interrupted planning"))?;
        if let Some(plans) = cache.get(&key) {
            return Ok(plans.clone());
        }
        let plans = Arc::new(self.generate(&key)?);
        cache.insert(key, plans.clone());
        Ok(plans)
    }
    fn execute(&self, pattern: &GraphPattern) -> Result<QuerySolutionIter<'static>> {
        let mut args = Vec::new();
        parameters(pattern, &mut args)?;
        let T::Variable(answer) = &args.first().context("empty vec:answer")?.subject else {
            bail!("expected an answer variable")
        };
        let mut vars = vec![answer.clone()];
        let mut fields = Vec::new();
        let mut seen = HashSet::new();
        let (mut name, mut text, mut graph) = (None, None, None);
        let mut strategy = AnswerStrategy::Auto;
        let mut count = 1;
        for t in args {
            ensure!(
                matches!(&t.subject,T::Variable(v) if v==answer),
                "expected one answer variable"
            );
            let NamedNodePattern::NamedNode(p) = &t.predicate else {
                bail!("expected vec:answer parameter")
            };
            let arg = p
                .as_str()
                .strip_prefix(NS)
                .context("invalid answer parameter")?;
            ensure!(seen.insert(arg), "duplicate vec:{arg}");
            match (arg, &t.object) {
                ("projection", T::NamedNode(n)) => name = Some(n.as_str().to_owned()),
                ("query", T::Literal(l)) if l.datatype() == xsd::STRING => {
                    text = Some(l.value().to_owned())
                }
                ("followGraph", T::NamedNode(n)) => graph = Some(n.as_str().to_owned()),
                ("strategy", T::NamedNode(n)) => {
                    strategy = match n.as_str().strip_prefix(NS) {
                        Some("direct") => AnswerStrategy::Direct,
                        Some("auto") => AnswerStrategy::Auto,
                        _ => bail!("invalid answer strategy"),
                    }
                }
                ("plans", T::Literal(l)) if l.datatype() == xsd::INTEGER => {
                    count = l.value().parse()?
                }
                ("plan" | "score" | "rank", T::Variable(v)) => {
                    ensure!(!vars.contains(v), "expected distinct answer variables");
                    vars.push(v.clone());
                    fields.push(arg.to_owned());
                }
                _ => bail!("invalid vec:{arg} answer parameter"),
            }
        }
        ensure!(
            count == 1 || seen.contains("rank"),
            "multiple plans require vec:rank"
        );
        let plans = self.resolve(Key {
            name: name.context("missing projection")?,
            text: text.context("missing question")?,
            graph,
            strategy,
            count,
        })?;
        let (mut i, mut j) = (0, 0);
        let output = std::iter::from_fn(move || {
            let plan = plans.get(i)?;
            let mut row = vec![Some(plan.answers[j].clone())];
            row.extend(fields.iter().map(|arg| {
                Some(Term::from(match arg.as_str() {
                    "rank" => Literal::from((i + 1) as i64),
                    "score" => Literal::from(plan.score),
                    _ => Literal::new_simple_literal(plan.sparql.clone()),
                }))
            }));
            j += 1;
            if j == plan.answers.len() {
                i += 1;
                j = 0;
            }
            Some(Ok(row))
        });
        Ok(QuerySolutionIter::from_tuples(vars.into(), output))
    }
}
impl ServiceHandler for Answers {
    type Error = std::io::Error;
    fn handle(
        &self,
        pattern: &GraphPattern,
        _base: Option<&oxiri::Iri<String>>,
    ) -> Result<QuerySolutionIter<'static>, Self::Error> {
        self.execute(pattern).map_err(std::io::Error::other)
    }
}
impl Snapshot {
    /// Rank and execute up to five distinct local SPARQL queries. The optional
    /// second graph supplies unembedded neighbors at this same version.
    pub fn answer_plans(
        &self,
        name: &str,
        text: &str,
        graph: Option<&str>,
        strategy: AnswerStrategy,
        count: usize,
    ) -> Result<Vec<AnswerPlan>> {
        let registry = self.reader.projections.as_ref().context("no projections")?;
        Answers::new(registry, &self.reader).generate(&Key {
            name: name.into(),
            text: text.into(),
            graph: graph.map(str::to_owned),
            strategy,
            count,
        })
    }
}
