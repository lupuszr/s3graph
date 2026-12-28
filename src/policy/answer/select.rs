//! Learn which of several already executed answers to return. Input zero is
//! the incumbent. Training labels are never part of an inference candidate.
use super::*;
use std::collections::HashSet;

const WIDTH: usize = 14;

/// Complete bindings and a path over the same question and RDF snapshot.
pub struct Candidate<'a> {
    pub path: &'a [Step],
    pub values: &'a [Term],
}

#[derive(Clone, Copy)]
pub struct Features([f64; WIDTH]);

#[derive(Clone, Copy)]
pub struct Label {
    pub features: Features,
    pub f1: f64,
}

#[derive(Debug, Serialize)]
pub struct Choice {
    pub index: usize,
    /// Difference of learned utilities, not a probability.
    pub advantage: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    version: u8,
    encoder: String,
    weights: [f64; WIDTH],
    margin: f64,
}

#[derive(Serialize)]
pub struct Fit {
    pub groups: usize,
    pub informative: usize,
    pub pairs: usize,
    pub calibration_groups: usize,
    pub calibration_f1_before: f64,
    pub calibration_f1_after: f64,
    pub switches: usize,
    pub margin: f64,
}

impl AnswerModel {
    /// Bind the shared question once for the entire group. The model receives
    /// no source ID, benchmark answer, question ID or runtime counters.
    pub fn describe(&self, q: &Question<'_>, choices: &[Candidate<'_>]) -> Result<Vec<Features>> {
        let p = self.bind(q)?;
        Ok(choices.iter().map(|c| p.features(q, c)).collect())
    }
}

impl Prediction {
    fn features(&self, q: &Question<'_>, c: &Candidate<'_>) -> Features {
        let n = c.values.len();
        let mut kinds = [0_usize; 5];
        for v in c.values {
            kinds[Kind::of(v) as usize] += 1;
        }
        let type_fit = kinds
            .iter()
            .zip(&self.0)
            .map(|(n, p)| *n as f64 * f64::from(*p))
            .sum::<f64>()
            / n.max(1) as f64;
        let count_fit = f64::from(self.0[5 + usize::from(n > 1)]);
        let end = c.path.last();
        let direction = end.map_or(0., |e| f64::from(self.0[7 + usize::from(e.inverse)]) - 0.5);
        let depth = f64::from(self.0[9 + usize::from(c.path.len() > 1)]) - 0.5;
        let signal = end.and_then(|e| q.signal(&e.predicate));
        let size = (n as f64).ln_1p().min(8.) / 4.;
        Features([
            type_fit,
            count_fit,
            direction,
            depth,
            signal.map_or(0., |s| (f64::from(s.cos) - 0.8) * 5.),
            signal.map_or(0., |s| f64::from(s.centered) * 3.),
            signal.map_or(0., |s| f64::from(s.coverage)),
            signal.map_or(0., |s| f64::from(s.matching)),
            f64::from(signal.is_some()),
            size,
            size * (1. - count_fit),
            f64::from(n == 1),
            f64::from(kinds.iter().filter(|&&v| v > 0).count() > 1),
            f64::from(end.is_some_and(|e| e.inverse)),
        ])
    }
}

impl Selector {
    pub fn save(&self, writer: impl Write) -> Result<()> {
        serde_json::to_writer(writer, self)?;
        Ok(())
    }
    pub fn load(reader: impl Read) -> Result<Self> {
        let data: Self = serde_json::from_reader(reader.take(65536))?;
        ensure!(
            data.version == 1
                && !data.encoder.is_empty()
                && data
                    .weights
                    .iter()
                    .all(|x| x.is_finite() && x.abs() <= 100.)
                && data.margin.is_finite()
                && data.margin >= 0.,
            "invalid selector"
        );
        Ok(data)
    }
    fn score(&self, x: &Features) -> f64 {
        x.0.iter().zip(&self.weights).map(|(a, b)| a * b).sum()
    }
    fn pick(&self, group: impl Iterator<Item = (usize, Features)>) -> Choice {
        let mut best = Choice {
            index: 0,
            advantage: 0.,
        };
        let mut baseline = None;
        for (i, x) in group {
            let s = self.score(&x);
            let delta = s - *baseline.get_or_insert(s);
            if delta > self.margin && delta > best.advantage {
                best = Choice {
                    index: i,
                    advantage: delta,
                };
            }
        }
        best
    }
    pub fn choose(
        &self,
        model: &AnswerModel,
        q: &Question<'_>,
        choices: &[Candidate<'_>],
    ) -> Result<Choice> {
        let base = choices.first().context("missing original answer")?;
        ensure!(self.encoder == model.encoder, "selector encoder mismatch");
        let features = model.describe(q, choices)?;
        let original: HashSet<_> = base.values.iter().collect();
        // An abstention or an equivalent answer must never displace the original.
        let viable = |i: usize| {
            let c = &choices[i];
            i == 0
                || (!c.values.is_empty()
                    && (c.values.len() != original.len()
                        || c.values.iter().any(|v| !original.contains(v))))
        };
        Ok(self.pick(features.into_iter().enumerate().filter(|(i, _)| viable(*i))))
    }

    /// Pairwise logistic loss weighted by the observed set-F1 difference.
    /// Normalize within each question so high-degree nodes cannot dominate.
    /// The independent calibration partition only chooses an abstention margin.
    pub fn fit(
        encoder: &str,
        train: &[Vec<Label>],
        calibration: &[Vec<Label>],
    ) -> Result<(Self, Fit)> {
        ensure!(
            !encoder.is_empty() && !calibration.is_empty(),
            "missing selector inputs"
        );
        for group in train.iter().chain(calibration) {
            ensure!(
                !group.is_empty() && group.iter().all(|x| (0.0..=1.).contains(&x.f1)),
                "invalid selector labels"
            );
        }
        let mut pairs = vec![];
        let mut informative = 0;
        for group in train {
            let mut weight = 0.;
            let start = pairs.len();
            for (i, a) in group.iter().enumerate() {
                for b in &group[..i] {
                    let delta = a.f1 - b.f1;
                    if delta == 0. {
                        continue;
                    }
                    let diff = std::array::from_fn(|k| {
                        delta.signum() * (a.features.0[k] - b.features.0[k])
                    });
                    pairs.push((Features(diff), delta.abs()));
                    weight += delta.abs();
                }
            }
            if weight > 0. {
                informative += 1;
                for (_, w) in &mut pairs[start..] {
                    *w /= weight
                }
            }
        }
        ensure!(informative > 0, "no differing training rewards");
        let mut m = Self {
            version: 1,
            encoder: encoder.into(),
            weights: [0.; WIDTH],
            margin: 0.,
        };
        for _ in 0..250 {
            let mut grad = [0.; WIDTH];
            for (x, w) in &pairs {
                let scale = w / (1. + m.score(x).exp());
                for (g, v) in grad.iter_mut().zip(x.0) {
                    *g += scale * v
                }
            }
            for (w, g) in m.weights.iter_mut().zip(grad) {
                *w += 0.5 * (g / informative as f64 - 0.015 * *w);
            }
        }
        let mut margins = vec![0.];
        let trials: Vec<_> = calibration
            .iter()
            .map(|group| {
                let choice = m.pick(group.iter().enumerate().map(|(i, l)| (i, l.features)));
                margins.push(choice.advantage);
                (choice.advantage, group[0].f1, group[choice.index].f1)
            })
            .collect();
        let before = trials.iter().map(|t| t.1).sum::<f64>();
        let mut best = f64::NEG_INFINITY;
        let mut switches = usize::MAX;
        for margin in margins {
            let mut score = 0.;
            let mut changed = 0;
            for &(gap, old, new) in &trials {
                if gap > margin {
                    score += new;
                    changed += 1;
                } else {
                    score += old;
                }
            }
            if score > best || (score == best && changed < switches) {
                best = score;
                switches = changed;
                m.margin = margin;
            }
        }
        let report = Fit {
            groups: train.len(),
            informative,
            pairs: pairs.len(),
            calibration_groups: calibration.len(),
            calibration_f1_before: before * 100. / trials.len() as f64,
            calibration_f1_after: best * 100. / trials.len() as f64,
            switches,
            margin: m.margin,
        };
        Ok((m, report))
    }
}
