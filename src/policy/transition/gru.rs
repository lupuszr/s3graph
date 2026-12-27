//! A small GRU over executed choices. Training differentiates the whole prefix.
use super::*;
use rand::Rng;
pub(super) const N: usize = 8;
pub(super) type Hidden = [f32; N];
type Input = [f32; N * 2 + 1];
type Matrix = [Input; N];

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Gru {
    reset: Matrix,
    update: Matrix,
    candidate: Matrix,
    readout: [Hidden; N],
}

fn join(x: Hidden, h: Hidden) -> Input {
    std::array::from_fn(|i| {
        if i < N {
            x[i]
        } else if i < 2 * N {
            h[i - N]
        } else {
            1.
        }
    })
}
fn gate(m: &Matrix, x: &Input) -> Hidden {
    m.map(|row| 1. / (1. + (-dot(&row, x)).exp()))
}
struct Step {
    input: Input,
    masked: Input,
    r: Hidden,
    z: Hidden,
    g: Hidden,
    out: Hidden,
}
impl Gru {
    pub fn init(rng: &mut impl Rng) -> Self {
        let mut g = Self::default();
        for w in g
            .reset
            .iter_mut()
            .chain(&mut g.update)
            .chain(&mut g.candidate)
            .flatten()
            .chain(g.readout.iter_mut().flatten())
        {
            *w = rng.random_range(-0.32..0.32);
        }
        g
    }
    fn step(&self, h: Hidden, x: Hidden) -> Step {
        let input = join(x, h);
        let r = gate(&self.reset, &input);
        let z = gate(&self.update, &input);
        let masked = join(x, std::array::from_fn(|i| r[i] * h[i]));
        let g = self.candidate.map(|row| dot(&row, &masked).tanh());
        let out = std::array::from_fn(|i| (1. - z[i]) * h[i] + z[i] * g[i]);
        Step {
            input,
            masked,
            r,
            z,
            g,
            out,
        }
    }
    pub fn next(&self, h: Hidden, x: Hidden) -> Hidden {
        self.step(h, x).out
    }
    pub fn score(&self, h: &Hidden, x: &Hidden) -> f32 {
        self.readout
            .iter()
            .zip(x)
            .map(|(row, v)| dot(row, h) * v)
            .sum()
    }
    pub fn learn(&mut self, prefix: &[Hidden], diff: Hidden, rate: f32) {
        if prefix.is_empty() {
            return;
        }
        let mut h = [0.; N];
        let tape: Vec<_> = prefix
            .iter()
            .map(|&x| {
                let s = self.step(h, x);
                h = s.out;
                s
            })
            .collect();
        let gain = rate / (1. + self.score(&h, &diff).exp());
        let mut grad = Self::default();
        let mut dh: Hidden = [0.; N];
        for (i, dx) in diff.into_iter().enumerate() {
            for (j, d) in dh.iter_mut().enumerate() {
                *d += gain * dx * self.readout[i][j];
                grad.readout[i][j] = gain * dx * h[j];
            }
        }
        for s in tape.iter().rev() {
            let mut prev: Hidden = std::array::from_fn(|j| dh[j] * (1. - s.z[j]));
            let mut dr = [0.; N];
            for (i, &d) in dh.iter().enumerate() {
                let dz = d * (s.g[i] - s.input[N + i]) * s.z[i] * (1. - s.z[i]);
                let dg = d * s.z[i] * (1. - s.g[i] * s.g[i]);
                for j in 0..s.input.len() {
                    grad.update[i][j] += dz * s.input[j];
                    grad.candidate[i][j] += dg * s.masked[j];
                }
                for j in 0..N {
                    let dm = dg * self.candidate[i][N + j];
                    prev[j] += dz * self.update[i][N + j] + dm * s.r[j];
                    dr[j] += dm * s.input[N + j] * s.r[j] * (1. - s.r[j]);
                }
            }
            for (i, d) in dr.into_iter().enumerate() {
                for j in 0..s.input.len() {
                    grad.reset[i][j] += d * s.input[j];
                }
                for (j, v) in prev.iter_mut().enumerate() {
                    *v += d * self.reset[i][N + j];
                }
            }
            dh = prev;
        }
        let all = |g: Self| {
            g.reset
                .into_iter()
                .chain(g.update)
                .chain(g.candidate)
                .flatten()
                .chain(g.readout.into_iter().flatten())
        };
        for (v, d) in self
            .reset
            .iter_mut()
            .chain(&mut self.update)
            .chain(&mut self.candidate)
            .flatten()
            .chain(self.readout.iter_mut().flatten())
            .zip(all(grad))
        {
            *v = (*v + d.clamp(-0.1, 0.1)).clamp(-4., 4.);
        }
    }
}
impl Gru {
    pub fn valid(&self) -> bool {
        self.reset
            .iter()
            .chain(&self.candidate)
            .chain(&self.update)
            .flatten()
            .chain(self.readout.iter().flatten())
            .all(|w| w.is_finite() && w.abs() <= 4.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};

    // Verify the analytic recurrence through several distinct previous moves.
    #[test]
    fn bptt_matches_numerical_gradient_for_every_parameter() {
        let mut rng = StdRng::seed_from_u64(721);
        let model = Gru::init(&mut rng);
        let prefix: [Hidden; 4] =
            std::array::from_fn(|_| std::array::from_fn(|_| rng.random_range(-0.9..0.9)));
        let diff: Hidden = std::array::from_fn(|_| rng.random_range(-0.7..0.7));
        let objective = |g: &Gru| {
            let h = prefix.iter().fold([0.; N], |h, &x| g.next(h, x));
            -(-f64::from(g.score(&h, &diff))).exp().ln_1p()
        };
        fn weights(m: &mut Gru) -> impl Iterator<Item = &mut f32> {
            m.reset
                .iter_mut()
                .chain(&mut m.update)
                .chain(&mut m.candidate)
                .flatten()
                .chain(m.readout.iter_mut().flatten())
        }
        let mut trained = model.clone();
        let rate = 0.1;
        trained.learn(&prefix, diff, rate);
        let mut original = model.clone();
        let step = 0.003;
        for (j, (w0, w1)) in weights(&mut original)
            .zip(weights(&mut trained))
            .enumerate()
        {
            let shifted = |d| {
                let mut g = model.clone();
                *weights(&mut g).nth(j).unwrap() += d;
                objective(&g)
            };
            let slope = (shifted(step) - shifted(-step)) / f64::from(2. * step);
            let grad = f64::from((*w1 - *w0) / rate);
            assert!((grad - slope).abs() < 3e-5, "{j}: {grad} vs {slope}");
        }
    }
}
