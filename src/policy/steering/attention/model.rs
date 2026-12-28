//! Native evaluation of S3ATTN01. Only the fixed, checked parameter layout is
//! accepted. There is no model interpreter or executable serialization.
use super::*;
use sha2::{Digest, Sha256};

const D: usize = 256;
const H: usize = 128;
const HEAD: usize = 32;
const DEPTH: usize = 4;
const PARAMETERS: usize = 2_400_385;
const MAX_FILE: usize = 15 + 4096 + PARAMETERS * 4 + 32;

fn dot_row(x: &[f32], y: &[f32]) -> f32 {
    debug_assert_eq!(x.len(), y.len());
    debug_assert!(x.len().is_multiple_of(16));
    let mut acc = [0f32; 16];
    for (a, b) in x.chunks_exact(16).zip(y.chunks_exact(16)) {
        for j in 0..16 {
            acc[j] += a[j] * b[j];
        }
    }
    acc.iter().sum()
}

struct Weights<'a>(&'a [u8]);
impl Weights<'_> {
    fn take(&mut self, n: usize) -> Result<Vec<f32>> {
        let (data, tail) = self.0.split_at_checked(4 * n).context("truncated tensor")?;
        self.0 = tail;
        let values: Vec<_> = data
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        ensure!(
            values.iter().all(|v| v.abs() <= 100.),
            "invalid model parameter"
        );
        Ok(values)
    }
    fn linear(&mut self, input: usize, output: usize, bias: bool) -> Result<Linear> {
        Ok(Linear {
            weights: self.take(input * output)?,
            bias: if bias {
                self.take(output)?
            } else {
                vec![0.; output]
            },
        })
    }
    fn norm(&mut self) -> Result<Norm> {
        Ok(Norm {
            scale: self.take(D)?,
            bias: self.take(D)?,
        })
    }
    fn block(&mut self) -> Result<Block> {
        Ok(Block {
            norm1: self.norm()?,
            qkv: self.linear(D, 3 * D, true)?,
            out: self.linear(D, D, true)?,
            norm2: self.norm()?,
            up: self.linear(D, 2 * D, true)?,
            down: self.linear(2 * D, D, true)?,
        })
    }
}

struct Linear {
    weights: Vec<f32>,
    bias: Vec<f32>,
}
impl Linear {
    fn apply(&self, x: &[f32]) -> Vec<f32> {
        self.weights
            .chunks_exact(x.len())
            .zip(&self.bias)
            .map(|(w, b)| dot_row(w, x) + b)
            .collect()
    }
}
struct Norm {
    scale: Vec<f32>,
    bias: Vec<f32>,
}
impl Norm {
    fn apply(&self, x: &[f32]) -> [f32; D] {
        let mean = x.iter().sum::<f32>() / D as f32;
        let var = x.iter().map(|a| (a - mean) * (a - mean)).sum::<f32>() / D as f32;
        let inv = (var + 1e-5).sqrt().recip();
        std::array::from_fn(|i| (x[i] - mean) * inv * self.scale[i] + self.bias[i])
    }
}
struct Block {
    norm1: Norm,
    qkv: Linear,
    out: Linear,
    norm2: Norm,
    up: Linear,
    down: Linear,
}
impl Block {
    fn apply(&self, x: &mut [Vec<f32>]) {
        let qkv: Vec<_> = x
            .iter()
            .map(|row| self.qkv.apply(&self.norm1.apply(row)))
            .collect();
        let mut weights = [0.; MAX_TOKENS];
        let w = &mut weights[..x.len()];
        for (q, row) in qkv.iter().zip(x) {
            let mut attended = [0.; D];
            for (head, a) in attended.chunks_exact_mut(HEAD).enumerate() {
                let start = head * HEAD;
                let q = &q[start..start + HEAD];
                for (v, k) in w.iter_mut().zip(&qkv) {
                    *v = dot_row(q, &k[D + start..D + start + HEAD]) / (HEAD as f32).sqrt();
                }
                let max = w.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                for v in w.iter_mut() {
                    *v = (*v - max).exp();
                }
                let denom = w.iter().sum::<f32>();
                for (&v, k) in w.iter().zip(&qkv) {
                    let p = v / denom;
                    for (b, c) in a.iter_mut().zip(&k[2 * D + start..2 * D + start + HEAD]) {
                        *b += p * c;
                    }
                }
            }
            for (v, o) in row.iter_mut().zip(self.out.apply(&attended)) {
                *v += o;
            }
            let mut hidden = self.up.apply(&self.norm2.apply(row));
            for h in &mut hidden {
                *h = h.max(0.);
            }
            for (v, o) in row.iter_mut().zip(self.down.apply(&hidden)) {
                *v += o;
            }
        }
    }
}

/// One frozen action network. The other action never shares these weights.
pub struct Transformer {
    encoder: String,
    action: Action,
    margin: f32,
    project: Linear,
    recur: Linear,
    history: Linear,
    blocks: Vec<Block>,
    norm: Norm,
    score: Linear,
}
impl Transformer {
    pub fn load(input: impl Read) -> Result<Self> {
        let mut b = Vec::new();
        input.take((MAX_FILE + 1) as u64).read_to_end(&mut b)?;
        ensure!(
            (48..=MAX_FILE).contains(&b.len()) && &b[..8] == b"S3ATTN01",
            "invalid transformer header"
        );
        let action = match b[8] {
            0 => Action::Verify,
            5 => Action::Follow,
            _ => anyhow::bail!("unsupported action"),
        };
        let n = u16::from_le_bytes(b[9..11].try_into().unwrap()) as usize;
        let margin = f32::from_le_bytes(b[11..15].try_into().unwrap());
        ensure!(
            n > 0 && (0.0..=2.).contains(&margin) && b.len() == 15 + n + 4 * PARAMETERS + 32,
            "invalid transformer length or margin"
        );
        let (body, digest) = b.split_at(b.len() - 32);
        ensure!(
            &Sha256::digest(body)[..] == digest,
            "transformer checksum mismatch"
        );
        let encoder = std::str::from_utf8(&body[15..15 + n])?.to_owned();
        let mut w = Weights(&body[15 + n..]);
        let net = Self {
            encoder,
            action,
            margin,
            project: w.linear(WIDTH_IN, D, true)?,
            recur: w.linear(D + H, H, true)?,
            history: w.linear(H, D, false)?,
            blocks: (0..DEPTH).map(|_| w.block()).collect::<Result<_>>()?,
            norm: w.norm()?,
            score: w.linear(D, 1, true)?,
        };
        ensure!(w.0.is_empty(), "unused weights");
        Ok(net)
    }
    pub fn action(&self) -> Action {
        self.action
    }
    fn scores(&self, s: &Scene) -> Result<Vec<f32>> {
        let mut state = vec![0.; H];
        let mut rows = Vec::with_capacity(s.tokens.len() - s.history);
        for (i, t) in s.tokens.iter().enumerate() {
            let mut input = [0.; WIDTH_IN];
            input.copy_from_slice(&t.0);
            for a in &mut input[..DIM] {
                *a *= 8.;
            }
            let mut x = self.project.apply(&input);
            if i < s.history {
                x.extend_from_slice(&state);
                state = self.recur.apply(&x);
                for a in &mut state {
                    *a = a.tanh();
                }
            } else {
                if i == s.history {
                    for (a, b) in x.iter_mut().zip(self.history.apply(&state)) {
                        *a += b;
                    }
                }
                rows.push(x);
            }
        }
        for block in &self.blocks {
            block.apply(&mut rows);
        }
        let logits: Vec<_> = rows[rows.len() - s.moves..]
            .iter()
            .map(|row| self.score.apply(&self.norm.apply(row))[0])
            .collect();
        ensure!(
            logits.iter().all(|x| x.is_finite()),
            "invalid transformer output"
        );
        Ok(logits)
    }
}

/// Attach either network or both. A nonpositive advantage delegates to the planner.
pub struct Controller(Vec<Transformer>);
impl Controller {
    pub fn new(mut nets: Vec<Transformer>) -> Result<Self> {
        ensure!(
            (1..=2).contains(&nets.len()),
            "expected one or two transformers"
        );
        nets.sort_by_key(|m| m.action as usize);
        if let [a, b] = nets.as_slice() {
            ensure!(
                a.action != b.action && a.encoder == b.encoder,
                "duplicate action or different encoders"
            );
        }
        Ok(Self(nets))
    }
}
impl Driver for Controller {
    fn uses_attention(&self) -> bool {
        true
    }
    fn compatible(&self, q: &Question<'_>) -> bool {
        self.0[0].encoder == q.ranker.policy.model && q.centered.len() == DIM
    }
    fn choose(&self, _: &[OptionValue]) -> Option<usize> {
        None
    }
    fn choose_scene(&self, moves: &[OptionValue], scene: &Scene) -> Result<Option<usize>> {
        ensure!(moves.len() == scene.moves, "menu mismatch");
        let mut best = 0.;
        let mut selected = None;
        for model in &self.0 {
            if model.margin >= 2. || !moves.iter().any(|m| m.action == model.action) {
                continue;
            }
            for (i, (score, m)) in model.scores(scene)?.into_iter().zip(moves).enumerate() {
                let gain = score.clamp(-2., 2.) - model.margin;
                if model.action == m.action && gain > best {
                    best = gain;
                    selected = Some(i);
                }
            }
        }
        Ok(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_header_and_menus() {
        assert!(Controller::new(Vec::new()).is_err());
        assert!(Transformer::load(&b"S3ATTN01"[..]).is_err());
        let mut header = [0u8; 48];
        header[..8].copy_from_slice(b"S3ATTN01");
        for action in [0, 5, 6] {
            header[8] = action;
            assert!(Transformer::load(&header[..]).is_err());
        }
    }
    #[test]
    fn independent_heads_mask_ineligible_actions_and_defer() -> Result<()> {
        fn fixed(action: Action, score: f32, margin: f32) -> Result<Transformer> {
            let mut data = b"S3ATTN01".to_vec();
            data.push(action as u8);
            data.extend(1u16.to_le_bytes());
            data.extend(margin.to_le_bytes());
            data.push(b'x');
            data.resize(data.len() + 4 * (PARAMETERS - 1), 0);
            data.extend(score.to_le_bytes());
            data.extend(Sha256::digest(&data));
            Transformer::load(&data[..])
        }
        let scene = Scene {
            history: 0,
            moves: 3,
            tokens: vec![Token(vec![0.; WIDTH_IN]); 5],
        };
        let moves = [Action::Stop, Action::Verify, Action::Follow].map(|action| OptionValue {
            action,
            features: [0.; 24],
        });
        let mut policy = Controller::new(vec![
            fixed(Action::Follow, 0.5, 0.1)?,
            fixed(Action::Verify, 0.3, 0.)?,
        ])?;
        assert_eq!(policy.choose_scene(&moves, &scene)?, Some(2));
        policy.0[1].margin = 2.;
        assert_eq!(policy.choose_scene(&moves, &scene)?, Some(1));
        policy.0[0].margin = 0.3;
        assert_eq!(policy.choose_scene(&moves, &scene)?, None);
        assert!(policy.choose_scene(&moves[..2], &scene).is_err());
        policy.0[1].action = Action::Verify;
        assert!(Controller::new(policy.0).is_err());
        Ok(())
    }
    #[derive(Deserialize)]
    struct Fixture {
        action: String,
        history: usize,
        tokens: Vec<Vec<f32>>,
        moves: usize,
        scores: Vec<f32>,
    }
    #[test]
    #[ignore = "set S3GRAPH_ATTENTION_FIXTURE to the offline trainer smoke directory"]
    fn matches_pytorch() -> Result<()> {
        let dir = std::path::PathBuf::from(std::env::var("S3GRAPH_ATTENTION_FIXTURE")?);
        let fixtures: Vec<Fixture> =
            serde_json::from_slice(&std::fs::read(dir.join("parity.json"))?)?;
        assert_eq!(fixtures.len(), 2);
        let mut models = vec![];
        for f in fixtures {
            assert!(matches!(f.action.as_str(), "follow" | "verify"));
            let mut bytes = std::fs::read(dir.join(format!("{}.s3att", f.action)))?;
            let model = Transformer::load(&bytes[..])?;
            assert_eq!(format!("{:?}", model.action).to_lowercase(), f.action);
            bytes[200] ^= 1;
            assert!(Transformer::load(&bytes[..]).is_err());
            let scene = Scene {
                tokens: f.tokens.into_iter().map(Token).collect(),
                history: f.history,
                moves: f.moves,
            };
            let scores = model.scores(&scene)?;
            assert_eq!(scores.len(), f.scores.len());
            let max = scores
                .iter()
                .zip(f.scores)
                .map(|(a, b)| (a - b).abs())
                .fold(0., f32::max);
            eprintln!(
                "{} history {} moves {} max error {max}",
                f.action, f.history, f.moves
            );
            assert!(max < 2e-4);
            models.push(model);
        }
        Controller::new(models)?;
        Ok(())
    }
}
