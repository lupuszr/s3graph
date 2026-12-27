//! In-process decision policy. No additional encoder calls or per-instance vectors.
use super::{Question, Ranker, Relation, dot, tokens};
use crate::zipper::decision::{
    Decision, DecisionModel, FactModel, FactRequest, Observation, Request,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{Read, Write},
    time::Duration,
};
mod fit;
pub use fit::{Report, Training};
const VERSION: &str = "s3graph-transition-1";
const WIDTH: usize = 32;
const HIDDEN: usize = 24;
type Features = [f32; WIDTH];

#[derive(Serialize, Deserialize, Clone)]
struct Head {
    weights: [Features; HIDDEN],
    bias: [f32; HIDDEN],
    out: [f32; HIDDEN],
    offset: f32,
}
impl Head {
    fn hidden(&self, x: &Features) -> [f32; HIDDEN] {
        std::array::from_fn(|i| (self.bias[i] + dot(&self.weights[i], x)).tanh())
    }
    fn score(&self, x: &Features) -> f32 {
        dot(&self.out, &self.hidden(x)) + self.offset
    }
    fn valid(&self) -> bool {
        self.weights
            .iter()
            .flatten()
            .chain(&self.bias)
            .chain(&self.out)
            .chain([&self.offset])
            .all(|v| v.is_finite() && v.abs() <= 100.)
    }
}

/// Shared scorers for variable menus, including abstention, and independent fact votes.
#[derive(Serialize, Deserialize)]
pub struct Model {
    format: String,
    encoder: String,
    dimensions: usize,
    route: Head,
    action: Head,
    fact: Head,
}
impl Model {
    pub fn save(&self, w: impl Write) -> Result<()> {
        Ok(serde_json::to_writer(w, self)?)
    }
    pub fn load(r: impl Read) -> Result<Self> {
        let mut bytes = Vec::new();
        r.take(1048577).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 1048576, "oversized transition model");
        let m: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            m.format == VERSION
                && !m.encoder.is_empty()
                && m.dimensions > 0
                && [&m.route, &m.action, &m.fact].into_iter().all(Head::valid),
            "invalid transition model"
        );
        Ok(m)
    }
    pub fn parameters(&self) -> usize {
        3 * (HIDDEN * (WIDTH + 2) + 1)
    }
    pub fn bind<'a>(&'a self, state: State<'a>) -> Result<Controller<'a>> {
        let v = &state.index.ranker.vocab;
        ensure!(
            self.encoder == v.model && self.dimensions == v.dimensions,
            "incompatible encoder"
        );
        Ok(Controller { model: self, state })
    }
}

/// Borrow the existing predicate vectors. Ambiguous or unknown labels get no cosine.
pub struct Index<'a> {
    ranker: &'a Ranker,
    labels: HashMap<String, Option<&'a Relation>>,
}
impl<'a> Index<'a> {
    pub fn new(ranker: &'a Ranker) -> Self {
        let mut labels = HashMap::new();
        for v in ranker.vocab.entries.values() {
            let e = labels.entry(v.words.join(" ")).or_insert(Some(v));
            if e.is_some_and(|old| old.vector != v.vector) {
                *e = None;
            }
        }
        Self { ranker, labels }
    }
    pub fn state<'b>(&'b self, q: &'b Question<'_>) -> Result<State<'b>> {
        ensure!(std::ptr::eq(self.ranker, q.ranker), "foreign ranker");
        Ok(State {
            index: self,
            text: &q.text,
            words: &q.words,
            vector: &q.vector,
            centered: &q.centered,
        })
    }
}
/// One question bound to its immutable embedding and vocabulary.
pub struct State<'a> {
    index: &'a Index<'a>,
    text: &'a str,
    words: &'a [String],
    vector: &'a [f32],
    centered: &'a [f32],
}
fn fraction(n: usize, d: usize) -> f32 {
    n.min(d) as f32 / d.max(1) as f32
}
fn overlap(a: &[String], b: &[String]) -> f32 {
    fraction(a.iter().filter(|w| b.contains(w)).count(), a.len())
}

// Read the zipper's action labels only. Never infer grammar from question text.
fn edge(path: &str) -> Option<(&str, bool)> {
    let line = path.split(" (example ").next()?;
    let (left, rest) = line.rsplit_once("-[")?;
    Some((rest.split_once("]-")?.0, left.ends_with('<')))
}
fn route(req: &Request) -> bool {
    req.paths
        .iter()
        .any(|p| p == "Inspect outgoing relations of the focus")
}
fn action(p: &str) -> usize {
    match p {
        "" => 0,
        "Inspect outgoing relations of the focus" | "Inspect incoming relations of the focus" => 1,
        _ if p.starts_with("Inspect ontology ") => 2,
        _ if p.starts_with("Inspect ") => 3,
        _ if p.starts_with("Follow ") => 4,
        _ if p.starts_with("Explore ") => 5,
        _ if p.starts_with("Back ") => 6,
        _ if p.starts_with("Finish ") => 7,
        _ if p.starts_with("Discard ") => 8,
        _ => 9,
    }
}
impl State<'_> {
    fn features(
        &self,
        ctx: Option<&Observation>,
        focus: &str,
        p: &str,
        rel: Option<(&str, bool)>,
    ) -> Features {
        let mut x = [0.; WIDTH];
        x[action(p)] = 1.;
        x[10] = fraction(self.words.len(), 24);
        x[11] = overlap(&tokens(focus), self.words);
        x[12] = overlap(&tokens(p), self.words);
        if let Some(c) = ctx {
            x[13] = fraction(c.route.len(), 4);
            x[14] = fraction(c.probes_left, 64);
            x[15] = fraction(c.turns_left, 4);
            x[16] = fraction(c.inspected.len(), 4);
            x[17] = fraction(c.tools.as_ref().map_or(0, |t| t.evidence.len()), 4);
            x[18] = fraction(c.tools.as_ref().map_or(0, |t| t.schema.len()), 4);
        }
        x[19] = u8::from(p == "Inspect incoming relations of the focus") as f32;
        if let Some((label, inverse)) = rel {
            x[19] = u8::from(inverse) as f32;
            x[20] = 1.;
            let words = tokens(label);
            x[21] = fraction(words.len(), 8);
            x[22] = overlap(&words, self.words);
            x[23] = overlap(self.words, &words);
            if let Some(Some(v)) = self.index.labels.get(&words.join(" ")) {
                x[24] = 1.;
                x[25] = dot(self.vector, &v.vector);
                x[26] = dot(self.centered, &v.centered);
            }
            if let Some(c) = ctx {
                x[27] = u8::from(
                    c.route
                        .iter()
                        .any(|s| edge(s).is_some_and(|(n, _)| n == label)),
                ) as f32;
                x[28] = u8::from(c.inspected.iter().any(|s| s.contains(label))) as f32;
                x[29] = u8::from(c.recent.iter().rev().take(2).any(|s| s.contains(label))) as f32;
            }
        }
        x
    }
    fn choices(&self, req: &Request) -> Result<Vec<Features>> {
        ensure!(
            req.question == self.text
                && req.check.is_none()
                && (2..=12).contains(&req.paths.len())
                && req.paths.iter().all(|p| !p.is_empty() && p.len() <= 2048),
            "invalid transition menu"
        );
        let ctx = req.context.as_ref();
        let focus = ctx.map_or("", |c| c.focus.as_str());
        let mut opts: Vec<_> = req
            .paths
            .iter()
            .map(|p| self.features(ctx, focus, p, edge(p)))
            .collect();
        opts.push(self.features(ctx, focus, "", None));
        let best = opts.iter().map(|x| x[26]).fold(0., f32::max);
        let matching = opts.iter().map(|x| x[22]).fold(0., f32::max);
        for x in &mut opts {
            x[30] = x[26] - best;
            x[31] = x[22] - matching;
        }
        Ok(opts)
    }
    fn fact(&self, r: &FactRequest, i: usize) -> Result<Features> {
        ensure!(
            r.question == self.text && (1..=16).contains(&r.facts.len()),
            "invalid fact request"
        );
        let p = r.facts.get(i).context("invalid fact index")?;
        let rel = p
            .split_once(" — ")
            .and_then(|(a, b)| b.split_once(" → ").map(|(label, _)| (label, a != r.focus)));
        let mut x = self.features(r.context.as_ref(), &r.focus, p, rel);
        x[30] = fraction(r.facts.len(), 16);
        x[31] = fraction(p.len(), 256);
        Ok(x)
    }
}
/// Local provider for exploration and review on a single cursor.
pub struct Controller<'a> {
    model: &'a Model,
    state: State<'a>,
}
impl DecisionModel for Controller<'_> {
    fn decide(&self, req: &Request, remaining: Duration) -> Result<Decision> {
        ensure!(!remaining.is_zero(), "expired transition budget");
        let head = if route(req) {
            &self.model.route
        } else {
            &self.model.action
        };
        let mut p: Vec<_> = self
            .state
            .choices(req)?
            .iter()
            .map(|x| f64::from(head.score(x)))
            .collect();
        let peak = p.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        for v in &mut p {
            *v = (*v - peak).exp();
        }
        let total: f64 = p.iter().sum();
        for v in &mut p {
            *v /= total;
        }
        let abstain = p.pop().context("missing abstention")?;
        let d = Decision::Choice {
            probabilities: p,
            abstain,
        };
        d.validate(req)?;
        Ok(d)
    }
}
impl FactModel for Controller<'_> {
    fn score(&self, r: &FactRequest, remaining: Duration) -> Result<Vec<f64>> {
        ensure!(
            !remaining.is_zero() && !r.facts.is_empty(),
            "empty fact batch or budget"
        );
        let scores = (0..r.facts.len())
            .map(|i| {
                let logit = self.model.fact.score(&self.state.fact(r, i)?);
                Ok(1. / (1. + (-f64::from(logit)).exp()))
            })
            .collect::<Result<Vec<_>>>()?;
        r.validate(&scores)?;
        Ok(scores)
    }
}

#[cfg(test)]
mod tests;

mod gru;
pub mod learning;
pub mod neighborhood;
