use super::*;
use crate::tx::projection::iri_words;
use oxrdf::vocab::rdfs;

/// Small deterministic descriptions. Labels describe a move but never supply facts.
pub(super) struct Labels<'a>(HashMap<&'a NamedNode, &'a str>);
impl<'a> Labels<'a> {
    pub fn new(schema: &'a [Statement], hits: &'a [Hit]) -> Self {
        let mut map = HashMap::new();
        for st in schema.iter().chain(
            hits.iter()
                .flat_map(|h| h.context.dependencies.iter().chain([&h.context.statement])),
        ) {
            if st.predicate == rdfs::LABEL
                && let (Term::NamedNode(n), Term::Literal(l)) = (&st.subject, &st.object)
                && l.language().is_none_or(|v| v == "en")
            {
                map.entry(n)
                    .and_modify(|v: &mut &str| *v = (*v).min(l.value()))
                    .or_insert(l.value());
            }
        }
        Self(map)
    }
    pub(super) fn name(&self, node: &NamedNode) -> String {
        self.0
            .get(node)
            .map(|s| s.to_string())
            .unwrap_or_else(|| iri_words(node))
            .chars()
            .take(96)
            .collect()
    }
    pub(super) fn fact(&self, e: &Edge) -> String {
        let name = |t: &Term| match t {
            Term::NamedNode(n) => self.name(n),
            Term::Literal(l) => l.value().chars().take(100).collect(),
            _ => "entity".to_owned(),
        };
        let st = &e.statement;
        format!(
            "{} {} {}.",
            name(&st.subject),
            self.name(&st.predicate),
            name(&st.object)
        )
    }
    pub fn describe(&self, path: &Path, items: &[Arc<Edge>], order: &[usize]) -> Vec<String> {
        let lead = path
            .trail
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|e| self.fact(e))
            .collect::<Vec<_>>()
            .join(" ");
        let context = order
            .iter()
            .take(4)
            .map(|&i| self.fact(&items[i]))
            .collect::<Vec<_>>()
            .join(" ");
        let mut docs = vec![format!("{lead} {context}").trim().to_owned()];
        for &i in order {
            docs.push(format!("{} {lead}", self.fact(&items[i])).trim().to_owned());
        }
        docs
    }
}
fn unit(mut v: Vec<f32>, dims: usize) -> Result<Vec<f32>> {
    ensure!(dims > 0 && v.len() == dims, "wrong vector dimensions");
    let n = v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt();
    ensure!(n.is_finite() && n > 0., "invalid embedding");
    for x in &mut v {
        *x = (f64::from(*x) / n) as f32
    }
    Ok(v)
}
pub(super) struct Semantics<'a> {
    pub query: &'a dyn Embedder,
    pub passage: &'a dyn Embedder,
    pub vector: Option<Vec<f32>>,
}
impl Semantics<'_> {
    pub fn score(
        &mut self,
        text: &str,
        documents: &[String],
        cost: &mut Cost,
        deadline: Instant,
    ) -> Result<Vec<f64>> {
        let dims = self.query.dimensions();
        if self.vector.is_none() {
            let mut rows = self.query.embed(&[text])?;
            cost.embeddings += 1;
            ensure!(rows.len() == 1, "invalid query embedding response");
            self.vector = Some(unit(rows.pop().unwrap(), dims)?);
            cost.retained += dims * 4;
        }
        ensure!(Instant::now() < deadline, Stop::Time);
        let q = self.vector.as_ref().unwrap();
        let values = self
            .passage
            .embed(&documents.iter().map(String::as_str).collect::<Vec<_>>())?;
        cost.embeddings += documents.len();
        ensure!(
            values.len() == documents.len(),
            "invalid passage embedding response"
        );
        values
            .into_iter()
            .map(|v| {
                Ok(unit(v, dims)?
                    .iter()
                    .zip(q)
                    .map(|(&a, &b)| f64::from(a) * f64::from(b))
                    .sum::<f64>()
                    .clamp(-1., 1.))
            })
            .collect()
    }
}
