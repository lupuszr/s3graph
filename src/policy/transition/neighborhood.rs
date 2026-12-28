//! Pool just the observed menu (not the full graph) in the frozen E5 space.
use super::*;
use crate::policy::{Vocabulary, center, unit};
use crate::tx::projection::{Statement, Vectors};
use oxrdf::{Term, vocab::rdfs};
use std::collections::{BTreeMap, BTreeSet};

pub type Signal = [f32; 12];

pub struct Space {
    encoder: String,
    dim: usize,
    names: BTreeMap<String, Vec<f32>>,
    classes: HashMap<(String, bool), Vec<f32>>,
}
fn key(v: &str) -> String {
    tokens(v).join(" ")
}
fn pool<'a>(values: impl Iterator<Item = &'a [f32]>, dim: usize) -> Vec<f32> {
    let mut v = vec![0.; dim];
    for a in values {
        for (x, y) in v.iter_mut().zip(a) {
            *x += *y;
        }
    }
    let n = dot(&v, &v).sqrt().max(1e-6);
    for x in &mut v {
        *x /= n;
    }
    v
}
impl Space {
    pub(crate) fn name_vector(&self, name: &str) -> Option<&[f32]> {
        self.names.get(&key(name)).map(Vec::as_slice)
    }
    pub(crate) fn endpoint_class(&self, predicate: &str, inverse: bool) -> Option<&[f32]> {
        self.classes
            .get(&(key(predicate), inverse))
            .map(Vec::as_slice)
    }
    pub fn new(vectors: Vectors, schema: &[Statement], ranker: &Ranker) -> Result<Self> {
        let dim = ranker.vocab.dimensions;
        ensure!(
            vectors.model == ranker.vocab.model && vectors.dimensions == dim,
            "incompatible context vectors"
        );
        let mut names = vectors.vectors;
        for value in names.values_mut() {
            let raw = unit(std::mem::take(value), dim)?;
            *value = center(&raw, &ranker.policy.passages);
        }
        let mut groups: BTreeMap<_, BTreeSet<String>> = BTreeMap::new();
        for s in schema {
            if let (Term::NamedNode(p), Term::NamedNode(c)) = (&s.subject, &s.object)
                && matches!(s.predicate.as_ref(), rdfs::DOMAIN | rdfs::RANGE)
            {
                groups
                    .entry((
                        key(&Vocabulary::predicate_text(p)),
                        s.predicate.as_ref() == rdfs::DOMAIN,
                    ))
                    .or_default()
                    .insert(key(&Vocabulary::predicate_text(c)));
            }
        }
        let classes = groups
            .into_iter()
            .filter_map(|(k, g)| {
                let v = pool(
                    g.iter().filter_map(|s| names.get(s).map(Vec::as_slice)),
                    dim,
                );
                (dot(&v, &v) > 0.).then_some((k, v))
            })
            .collect();
        Ok(Self {
            encoder: vectors.model,
            dim,
            names,
            classes,
        })
    }
    pub fn retained_vectors(&self) -> usize {
        (self.names.len() + self.classes.len()) * self.dim * 4
    }
    pub fn compatible(&self, c: &Controller<'_>) -> bool {
        self.encoder == c.model.encoder && self.dim == c.model.dimensions
    }
    pub(super) fn signals(
        &self,
        q: &State<'_>,
        focus: &str,
        menu: &[String],
        facts: bool,
    ) -> Vec<Signal> {
        let name = |s: &str| self.names.get(&key(s)).map_or(&[][..], Vec::as_slice);
        let focus_vec = name(focus);
        let terms: Vec<_> = menu
            .iter()
            .map(|p| {
                let (rel, other) = if facts {
                    if let Some((l, (label, r))) = p
                        .split_once(" — ")
                        .and_then(|(l, b)| Some((l, b.split_once(" → ")?)))
                    {
                        (Some((label, l != focus)), if l == focus { r } else { l })
                    } else {
                        (None, "")
                    }
                } else {
                    let end = p
                        .split_once(" (example ")
                        .and_then(|(_, b)| b.rsplit_once(", ").map(|v| v.0))
                        .or_else(|| {
                            p.rsplit_once("]-")
                                .map(|v| v.1.trim_start_matches('>').trim_start())
                        })
                        .unwrap_or("");
                    (edge(p), end)
                };
                let (label, rev) = rel.unwrap_or_default();
                let k = key(label);
                let pred = q
                    .index
                    .labels
                    .get(&k)
                    .and_then(|v| *v)
                    .map_or(&[][..], |r| r.centered.as_slice());
                let ty = self.classes.get(&(k, rev)).map_or(&[][..], Vec::as_slice);
                (pred, name(other), ty)
            })
            .collect();
        let neighborhood = pool(
            std::iter::once(focus_vec).chain(terms.iter().flat_map(|&(p, o, t)| [p, o, t])),
            self.dim,
        );
        let sim = |v: &[f32]| dot(q.centered, v);
        let mut rows: Vec<_> = terms
            .iter()
            .map(|&(p, o, t)| {
                [
                    sim(focus_vec),
                    sim(&neighborhood),
                    sim(o),
                    sim(t),
                    dot(o, t),
                    dot(p, o),
                    dot(&neighborhood, p),
                    dot(&neighborhood, o),
                    dot(&neighborhood, t),
                    dot(o, focus_vec),
                    f32::from(!o.is_empty()),
                    f32::from(!t.is_empty()),
                ]
            })
            .collect();
        if !facts {
            rows.push([0.; 12]);
        }
        rows
    }
}
