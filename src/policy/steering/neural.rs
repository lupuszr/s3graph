//! Offline, one-decision actor–critic. A zero-valued delegation action is
//! always available. All other actions come from the live cursor.
use super::*;
use crate::policy::transition::neighborhood::Space;
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};

const D: usize = 32;
const H: usize = 24;
const INPUT: usize = WIDTH + 3 * D + 8 + 3;
const TEMP: f32 = 0.08;
const FORMAT: &str = "s3graph-cursor-ac-1";
type Input = [f32; INPUT];

/// The existing pilot owns the GRU state and label table for this question.
#[derive(Clone, Copy, Default)]
pub struct Memory<'a> {
    pub(crate) hidden: [f32; 8],
    pub(crate) space: Option<&'a Space>,
}

/// Deterministic signed feature hashing. Use the same map in all three
/// channels so a shared coordinate has a consistent interpretation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Vector([f32; D]);
impl Vector {
    fn project(v: &[f32]) -> Self {
        let mut out = Self::default();
        for (i, x) in v.iter().enumerate() {
            let mut h = (i as u32).wrapping_add(1).wrapping_mul(0x9e3779b9);
            h = (h ^ (h >> 16)).wrapping_mul(0x85ebca6b);
            let k = ((h >> 16) as usize) % D;
            out.0[k] += if h & 0x80000000 == 0 { *x } else { -*x };
        }
        out
    }
    fn normalized(mut self) -> Self {
        let norm = dot(&self.0, &self.0).sqrt().max(1e-6);
        for x in &mut self.0 {
            *x /= norm
        }
        self
    }
    pub(crate) fn add(&mut self, v: Self) {
        for (a, b) in self.0.iter_mut().zip(v.0) {
            *a += b
        }
    }
}
impl Memory<'_> {
    pub(crate) fn edge(
        &self,
        q: &Question<'_>,
        predicate: Option<&NamedNode>,
        inverse: bool,
        endpoint: &str,
    ) -> Vector {
        let mut result = Vector::default();
        if let Some(p) = predicate {
            if let Some(r) = q.ranker.vocab.entries.get(p) {
                result.add(Vector::project(&r.centered));
            }
            if let Some(v) = self
                .space
                .and_then(|s| s.endpoint_class(&Vocabulary::predicate_text(p), inverse))
            {
                result.add(Vector::project(v));
            }
        }
        if let Some(v) = self.space.and_then(|s| s.name_vector(endpoint)) {
            result.add(Vector::project(v));
        }
        result.normalized()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    question: Vector,
    neighborhood: Vector,
    hidden: [f32; 8],
    actions: Vec<Vector>,
}
impl Observation {
    pub(crate) fn new(
        question: &Question<'_>,
        memory: Memory<'_>,
        mut neighborhood: Vector,
        actions: Vec<Vector>,
    ) -> Self {
        for &a in &actions {
            neighborhood.add(a)
        }
        Self {
            question: Vector::project(&question.centered).normalized(),
            neighborhood: neighborhood.normalized(),
            hidden: memory.hidden,
            actions,
        }
    }
    fn encode(&self, slot: usize, m: &OptionValue) -> Input {
        let mut x = [0.; INPUT];
        for (dst, &src) in x.iter_mut().zip(&m.features) {
            *dst = src as f32
        }
        let q = &self.question.0;
        let n = &self.neighborhood.0;
        let a = &self.actions[slot].0;
        let mut tail = &mut x[WIDTH..];
        for channel in [&q[..], &n[..], &a[..], &self.hidden[..]] {
            let (head, rest) = tail.split_at_mut(channel.len());
            head.copy_from_slice(channel);
            tail = rest;
        }
        tail.copy_from_slice(&[dot(q, n), dot(q, a), dot(n, a)]);
        x
    }
    pub fn coverage(&self) -> [usize; 4] {
        let present = |x: &[f32]| usize::from(x.iter().any(|&v| v != 0.));
        [
            present(&self.question.0),
            present(&self.neighborhood.0),
            present(&self.hidden),
            self.actions.iter().map(|v| present(&v.0)).sum(),
        ]
    }
}

/// Each row is an intervention and the observed terminal reward difference
/// from delegating in exactly the same state. Untested moves are masked.
pub struct Trial {
    action: usize,
    input: Input,
    gain: f32,
}
impl Trial {
    pub fn new(state: &Observation, slot: usize, m: &OptionValue, gain: f64) -> Result<Self> {
        ensure!(
            slot < state.actions.len() && gain.abs() <= 2.,
            "invalid intervention"
        );
        let input = state.encode(slot, m);
        ensure!(input.iter().all(|v| v.abs() <= 10.), "invalid cursor input");
        Ok(Self {
            action: m.action as usize,
            input,
            gain: gain as f32,
        })
    }
}

/// Two separate tanh networks share the encoding but no parameters.
/// The leading constant in OptionValue supplies the hidden layer bias.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Net {
    input: Vec<f32>,
    head: [[f32; H]; KINDS],
    bias: [f32; KINDS],
}
impl Net {
    fn init(rng: &mut impl Rng) -> Self {
        Self {
            input: (0..H * INPUT)
                .map(|_| rng.random_range(-0.15..0.15))
                .collect(),
            head: std::array::from_fn(|_| std::array::from_fn(|_| rng.random_range(-0.04..0.04))),
            bias: [0.; KINDS],
        }
    }
    fn valid(&self) -> bool {
        self.input.len() == H * INPUT
            && self
                .input
                .iter()
                .chain(self.head.iter().flatten())
                .chain(&self.bias)
                .all(|x| x.abs() <= 8.)
    }
    fn forward(&self, x: &Input, a: usize) -> (f32, [f32; H]) {
        let mut layer = [0.; H];
        for (v, w) in layer.iter_mut().zip(self.input.chunks_exact(INPUT)) {
            *v = dot(w, x).tanh();
        }
        (dot(&layer, &self.head[a]) + self.bias[a], layer)
    }
    fn update(&mut self, row: &Trial, h: [f32; H], step: f32) {
        let update = |w: &mut f32, d: f32| *w = (*w + d).clamp(-8., 8.);
        let a = row.action;
        update(&mut self.bias[a], step);
        for ((w, u), v) in self
            .input
            .chunks_exact_mut(INPUT)
            .zip(&mut self.head[a])
            .zip(h)
        {
            let grad = step * *u * (1. - v * v);
            for (weight, x) in w.iter_mut().zip(&row.input) {
                update(weight, grad * x)
            }
            update(u, step * v);
        }
    }
}

// Exact, entropy-regularized categorical policy gradient. Delegation has
// logit 0 and Q 0. Its probability contributes to the normalizer and V(s).
fn advantages(logits: &[f32], q: &[f32]) -> Vec<f32> {
    let peak = logits.iter().copied().fold(0., f32::max);
    let mut pi: Vec<_> = logits.iter().map(|z| (z - peak).exp()).collect();
    let sum = (-peak).exp() + pi.iter().sum::<f32>();
    for p in &mut pi {
        *p /= sum
    }
    let utility: Vec<_> = q.iter().zip(logits).map(|(v, l)| v - TEMP * l).collect();
    let baseline = dot(&pi, &utility);
    pi.iter()
        .zip(utility)
        .map(|(p, v)| p * (v - baseline))
        .collect()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActorCritic {
    format: String,
    encoder: String,
    dimensions: usize,
    actor: Net,
    critic: Net,
    margin: f64,
}
impl ActorCritic {
    pub fn fit(encoder: &str, dimensions: usize, states: &[Vec<Trial>]) -> Result<Self> {
        ensure!(
            !encoder.is_empty()
                && (1..=65535).contains(&dimensions)
                && !states.is_empty()
                && states.iter().all(|s| (1..=16).contains(&s.len())),
            "invalid intervention states"
        );
        let mut rng = StdRng::seed_from_u64(127);
        let mut critic = Net::init(&mut rng);
        let mut actor = Net::init(&mut rng);
        let mut order: Vec<_> = (0..states.len()).collect();
        // Monte Carlo Q regression on actual walks with one changed decision.
        for epoch in 0..18 {
            order.shuffle(&mut rng);
            let rate = 0.016 / (1. + epoch as f32 * 0.15);
            for &i in &order {
                for row in &states[i] {
                    let (pred, h) = critic.forward(&row.input, row.action);
                    critic.update(row, h, rate * (row.gain - pred).clamp(-1., 1.));
                }
            }
        }
        let values: Vec<Vec<_>> = states
            .iter()
            .map(|s| {
                s.iter()
                    .map(|row| critic.forward(&row.input, row.action).0.clamp(-1.05, 1.05))
                    .collect()
            })
            .collect();
        // Improve a distinct policy against the frozen fitted critic.
        for epoch in 0..24 {
            order.shuffle(&mut rng);
            let rate = 0.35 / (1. + epoch as f32 * 0.08);
            for &i in &order {
                let rows = &states[i];
                let (logits, hidden): (Vec<_>, Vec<_>) = rows
                    .iter()
                    .map(|r| actor.forward(&r.input, r.action))
                    .unzip();
                let grad = advantages(&logits, &values[i]);
                for ((r, h), g) in rows.iter().zip(hidden).zip(grad) {
                    actor.update(r, h, rate * g)
                }
            }
        }
        ensure!(actor.valid() && critic.valid(), "invalid fitted networks");
        Ok(Self {
            format: FORMAT.into(),
            encoder: encoder.into(),
            dimensions,
            actor,
            critic,
            margin: 0.,
        })
    }
    pub fn set_margin(&mut self, m: f64) -> Result<()> {
        ensure!((0.0..=2.).contains(&m), "invalid actor margin");
        self.margin = m;
        Ok(())
    }
    pub fn save(&self, w: impl Write) -> Result<()> {
        Ok(serde_json::to_writer(w, self)?)
    }
    pub fn load(reader: impl Read) -> Result<Self> {
        let mut buf = vec![];
        reader.take(262145).read_to_end(&mut buf)?;
        ensure!(buf.len() <= 262144, "oversized actor checkpoint");
        let m: Self = serde_json::from_slice(&buf)?;
        ensure!(
            m.format == FORMAT
                && !m.encoder.is_empty()
                && (1..=65535).contains(&m.dimensions)
                && m.actor.valid()
                && m.critic.valid()
                && (0.0..=2.).contains(&m.margin),
            "invalid actor checkpoint"
        );
        Ok(m)
    }
}
impl Driver for ActorCritic {
    fn compatible(&self, q: &Question<'_>) -> bool {
        self.encoder == q.ranker.policy.model && self.dimensions == q.centered.len()
    }
    fn uses_context(&self) -> bool {
        true
    }
    fn choose(&self, _: &[OptionValue]) -> Option<usize> {
        None
    }
    fn choose_in(&self, moves: &[OptionValue], obs: &Observation) -> Option<usize> {
        if obs.actions.len() != moves.len() {
            return None;
        }
        let mut best = None;
        let mut high = self.margin;
        for (i, m) in moves.iter().enumerate() {
            let score = self.actor.forward(&obs.encode(i, m), m.action as usize).0 * TEMP;
            let score = f64::from(score.clamp(-2., 2.));
            if score > high {
                best = Some(i);
                high = score
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actor_gradient_includes_delegation() {
        let objective = |xs: [f32; 2]| {
            let p = xs.map(f32::exp);
            let z = 1. + p[0] + p[1];
            let [a, b] = p.map(|x| x / z);
            let c = 1. / z;
            a * 0.55 - b * 0.3 - TEMP * (a * a.ln() + b * b.ln() + c * c.ln())
        };
        let logits = [-0.3, 0.42];
        for (i, g) in advantages(&logits, &[0.55, -0.3]).iter().enumerate() {
            let mut l = logits;
            let mut r = logits;
            l[i] -= 1e-3;
            r[i] += 1e-3;
            assert!((g - (objective(r) - objective(l)) / 2e-3).abs() < 1e-4);
        }
        assert!(advantages(&[0.], &[1.])[0] > 0.);
        assert!(advantages(&[0.], &[-1.])[0] < 0.);
    }

    fn state() -> Observation {
        let v = Vector::project(&[1., 0.]);
        let w = Vector::project(&[0., 1.]);
        Observation {
            question: v,
            neighborhood: w,
            hidden: [0.2; 8],
            actions: vec![v, w],
        }
    }
    fn moves() -> [OptionValue; 2] {
        let mut features = [0.; WIDTH];
        features[0] = 1.;
        [OptionValue {
            action: Action::Follow,
            features,
        }; 2]
    }
    #[test]
    fn fits_observed_edge_and_declines_invalid_models() -> Result<()> {
        let mut s = state();
        let choices = moves();
        let data = (0..24)
            .map(|_| {
                Ok(vec![
                    Trial::new(&s, 0, &choices[0], 0.85)?,
                    Trial::new(&s, 1, &choices[1], -0.55)?,
                ])
            })
            .collect::<Result<Vec<_>>>()?;
        let model = ActorCritic::fit("test", 2, &data)?;
        assert_eq!(model.choose_in(&choices, &s), Some(0));
        assert_eq!(model.choose(&choices), None);
        s.actions.reverse();
        assert_eq!(model.choose_in(&choices, &s), Some(1));
        assert_eq!(model.choose_in(&choices[..1], &s), None);
        let mut bytes = Vec::new();
        model.save(&mut bytes)?;
        let mut loaded = ActorCritic::load(bytes.as_slice())?;
        assert_eq!(loaded.choose_in(&choices, &s), Some(1));
        loaded.set_margin(2.)?;
        assert_eq!(loaded.choose_in(&choices, &s), None);
        assert!(loaded.set_margin(f64::NAN).is_err());
        loaded.critic.input.pop();
        bytes.clear();
        loaded.save(&mut bytes)?;
        assert!(ActorCritic::load(bytes.as_slice()).is_err());
        assert!(ActorCritic::load(std::io::repeat(0)).is_err());
        assert!(Trial::new(&s, 2, &choices[0], 1.).is_err());
        assert!(Trial::new(&s, 0, &choices[0], f64::NAN).is_err());
        Ok(())
    }
    #[test]
    fn channels_are_distinct_and_use_the_same_projection() {
        let s = state();
        let x = s.encode(0, &moves()[0]);
        assert_eq!(s.coverage(), [1, 1, 1, 2]);
        assert_eq!(&x[WIDTH..WIDTH + D], &s.question.0);
        assert_eq!(&x[WIDTH + D..WIDTH + 2 * D], &s.neighborhood.0);
        assert_eq!(&x[WIDTH + 2 * D..WIDTH + 3 * D], &s.actions[0].0);
        assert_eq!(&x[WIDTH + 3 * D..INPUT - 3], &s.hidden);
        assert_eq!(x[INPUT - 2], 1.);
    }
}
