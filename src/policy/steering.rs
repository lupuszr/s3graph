//! A policy over legal cursor operations. Each head estimates the change in
//! terminal reward from taking one action instead of delegating to the planner.
use super::*;

pub mod attention;
pub mod neural;

const WIDTH: usize = 24;
const KINDS: usize = 6;
type Row = [f64; WIDTH];

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub enum Action {
    Verify,
    Page,
    Focus,
    Back,
    Stop,
    Follow,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct OptionValue {
    pub action: Action,
    pub features: [f64; WIDTH],
}

/// Return a zero-based index into the offered actions. None follows the
/// ordinary scheduler. A controller cannot construct an arbitrary RDF request.
pub trait Driver {
    /// Opt into the full E5 scene instead of the compact actor observation.
    fn uses_attention(&self) -> bool {
        false
    }
    fn choose_scene(
        &self,
        moves: &[OptionValue],
        _scene: &attention::Scene,
    ) -> Result<Option<usize>> {
        Ok(self.choose(moves))
    }
    fn compatible(&self, _question: &Question<'_>) -> bool {
        true
    }
    fn choose(&self, moves: &[OptionValue]) -> Option<usize>;
    /// Training observers can identify a legal first hop before choosing.
    /// No labels are supplied by the cursor or encoded in the model input.
    fn observe_first_hop(
        &self,
        _slot: usize,
        _predicate: &NamedNode,
        _inverse: bool,
        _node: &NamedNode,
    ) {
    }
    /// Only opt-in drivers pay for semantic projection and recurrent state.
    fn uses_context(&self) -> bool {
        false
    }
    fn choose_in(&self, moves: &[OptionValue], _context: &neural::Observation) -> Option<usize> {
        self.choose(moves)
    }
}

#[derive(Debug, Serialize, Default)]
pub struct Trace {
    pub offered: [usize; KINDS],
    pub steps: Vec<Option<Action>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    version: u8,
    encoder: String,
    weights: [Row; KINDS],
    margin: f64,
}

impl Model {
    pub fn load(input: impl Read) -> Result<Self> {
        let mut bytes = Vec::new();
        input.take(32769).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 32768, "oversized movement model");
        let m: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            m.version == 1
                && !m.encoder.is_empty()
                && (0.0..=2.).contains(&m.margin)
                && m.weights
                    .iter()
                    .flatten()
                    .all(|w| w.is_finite() && w.abs() <= 100.),
            "invalid movement model"
        );
        Ok(m)
    }
    pub fn save(&self, output: impl Write) -> Result<()> {
        serde_json::to_writer(output, self)?;
        Ok(())
    }
    pub fn compatible(&self, question: &Question<'_>) -> bool {
        self.encoder == question.ranker.policy.model
    }
    pub fn set_margin(&mut self, margin: f64) -> Result<()> {
        ensure!((0.0..=2.).contains(&margin), "invalid margin");
        self.margin = margin;
        Ok(())
    }
    pub fn gain(&self, option: &OptionValue) -> f64 {
        self.weights[option.action as usize]
            .iter()
            .zip(&option.features)
            .map(|(a, b)| a * b)
            .sum()
    }
    /// Fit an independent ridge regression for each action family. Labels
    /// are paired differences from a walk with the same prefix and no override.
    pub fn fit(encoder: &str, samples: &[(OptionValue, f64)]) -> Result<Self> {
        ensure!(
            !encoder.is_empty() && !samples.is_empty(),
            "missing training examples"
        );
        let mut weights = [[0.; WIDTH]; KINDS];
        for (head, row) in weights.iter_mut().enumerate() {
            let mut normal = [[0.; WIDTH]; WIDTH];
            let mut rhs = [0.; WIDTH];
            for (j, r) in normal.iter_mut().enumerate() {
                r[j] = 2.;
            }
            for (x, y) in samples.iter().filter(|(x, _)| x.action as usize == head) {
                ensure!(
                    y.abs() <= 2. && x.features.iter().all(|v| v.abs() <= 10.),
                    "invalid steering example"
                );
                for (i, &a) in x.features.iter().enumerate() {
                    rhs[i] += a * y;
                    for (cell, b) in normal[i].iter_mut().zip(&x.features) {
                        *cell += a * b;
                    }
                }
            }
            // Positive regularization keeps the system positive definite,
            // even when an action is never observed.
            for i in 0..WIDTH {
                let pivot = normal[i];
                for j in i + 1..WIDTH {
                    let k = normal[j][i] / pivot[i];
                    for (a, b) in normal[j].iter_mut().zip(pivot) {
                        *a -= k * b;
                    }
                    rhs[j] -= k * rhs[i];
                }
            }
            for i in (0..WIDTH).rev() {
                let s: f64 = normal[i][i + 1..]
                    .iter()
                    .zip(&row[i + 1..])
                    .map(|(x, y)| x * y)
                    .sum();
                row[i] = (rhs[i] - s) / normal[i][i];
            }
        }
        Ok(Self {
            version: 1,
            encoder: encoder.into(),
            weights,
            margin: 0.,
        })
    }
}
impl Driver for Model {
    fn compatible(&self, question: &Question<'_>) -> bool {
        self.compatible(question)
    }
    fn choose(&self, moves: &[OptionValue]) -> Option<usize> {
        let mut best = None;
        let mut high = self.margin;
        for (i, m) in moves.iter().enumerate() {
            let s = self.gain(m).clamp(-2., 2.);
            if s > high {
                best = Some(i);
                high = s;
            }
        }
        best
    }
}
