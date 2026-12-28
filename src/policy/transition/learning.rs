//! Optional residuals over a frozen movement model. The policy can choose only
//! existing moves. Each controller has a separate recurrent state per question.
use super::gru::{Gru, Hidden};
use super::neighborhood::{Signal, Space};
use super::*;
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Context,
    Memory,
    Value,
    Online,
    All,
}
impl Mode {
    fn context(self) -> bool {
        matches!(self, Self::Context | Self::All)
    }
    fn memory(self) -> bool {
        matches!(self, Self::Memory | Self::All)
    }
    fn value(self) -> bool {
        matches!(self, Self::Value | Self::All)
    }
    fn online(self) -> bool {
        matches!(self, Self::Online | Self::All)
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Learned {
    version: String,
    pub mode: Mode,
    pub base: String,
    neighborhood: [Signal; 3],
    memory: Gru,
    critic: [Head; 2],
    actor: [Features; 3],
}
#[derive(Clone, Copy)]
struct Move {
    path: Hidden,
    semantic: Signal,
    features: Features,
    logit: f32,
}
fn hidden(x: &Features) -> Hidden {
    [
        x[0],
        x[1] + x[2] + x[3],
        x[4] + x[5],
        x[6] + x[8],
        x[7],
        x[19],
        x[26],
        x[14] - x[13],
    ]
}
fn row(x: &Features, sem: Signal, logit: f32) -> Move {
    let mut features = [0.; 32];
    features[..10].copy_from_slice(&x[..10]);
    for (i, &j) in [11, 12, 13, 14, 15, 16, 19, 20, 22, 26, 28, 30]
        .iter()
        .enumerate()
    {
        features[10 + i] = x[j];
    }
    features[22] = logit.tanh();
    features[23] = 1.;
    features[24..].copy_from_slice(&[
        sem[0], sem[1], sem[2], sem[3], sem[4], sem[6], sem[7], sem[8],
    ]);
    Move {
        path: hidden(x),
        semantic: sem,
        features,
        logit,
    }
}
fn sigmoid(v: f32) -> f32 {
    1. / (1. + (-v).exp())
}
fn menu(c: &Controller<'_>, space: Option<&Space>, req: &Request) -> Result<(usize, Vec<Move>)> {
    let xs = c.state.choices(req)?;
    let sem = space.map(|s| {
        s.signals(
            &c.state,
            req.context.as_ref().map_or("", |v| v.focus.as_str()),
            &req.paths,
            false,
        )
    });
    let kind = usize::from(!route(req));
    let head = if kind == 0 {
        &c.model.route
    } else {
        &c.model.action
    };
    Ok((
        kind,
        xs.iter()
            .enumerate()
            .map(|(i, x)| row(x, sem.as_ref().map_or([0.; 12], |r| r[i]), head.score(x)))
            .collect(),
    ))
}
fn facts(c: &Controller<'_>, space: Option<&Space>, req: &FactRequest) -> Result<Vec<Move>> {
    ensure!((1..=16).contains(&req.facts.len()), "bad review size");
    let sem = space.map(|s| s.signals(&c.state, &req.focus, &req.facts, true));
    (0..req.facts.len())
        .map(|i| {
            let x = c.state.fact(req, i)?;
            Ok(row(
                &x,
                sem.as_ref().map_or([0.; 12], |r| r[i]),
                c.model.fact.score(&x),
            ))
        })
        .collect()
}

#[derive(Default)]
pub struct Corpus {
    pairs: Vec<(usize, Move, Move, Vec<Hidden>)>,
    values: Vec<(usize, Move, f32)>,
    votes: Vec<(Move, f32)>,
}
/// Supervision is limited to training questions. Store features only, never RDF or text.
pub struct Outcome<'a> {
    pub input: &'a Request,
    pub history: Vec<(&'a Request, usize)>,
    /// Choice (None for delegation), endpoint F1, physical-work proxy in [0,1].
    pub observed: Vec<(Option<usize>, f32, f32)>,
    pub imitate: Vec<usize>,
}
impl Corpus {
    pub fn push(&mut self, c: &Controller<'_>, space: &Space, o: Outcome<'_>) -> Result<()> {
        ensure!(
            space.compatible(c) && o.history.len() <= 16,
            "invalid history"
        );
        let (kind, rows) = menu(c, Some(space), o.input)?;
        let n = rows.len() - 1;
        let prefix = o
            .history
            .into_iter()
            .map(|(req, i)| {
                let v = c.state.choices(req)?;
                Ok(hidden(v.get(i).context("bad prefix")?))
            })
            .collect::<Result<Vec<_>>>()?;
        for &(a, f, cost) in &o.observed {
            ensure!(
                a.is_none_or(|i| i < n) && (0.0..=1.).contains(&f) && (0.0..=1.).contains(&cost),
                "invalid outcome"
            );
            self.values
                .push((kind, rows[a.unwrap_or(n)], f - 0.05 * cost));
        }
        for &(a, f, _) in &o.observed {
            for &(b, g, _) in &o.observed {
                if f > g {
                    self.pairs.push((
                        kind,
                        rows[a.unwrap_or(n)],
                        rows[b.unwrap_or(n)],
                        prefix.clone(),
                    ));
                }
            }
        }
        for &a in &o.imitate {
            ensure!(a < n, "bad teacher");
            for (i, &other) in rows.iter().enumerate() {
                if !o.imitate.contains(&i) {
                    self.pairs.push((kind, rows[a], other, prefix.clone()));
                }
            }
        }
        Ok(())
    }
    pub fn vote(
        &mut self,
        c: &Controller<'_>,
        space: &Space,
        req: &FactRequest,
        i: usize,
        keep: bool,
    ) -> Result<()> {
        ensure!(space.compatible(c), "incompatible encoder");
        self.votes.push((
            *facts(c, Some(space), req)?.get(i).context("vote")?,
            f32::from(keep),
        ));
        Ok(())
    }
    pub fn counts(&self) -> [usize; 4] {
        [
            self.pairs.len(),
            self.pairs.iter().filter(|p| !p.3.is_empty()).count(),
            self.values.len(),
            self.votes.len(),
        ]
    }
    pub fn fit(mut self, seed: u64, base: String) -> Result<Learned> {
        ensure!(
            !self.votes.is_empty() && self.counts()[1] > 0 && !self.values.is_empty(),
            "insufficient training walks"
        );
        let mut rng = StdRng::seed_from_u64(seed);
        let mut model = Learned {
            version: "s3graph-walk-1".into(),
            mode: Mode::All,
            base,
            neighborhood: [[0.; 12]; 3],
            memory: Gru::init(&mut rng),
            critic: std::array::from_fn(|_| Head {
                weights: std::array::from_fn(|_| {
                    std::array::from_fn(|_| rng.random_range(-0.2..0.2))
                }),
                bias: [0.; HIDDEN],
                out: [0.; HIDDEN],
                offset: 0.,
            }),
            actor: [[0.; 32]; 3],
        };
        for epoch in 0..12 {
            let rate = 0.035 / (1. + 0.18 * epoch as f32);
            self.pairs.shuffle(&mut rng);
            for (kind, a, b, prefix) in &self.pairs {
                let w = &mut model.neighborhood[*kind];
                let delta: Signal = std::array::from_fn(|j| a.semantic[j] - b.semantic[j]);
                let gain = rate * sigmoid(-dot(w, &delta));
                update(w, &delta, gain);
                model
                    .memory
                    .learn(prefix, std::array::from_fn(|i| a.path[i] - b.path[i]), rate);
            }
            self.votes.shuffle(&mut rng);
            for (m, y) in &self.votes {
                let w = &mut model.neighborhood[2];
                let gain = rate * (*y - sigmoid(m.logit + dot(w, &m.semantic)));
                update(w, &m.semantic, gain);
            }
            self.values.shuffle(&mut rng);
            for (k, m, y) in &self.values {
                let w = &mut model.critic[*k];
                let x = basic(m);
                let h = w.hidden(&x);
                let gain = 0.2 * rate * (*y - dot(&h, &w.out) - w.offset).clamp(-1., 1.);
                w.offset += gain;
                for (i, u) in h.iter().enumerate() {
                    let g = gain * w.out[i] * (1. - u * u);
                    update(&mut w.weights[i], &x, g);
                    w.bias[i] += g;
                    w.out[i] += gain * u;
                }
            }
        }
        Ok(model)
    }
}
fn basic(m: &Move) -> Features {
    let mut v = m.features;
    v[24..].fill(0.);
    v
}
fn update(w: &mut [f32], x: &[f32], scale: f32) {
    for (v, u) in w.iter_mut().zip(x) {
        *v = (*v * 0.99997 + scale * u).clamp(-5., 5.);
    }
}

#[derive(Default, Clone)]
pub struct Gradient([[f32; 32]; 3]);
struct Session {
    hidden: Hidden,
    sample: Option<StdRng>,
    gradient: Gradient,
    counts: [usize; 6],
}
pub struct Agent<'a> {
    base: Controller<'a>,
    model: &'a Learned,
    space: Option<&'a Space>,
    session: Mutex<Session>,
}
impl Learned {
    pub fn variant(&self, mode: Mode) -> Self {
        Self {
            mode,
            ..self.clone()
        }
    }
    pub fn save(&self, w: impl Write) -> Result<()> {
        Ok(serde_json::to_writer(w, self)?)
    }
    pub fn load(r: impl Read, base: &str) -> Result<Self> {
        let mut bytes = Vec::new();
        r.take(262145).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 262144, "oversized extension");
        let m: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            m.version == "s3graph-walk-1"
                && m.base == base
                && m.memory.valid()
                && m.critic.iter().all(Head::valid)
                && m.neighborhood
                    .iter()
                    .flatten()
                    .chain(m.actor.iter().flatten())
                    .all(|x| x.is_finite() && x.abs() <= 6.),
            "invalid extension or base model"
        );
        Ok(m)
    }
    pub fn bind<'a>(
        &'a self,
        c: Controller<'a>,
        space: Option<&'a Space>,
        seed: Option<u64>,
    ) -> Result<Agent<'a>> {
        ensure!(
            !self.mode.context() || space.is_some_and(|s| s.compatible(&c)),
            "missing context or incompatible model"
        );
        Ok(Agent {
            base: c,
            model: self,
            space: if self.mode.context() { space } else { None },
            session: Mutex::new(Session {
                hidden: [0.; 8],
                sample: seed.map(StdRng::seed_from_u64),
                gradient: Gradient::default(),
                counts: [0; 6],
            }),
        })
    }
    /// One on-policy REINFORCE update. Every sample uses a leave-one-out
    /// baseline computed from other executions of this training question.
    pub fn reinforce(&mut self, batch: &[(Gradient, f32)]) -> Result<()> {
        ensure!(
            self.mode.online()
                && batch.len() >= 2
                && batch.iter().all(|x| x.1.is_finite() && x.1.abs() <= 1.),
            "invalid reward batch"
        );
        let mean = batch.iter().map(|x| x.1).sum::<f32>() / batch.len() as f32;
        for (k, w) in self.actor.iter_mut().enumerate() {
            for (j, v) in w.iter_mut().enumerate() {
                let d = batch
                    .iter()
                    .map(|(g, r)| (r - mean) * g.0[k][j])
                    .sum::<f32>()
                    / (batch.len() - 1) as f32;
                *v = (*v + 0.16 * d.clamp(-1., 1.)).clamp(-3., 3.);
            }
        }
        Ok(())
    }
}
impl Agent<'_> {
    fn state(&self) -> Result<std::sync::MutexGuard<'_, Session>> {
        self.session
            .lock()
            .map_err(|_| anyhow::anyhow!("agent lock poisoned"))
    }
    pub fn gradient(&self) -> Result<Gradient> {
        Ok(self.state()?.gradient.clone())
    }
    pub fn counters(&self) -> Result<[usize; 6]> {
        Ok(self.state()?.counts)
    }
    fn scores(&self, session: &mut Session, kind: usize, rows: &[Move]) -> Vec<f32> {
        let model = self.model;
        let mode = model.mode;
        session.counts[0] += 1;
        if mode.context() {
            session.counts[1] += 1;
            session.counts[5] += rows
                .iter()
                .filter(|r| r.semantic[10] + r.semantic[11] > 0.)
                .count();
        }
        if mode.memory() && session.hidden != [0.; 8] {
            session.counts[2] += 1;
        }
        if mode.value() && kind < 2 {
            session.counts[3] += 1;
        }
        if mode.online() {
            session.counts[4] += 1;
        }
        rows.iter()
            .map(|m| {
                let mut logit = m.logit;
                if mode.context() {
                    logit += dot(&model.neighborhood[kind], &m.semantic);
                }
                if mode.memory() && kind < 2 {
                    logit += model.memory.score(&session.hidden, &m.path);
                }
                if mode.value() && kind < 2 {
                    // Compare estimated afterstate returns for the alternatives
                    // still available at the cursor, including back and delegation.
                    logit += 2. * model.critic[kind].score(&basic(m)).clamp(-0.05, 1.);
                }
                if mode.online() {
                    logit += dot(&model.actor[kind], &m.features);
                }
                logit
            })
            .collect()
    }
}
const TEMPERATURE: f32 = 1.5;
impl DecisionModel for Agent<'_> {
    fn cursor_memory(&self) -> Result<crate::policy::steering::neural::Memory<'_>> {
        Ok(crate::policy::steering::neural::Memory {
            hidden: self.state()?.hidden,
            space: self.space,
        })
    }
    fn decide(&self, r: &Request, remaining: Duration) -> Result<Decision> {
        ensure!(!remaining.is_zero(), "exhausted budget");
        let (kind, rows) = menu(&self.base, self.space, r)?;
        let mut s = self.state()?;
        let logits = self.scores(&mut s, kind, &rows);
        let temp = if s.sample.is_some() { TEMPERATURE } else { 1. };
        let peak = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let mut p: Vec<_> = logits
            .iter()
            .map(|v| f64::from((v - peak) / temp).exp())
            .collect();
        let denom = p.iter().sum::<f64>();
        p.iter_mut().for_each(|v| *v /= denom);
        let selected = if let Some(rng) = s.sample.as_mut() {
            let mut r = rng.random::<f64>();
            let i = p
                .iter()
                .position(|v| {
                    r -= v;
                    r <= 0.
                })
                .unwrap_or(p.len() - 1);
            for (j, m) in rows.iter().enumerate() {
                for (g, x) in s.gradient.0[kind].iter_mut().zip(m.features) {
                    *g += x * (f32::from(i == j) - p[j] as f32) / temp;
                }
            }
            p.fill(0.);
            p[i] = 1.;
            i
        } else {
            let i = p
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap()
                .0;
            if p.iter().filter(|&&v| v == p[i]).count() == 1 {
                i
            } else {
                rows.len() - 1
            }
        };
        if self.model.mode.memory() {
            s.hidden = self.model.memory.next(s.hidden, rows[selected].path);
        }
        let abstain = p.pop().unwrap();
        let d = Decision::Choice {
            probabilities: p,
            abstain,
        };
        d.validate(r)?;
        Ok(d)
    }
}
impl FactModel for Agent<'_> {
    fn score(&self, r: &FactRequest, remaining: Duration) -> Result<Vec<f64>> {
        ensure!(!remaining.is_zero(), "exhausted budget");
        let rows = facts(&self.base, self.space, r)?;
        let mut s = self.state()?;
        let logits = self.scores(&mut s, 2, &rows);
        let p: Vec<f64> = rows
            .iter()
            .zip(logits)
            .map(|(m, v)| {
                if let Some(rng) = s.sample.as_mut() {
                    let prob = sigmoid(v / TEMPERATURE);
                    let y = f32::from(rng.random::<f32>() < prob);
                    for (g, x) in s.gradient.0[2].iter_mut().zip(m.features) {
                        *g += x * (y - prob) / TEMPERATURE;
                    }
                    f64::from(y)
                } else {
                    f64::from(sigmoid(v))
                }
            })
            .collect();
        r.validate(&p)?;
        Ok(p)
    }
}
