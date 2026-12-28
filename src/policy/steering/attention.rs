//! Full-width observations shared by the offline exporter and CPU driver.
//! No RDF reads or model calls are made to fill missing vectors.
use super::*;
use neural::Memory;
pub const DIM: usize = 768;
pub const WIDTH_IN: usize = DIM + 48;
pub const MAX_TOKENS: usize = 48;
pub const MAX_MOVES: usize = 16;
pub const HISTORY: usize = 12;

#[derive(Clone, Copy)]
pub(crate) enum Role {
    Question,
    Focus,
    Neighbor,
    Path,
    Answer,
    Candidate,
    Previous,
}

#[derive(Clone, PartialEq)]
pub(crate) struct Token(Vec<f32>);

impl Token {
    pub(crate) fn edge(
        q: &Question<'_>,
        memory: Memory<'_>,
        role: Role,
        p: Option<&NamedNode>,
        inverse: bool,
        endpoint: &str,
    ) -> Self {
        let mut v = vec![0.; WIDTH_IN];
        let mut add = |idx: usize, source: Option<&[f32]>| {
            if let Some(x) = source {
                v[DIM + 44 + idx] = 1.;
                for (a, b) in v[..DIM].iter_mut().zip(x) {
                    *a += b
                }
            }
        };
        if let Some(p) = p {
            add(
                0,
                q.ranker.vocab.entries.get(p).map(|r| r.centered.as_slice()),
            );
            add(
                1,
                memory
                    .space
                    .and_then(|s| s.endpoint_class(&Vocabulary::predicate_text(p), inverse)),
            );
        }
        add(2, memory.space.and_then(|s| s.name_vector(endpoint)));
        let norm = v[..DIM].iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
        for a in &mut v[..DIM] {
            *a /= norm
        }
        v[DIM + 24 + role as usize] = 1.;
        v[DIM + 37] = f32::from(inverse);
        Self(v)
    }
    pub(crate) fn candidate(mut self, m: &OptionValue) -> Self {
        for (x, &y) in self.0[DIM..].iter_mut().zip(&m.features) {
            *x = y as f32
        }
        self.0[DIM + 31 + m.action as usize] = 1.;
        self
    }
}

#[derive(Clone, PartialEq)]
pub struct Scene {
    tokens: Vec<Token>,
    history: usize,
    moves: usize,
}

impl Scene {
    pub(crate) fn build(
        q: &Question<'_>,
        history: &[Token],
        focus: Token,
        context: Vec<Token>,
        candidates: Vec<Token>,
        usage: [f32; 4],
    ) -> Result<Self> {
        ensure!(
            q.centered.len() == DIM
                && history.len() < HISTORY
                && !candidates.is_empty()
                && candidates.len() <= MAX_MOVES,
            "invalid attention scene"
        );
        let mut tokens = history.to_vec();
        let mut question = vec![0.; WIDTH_IN];
        question[..DIM].copy_from_slice(&q.centered);
        question[DIM + 24 + Role::Question as usize] = 1.;
        question[DIM + 40..DIM + 44].copy_from_slice(&usage);
        tokens.push(Token(question));
        tokens.push(focus);
        let limit = MAX_TOKENS - tokens.len() - candidates.len();
        for (i, mut t) in context.into_iter().take(limit).enumerate() {
            t.0[DIM + 38] = i as f32 / MAX_TOKENS as f32;
            tokens.push(t);
        }
        let moves = candidates.len();
        tokens.extend(candidates);
        let result = Self {
            tokens,
            history: history.len(),
            moves,
        };
        ensure!(
            result.values().all(f32::is_finite),
            "non-finite attention input"
        );
        Ok(result)
    }
    pub(crate) fn event(&self, chosen: Option<usize>) -> Token {
        let index = chosen.map_or(self.history + 1, |slot| {
            self.tokens.len() - self.moves + slot
        });
        let mut t = self.tokens[index].clone();
        t.0[DIM + 24..DIM + 31].fill(0.);
        t.0[DIM + 24 + Role::Previous as usize] = 1.;
        t.0[DIM + 39] = self.history as f32 / HISTORY as f32;
        t.0[DIM + 47] = f32::from(chosen.is_none());
        t
    }
    pub fn history_len(&self) -> usize {
        self.history
    }
    pub fn len_tokens(&self) -> usize {
        self.tokens.len()
    }
    pub fn moves(&self) -> usize {
        self.moves
    }
    pub fn values(&self) -> impl Iterator<Item = f32> + '_ {
        self.tokens.iter().flat_map(|t| t.0.iter().copied())
    }
}

mod model;
pub use model::{Controller, Transformer};
