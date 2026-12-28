//! Local, opt-in predicate path ranking. A network can reorder candidates,
//! never provide RDF values, issue queries, or alter the traversal budget.
use crate::tx::projection::{Embedder, iri_words};
use anyhow::{Context, Result, ensure};
use oxrdf::{
    NamedNode,
    vocab::{rdf, rdfs},
};
use serde::{Deserialize, Serialize};
use spargebra::{
    Query, SparqlParser,
    algebra::GraphPattern,
    term::{NamedNodePattern, TermPattern},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    io::{Read, Write},
};

pub mod answer;
mod fit;
pub mod steering;
pub mod transition;
pub use fit::{Demonstration, FitReport};

const WIDTH: usize = 16;
const HIDDEN: usize = 16;
type Features = [f32; WIDTH];

#[derive(Clone, Eq, PartialEq, Debug, Ord, PartialOrd, Hash)]
pub struct Step {
    pub predicate: NamedNode,
    pub inverse: bool,
}

fn triples<'a>(p: &'a GraphPattern, out: &mut Vec<&'a spargebra::term::TriplePattern>) -> bool {
    use GraphPattern::*;
    match p {
        Bgp { patterns } => out.extend(patterns),
        Join { left, right } => return triples(left, out) && triples(right, out),
        Graph { inner, .. }
        | Filter { inner, .. }
        | Extend { inner, .. }
        | Project { inner, .. }
        | Distinct { inner }
        | Reduced { inner }
        | Group { inner, .. }
        | OrderBy { inner, .. }
        | Slice { inner, .. } => return triples(inner, out),
        _ => return false,
    }
    true
}

/// Return only an unambiguous linear path from a constant through variables.
/// Type restrictions stay in the verification query. Never flatten unions.
pub fn predicate_path(query: &Query) -> Option<Vec<Step>> {
    let (Query::Select { pattern, .. } | Query::Ask { pattern, .. }) = query else {
        return None;
    };
    let mut edges = vec![];
    if !triples(pattern, &mut edges) {
        return None;
    }
    edges.retain(
        |t| !matches!(&t.predicate, NamedNodePattern::NamedNode(n) if n.as_ref()==rdf::TYPE),
    );
    if !(1..=4).contains(&edges.len()) {
        return None;
    }
    let mut root = edges
        .iter()
        .flat_map(|t| [&t.subject, &t.object])
        .filter(|t| !matches!(t, TermPattern::Variable(_)));
    let mut at = root.next()?;
    if root.next().is_some() {
        return None;
    }
    let mut path = vec![];
    while !edges.is_empty() {
        let mut matching = edges
            .iter()
            .enumerate()
            .filter(|(_, e)| &e.subject == at || &e.object == at);
        let i = matching.next()?.0;
        if matching.next().is_some() {
            return None;
        }
        let edge = edges.remove(i);
        let NamedNodePattern::NamedNode(n) = &edge.predicate else {
            return None;
        };
        let inverse = &edge.object == at;
        path.push(Step {
            predicate: n.clone(),
            inverse,
        });
        at = if inverse { &edge.subject } else { &edge.object };
    }
    Some(path)
}

fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}
fn unit(mut v: Vec<f32>, d: usize) -> Result<Vec<f32>> {
    ensure!(v.len() == d, "incompatible vector width");
    let n = dot(&v, &v).sqrt();
    ensure!(n.is_finite() && n > 0., "invalid embedding");
    for x in &mut v {
        *x /= n
    }
    Ok(v)
}
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
fn center(v: &[f32], avg: &[f32]) -> Vec<f32> {
    let mut a: Vec<_> = v.iter().zip(avg).map(|(x, y)| x - y).collect();
    let norm = dot(&a, &a).sqrt().max(1e-6);
    for x in &mut a {
        *x /= norm
    }
    a
}
struct Relation {
    words: Vec<String>,
    vector: Vec<f32>,
    centered: Vec<f32>,
}

/// Distinct predicate vectors only. Build offline per vocabulary and model.
pub struct Vocabulary {
    model: String,
    dimensions: usize,
    entries: BTreeMap<NamedNode, Relation>,
}
impl Vocabulary {
    pub fn predicate_text(p: &NamedNode) -> String {
        iri_words(p)
    }
    /// Supply a trusted ontology label or None for the decoded local IRI.
    pub fn build(
        provider: &dyn Embedder,
        labels: BTreeMap<NamedNode, Option<String>>,
    ) -> Result<Self> {
        let dimensions = provider.dimensions();
        ensure!(
            !labels.is_empty() && (1..=65535).contains(&dimensions) && !provider.model().is_empty(),
            "invalid vocabulary"
        );
        let mut entries = BTreeMap::new();
        let inputs: Vec<_> = labels
            .into_iter()
            .map(|(p, s)| {
                let text = s
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| iri_words(&p));
                (p, text)
            })
            .collect();
        for chunk in inputs.chunks(64) {
            let texts: Vec<_> = chunk.iter().map(|(_, t)| t.as_str()).collect();
            let rows = provider.embed(&texts)?;
            ensure!(rows.len() == chunk.len(), "missing predicate embeddings");
            for ((p, s), v) in chunk.iter().zip(rows) {
                entries.insert(
                    p.clone(),
                    Relation {
                        words: tokens(s),
                        vector: unit(v, dimensions)?,
                        centered: vec![],
                    },
                );
            }
        }
        Ok(Self {
            model: provider.model().to_owned(),
            dimensions,
            entries,
        })
    }
    pub fn vector_bytes(&self) -> usize {
        self.entries
            .values()
            .map(|r| (r.centered.len() + r.vector.len()) * size_of::<f32>())
            .sum()
    }
    pub fn attach(mut self, policy: Policy) -> Result<Ranker> {
        ensure!(
            self.model == policy.model && self.dimensions == policy.passages.len(),
            "policy and vocabulary disagree"
        );
        for entry in self.entries.values_mut() {
            entry.centered = center(&entry.vector, &policy.passages)
        }
        Ok(Ranker {
            vocab: self,
            policy,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Network {
    weights: [[f32; WIDTH]; HIDDEN],
    bias: [f32; HIDDEN],
    out: [f32; HIDDEN],
}
impl Network {
    fn hidden(&self, x: &Features) -> [f32; HIDDEN] {
        std::array::from_fn(|i| (dot(&self.weights[i], x) + self.bias[i]).tanh())
    }
    fn score(&self, x: &Features) -> f32 {
        dot(&self.hidden(x), &self.out)
    }
}

/// Two small heads trained separately on complete paths and valid prefixes.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    format: String,
    model: String,
    questions: Vec<f32>,
    passages: Vec<f32>,
    rank: Network,
    navigate: Network,
}
impl Policy {
    pub fn save(&self, w: impl Write) -> Result<()> {
        Ok(serde_json::to_writer(w, self)?)
    }
    pub fn load(r: impl Read) -> Result<Self> {
        let mut bytes = vec![];
        r.take(2_000_001).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 2_000_000, "oversized policy");
        let model: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            model.format == "s3graph-predicate-policy-1"
                && !model.model.is_empty()
                && (1..=65535).contains(&model.questions.len())
                && model.questions.len() == model.passages.len(),
            "invalid policy header"
        );
        for h in [&model.rank, &model.navigate] {
            ensure!(
                h.out
                    .iter()
                    .chain(&h.bias)
                    .chain(h.weights.iter().flatten())
                    .all(|x| x.is_finite() && x.abs() <= 100.),
                "invalid network"
            );
        }
        ensure!(
            model
                .questions
                .iter()
                .chain(&model.passages)
                .all(|x| x.is_finite() && x.abs() <= 1.0001),
            "invalid means"
        );
        Ok(model)
    }
}

/// An immutable model and its matching frozen vocabulary.
pub struct Ranker {
    policy: Policy,
    vocab: Vocabulary,
}
impl Ranker {
    pub fn vector_bytes(&self) -> usize {
        self.vocab.vector_bytes()
    }
    pub fn question<'a>(&'a self, provider: &dyn Embedder, text: &str) -> Result<Question<'a>> {
        ensure!(
            provider.model() == self.policy.model && provider.dimensions() == self.vocab.dimensions,
            "incompatible question encoder"
        );
        let mut vectors = provider.embed(&[text])?;
        ensure!(vectors.len() == 1, "expected one question embedding");
        self.from_vector(text, provider.model(), vectors.pop().unwrap())
    }
    pub fn from_vector<'a>(
        &'a self,
        text: &str,
        model: &str,
        embedding: Vec<f32>,
    ) -> Result<Question<'a>> {
        ensure!(model == self.policy.model, "incompatible embedding model");
        let vector = unit(embedding, self.vocab.dimensions)?;
        Ok(Question {
            ranker: self,
            text: text.into(),
            words: tokens(text),
            centered: center(&vector, &self.policy.questions),
            vector,
            cache: RefCell::new(HashMap::new()),
        })
    }
}

#[derive(Clone, Copy)]
struct Signal {
    cos: f32,
    centered: f32,
    matching: f32,
    coverage: f32,
    length: f32,
}
/// Per-question state. Its cache contains derived scalar features only.
pub struct Question<'a> {
    ranker: &'a Ranker,
    text: String,
    words: Vec<String>,
    vector: Vec<f32>,
    centered: Vec<f32>,
    cache: RefCell<HashMap<NamedNode, Signal>>,
}
impl Question<'_> {
    pub fn text(&self) -> &str {
        &self.text
    }
    /// Cosine of the question and predicate label in the same normalized space.
    /// An unknown label has no score, even if a nearby IRI looks similar.
    pub fn predicate_cosine(&self, n: &NamedNode) -> Option<f32> {
        self.ranker
            .vocab
            .entries
            .get(n)
            .map(|r| dot(&self.vector, &r.vector))
    }
    /// Question and predicate in the same mean-centered E5 space.
    pub(crate) fn centered_predicate(&self, n: &NamedNode) -> Option<f32> {
        self.ranker
            .vocab
            .entries
            .get(n)
            .map(|p| dot(&self.centered, &p.centered))
    }
    fn signal(&self, n: &NamedNode) -> Option<Signal> {
        if let Some(s) = self.cache.borrow().get(n) {
            return Some(*s);
        }
        let p = self.ranker.vocab.entries.get(n)?;
        let matching = p.words.iter().filter(|t| self.words.contains(t)).count() as f32;
        let s = Signal {
            cos: dot(&self.vector, &p.vector),
            centered: dot(&self.centered, &p.centered),
            matching: matching.min(3.) / 3.,
            coverage: matching / p.words.len().max(1) as f32,
            length: p.words.len().min(8) as f32 / 8.,
        };
        self.cache.borrow_mut().insert(n.clone(), s);
        Some(s)
    }
    fn features(&self, path: &[Step]) -> Option<Features> {
        let first = path.first()?;
        let last = path.last()?;
        let a = self.signal(&first.predicate)?;
        let b = self.signal(&last.predicate)?;
        let mut sum = 0.;
        for step in path {
            sum += self.signal(&step.predicate)?.centered
        }
        let inv = |s: &Step| if s.inverse { 1. } else { 0. };
        let len = path.len() as f32;
        Some([
            (a.cos - 0.8) * 10.,
            (b.cos - 0.8) * 10.,
            a.centered * 4.,
            b.centered * 4.,
            sum * 4. / len,
            a.matching,
            b.matching,
            a.coverage,
            b.coverage,
            a.length,
            b.length,
            inv(first),
            inv(last),
            (len - 1.).min(3.) / 3.,
            self.words.len().min(24) as f32 / 24.,
            f32::from(last.predicate.as_ref() == rdfs::LABEL),
        ])
    }
    /// A bounded residual to combine with the engine's existing evidence.
    /// An unknown predicate leaves that candidate's score alone.
    pub fn adjustment(&self, path: &[Step], navigation: bool) -> f64 {
        let Some(x) = self.features(path) else {
            return 0.;
        };
        let p = &self.ranker.policy;
        let net = if navigation { &p.navigate } else { &p.rank };
        f64::from((net.score(&x) * 0.4).tanh()) * if navigation { 0.16 } else { 0.08 }
    }
    pub fn plan(&self, sparql: &str) -> Result<f64> {
        let q = SparqlParser::new()
            .parse_query(sparql)
            .context("invalid draft")?;
        Ok(predicate_path(&q).map_or(0., |p| self.adjustment(&p, false)))
    }
}

impl Question<'_> {
    /// A bounded list for predicate-specific probes. Compute once per cursor
    /// rather than dispatching a language model call per neighborhood.
    pub(crate) fn shortlist(&self) -> Vec<NamedNode> {
        let mut best: Vec<(f32, &NamedNode)> = Vec::new();
        for (p, r) in &self.ranker.vocab.entries {
            let score = dot(&self.centered, &r.centered);
            let i = best.partition_point(|(s, _)| *s >= score);
            if i < 8 {
                best.insert(i, (score, p));
                best.truncate(8);
            }
        }
        best.into_iter().map(|(_, p)| p.clone()).collect()
    }
}
