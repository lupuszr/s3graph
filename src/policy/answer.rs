//! Supervised compatibility of a question with an observed answer set.
//! Only the fitted weights and encoder identity are needed at inference.
use super::*;
use oxrdf::{Term, vocab::xsd};

pub mod select;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Resource,
    Text,
    Number,
    Date,
    Boolean,
}

impl Kind {
    pub fn of(term: &Term) -> Self {
        let Term::Literal(l) = term else {
            return Self::Resource;
        };
        match l.datatype() {
            xsd::BOOLEAN => Self::Boolean,
            xsd::DATE | xsd::DATE_TIME | xsd::G_YEAR | xsd::G_YEAR_MONTH => Self::Date,
            xsd::INTEGER
            | xsd::FLOAT
            | xsd::DOUBLE
            | xsd::DECIMAL
            | xsd::INT
            | xsd::LONG
            | xsd::SHORT
            | xsd::BYTE
            | xsd::NON_NEGATIVE_INTEGER
            | xsd::POSITIVE_INTEGER
            | xsd::UNSIGNED_LONG
            | xsd::UNSIGNED_INT
            | xsd::UNSIGNED_SHORT
            | xsd::UNSIGNED_BYTE
            | xsd::NEGATIVE_INTEGER
            | xsd::NON_POSITIVE_INTEGER => Self::Number,
            _ => Self::Text,
        }
    }
}

pub struct Example {
    pub question: String,
    pub kind: Kind,
    pub multiple: bool,
    /// Absent for non-linear queries and ambiguous directions.
    pub path: Option<Vec<Step>>,
}

// Four softmax heads: RDF kind, set cardinality, terminal direction and depth.
const HEADS: [std::ops::Range<usize>; 4] = [0..5, 5..7, 7..9, 9..11];
const N: usize = 11;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerModel {
    version: u8,
    encoder: String,
    mean: Vec<f32>,
    weights: [Vec<f32>; N],
    bias: [f32; N],
}

pub(crate) struct Prediction([f32; N]);
impl Prediction {
    pub(crate) fn path(&self, inverse: bool, depth: usize) -> f64 {
        let dir = self.0[7 + usize::from(inverse)];
        let len = self.0[9 + usize::from(depth > 1)];
        0.16 * f64::from(dir - 0.5) + 0.10 * f64::from(len - 0.5)
    }
    pub(crate) fn kind(&self, kind: Kind) -> f64 {
        0.44 * f64::from(self.0[kind as usize])
    }
    pub(crate) fn set(&self, values: &[Term]) -> f64 {
        let mean =
            values.iter().map(|v| self.kind(Kind::of(v))).sum::<f64>() / values.len().max(1) as f64;
        mean + 0.08 * f64::from(self.0[5 + usize::from(values.len() > 1)] - 0.5)
    }
    pub(crate) fn modes(&self) -> [usize; 4] {
        HEADS.map(|h| {
            h.clone()
                .max_by(|&i, &j| self.0[i].total_cmp(&self.0[j]))
                .unwrap()
                - h.start
        })
    }
}

impl AnswerModel {
    pub fn save(&self, writer: impl Write) -> Result<()> {
        serde_json::to_writer(writer, self)?;
        Ok(())
    }
    pub fn load(reader: impl Read) -> Result<Self> {
        let m: Self = serde_json::from_reader(reader.take(32 << 20))?;
        ensure!(
            m.version == 1
                && !m.encoder.is_empty()
                && (1..=65535).contains(&m.mean.len())
                && m.mean.iter().all(|v| v.is_finite() && v.abs() <= 1.0001)
                && m.weights.iter().all(|w| w.len() == m.mean.len())
                && m.weights
                    .iter()
                    .flatten()
                    .chain(&m.bias)
                    .all(|v| v.is_finite() && v.abs() <= 100.),
            "invalid answer model"
        );
        Ok(m)
    }
    fn distribution(&self, x: &[f32]) -> Prediction {
        let mut logits = std::array::from_fn(|i| dot(x, &self.weights[i]) + self.bias[i]);
        for h in HEADS {
            let v = &mut logits[h];
            let max = v.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            for a in v.iter_mut() {
                *a = (*a - max).exp()
            }
            let sum = v.iter().sum::<f32>();
            for a in v {
                *a /= sum
            }
        }
        Prediction(logits)
    }
    pub(crate) fn bind(&self, q: &Question<'_>) -> Result<Prediction> {
        ensure!(
            q.ranker.policy.model == self.encoder && q.vector.len() == self.mean.len(),
            "incompatible answer encoder"
        );
        Ok(self.distribution(&center(&q.vector, &self.mean)))
    }
    pub fn fit(provider: &dyn Embedder, rows: &[Example]) -> Result<Self> {
        let d = provider.dimensions();
        ensure!(
            !rows.is_empty() && (1..=65535).contains(&d) && !provider.model().is_empty(),
            "empty answer training set or invalid encoder"
        );
        let mut model = Self {
            version: 1,
            encoder: provider.model().into(),
            mean: vec![0.; d],
            weights: std::array::from_fn(|_| vec![0.; d]),
            bias: [0.; N],
        };
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let mut vectors = provider.embed(&[&row.question])?;
            ensure!(vectors.len() == 1, "expected a single vector");
            let x = unit(vectors.pop().unwrap(), d)?;
            for (m, a) in model.mean.iter_mut().zip(&x) {
                *m += *a / rows.len() as f32
            }
            let path = row.path.as_ref().filter(|p| !p.is_empty());
            data.push((
                x,
                [
                    Some(row.kind as usize),
                    Some(usize::from(row.multiple)),
                    path.map(|p| usize::from(p.last().unwrap().inverse)),
                    path.map(|p| usize::from(p.len() > 1)),
                ],
            ));
        }
        for (x, _) in &mut data {
            *x = center(x, &model.mean)
        }
        // Deterministic SGD. Mask path labels for unsupported query algebra.
        for epoch in 0..32 {
            let lr = 0.6 / (1.0 + epoch as f32 * 0.08);
            for j in 0..data.len() {
                let (x, labels) = &data[if epoch % 2 == 0 {
                    j
                } else {
                    data.len() - 1 - j
                }];
                let y = model.distribution(x);
                for (range, label) in HEADS.into_iter().zip(labels) {
                    let Some(target) = label else { continue };
                    for (k, i) in range.enumerate() {
                        let delta = lr * (f32::from(k == *target) - y.0[i]);
                        model.bias[i] += delta * 0.05;
                        for (w, v) in model.weights[i].iter_mut().zip(x) {
                            *w += delta * v
                        }
                    }
                }
            }
        }
        Ok(model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct V;
    impl Embedder for V {
        fn model(&self) -> &str {
            "v1"
        }
        fn dimensions(&self) -> usize {
            2
        }
        fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            Ok(texts
                .iter()
                .map(|s| {
                    if *s == "a" {
                        vec![1., 0.]
                    } else {
                        vec![0., 1.]
                    }
                })
                .collect())
        }
    }
    #[test]
    fn answer_heads_round_trip_and_check_shape() -> Result<()> {
        let rows = [("a", Kind::Number), ("b", Kind::Resource)].map(|(s, kind)| Example {
            kind,
            question: s.into(),
            multiple: s == "b",
            path: None,
        });
        let mut bytes = vec![];
        AnswerModel::fit(&V, &rows)?.save(&mut bytes)?;
        let model = AnswerModel::load(bytes.as_slice())?;
        assert_eq!(
            model.distribution(&[1., -1.]).modes()[0],
            Kind::Number as usize
        );
        assert_eq!(model.distribution(&[-1., 1.]).modes()[1], 1);
        let mut val: serde_json::Value = serde_json::from_slice(&bytes)?;
        val["weights"][0] = serde_json::json!([]);
        assert!(AnswerModel::load(val.to_string().as_bytes()).is_err());
        Ok(())
    }
}
