//! Optional one-edge traversal after vector ranking. Only the anchors need
//! embeddings. Every new result is an asserted quad from a pinned reader.
use super::VectorMetrics;
use crate::{
    reader::Reader,
    spareval::QueryableDataset,
    tx::projection::{Hit, Statement, iri_words},
};
use anyhow::{Result, ensure};
use oxrdf::{
    NamedNode, Term,
    vocab::{rdf, rdfs},
};
use std::collections::{HashMap, HashSet};

const ANCHORS: usize = 10;
const FANOUT: usize = 256;
const TYPE_PROBES: usize = 96;
const TYPES: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Follow {
    Auto,
    SameValue,
}

/// Steps point back into the original ranked rows. No copied passage text,
/// dependency chains, or new embedding is needed for a neighboring fact.
pub(crate) struct Step {
    pub anchor: usize,
    pub score: f64,
    pub edge: Option<Box<Edge>>,
}
pub(crate) struct Edge {
    pub statement: Statement,
    pub iri: String,
    pub inverse: bool,
}

fn stem(word: &str) -> String {
    let w = word.to_lowercase();
    if w.len() > 4 {
        if let Some(s) = w.strip_suffix("ies") {
            return format!("{s}y");
        }
        if let Some(s) = w.strip_suffix('s')
            && !w.ends_with("ss")
        {
            return s.into();
        }
        if let Some(s) = w.strip_suffix("ed")
            && s.len() > 3
        {
            return s.into();
        }
    }
    w
}

struct Intent {
    words: HashSet<String>,
    focus: Vec<String>,
    same: Option<String>,
}
impl Intent {
    fn new(text: &str, mode: Follow) -> Self {
        let tokens: Vec<_> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(stem)
            .collect();
        // "The same X as ..." asks for peers, whereas "the same X they ..."
        // can be a constraint on two different properties of one subject.
        let as_pos = tokens.iter().rposition(|t| t == "as");
        let shared = tokens
            .iter()
            .enumerate()
            .position(|(i, w)| match w.as_str() {
                "same" => as_pos.is_some_and(|end| end > i + 1),
                "isti" | "istu" | "istom" | "istog" | "исти" | "исту" | "истом" | "истог" => {
                    true
                }
                _ => false,
            });
        let same = shared
            .and_then(|i| tokens.get(i + 1).cloned())
            .or_else(|| (mode == Follow::SameValue).then(String::new));
        let focus: Vec<_> = tokens
            .into_iter()
            .filter(|w| {
                w.chars().count() >= 3
                    && !matches!(
                        w.as_str(),
                        "what"
                            | "which"
                            | "the"
                            | "are"
                            | "was"
                            | "were"
                            | "for"
                            | "with"
                            | "and"
                            | "from"
                            | "who"
                            | "how"
                            | "all"
                            | "did"
                            | "does"
                            | "that"
                            | "his"
                            | "her"
                            | "has"
                            | "have"
                            | "its"
                            | "give"
                    )
            })
            .collect();
        Self {
            words: focus.iter().cloned().collect(),
            focus,
            same,
        }
    }
    fn asks_for(&self, iri: &NamedNode) -> bool {
        let phrase = iri_words(iri);
        let fields: Vec<_> = phrase.split_whitespace().map(stem).collect();
        !fields.is_empty() && self.focus.starts_with(&fields)
    }
    // Preserve vector order on ties. Prefer a named subject and the
    // requested property over a merely similar statement.
    fn shared_anchor(&self, seeds: &[Hit]) -> Option<usize> {
        let property = self.same.as_ref()?;
        seeds
            .iter()
            .take(ANCHORS)
            .enumerate()
            .filter(|(_, h)| {
                !matches!(
                    h.context.statement.predicate.as_ref(),
                    rdfs::LABEL | rdfs::COMMENT
                )
            })
            .max_by_key(|(i, h)| {
                let t = &h.context.statement;
                (
                    self.names(&t.subject),
                    iri_words(&t.predicate)
                        .split_whitespace()
                        .any(|w| stem(w) == *property),
                    std::cmp::Reverse(*i),
                )
            })
            .map(|(i, _)| i)
    }
    fn matches(&self, iri: &NamedNode) -> bool {
        iri_words(iri)
            .split_whitespace()
            .any(|w| self.words.contains(&stem(w)))
    }
    fn names(&self, term: &Term) -> bool {
        let Term::NamedNode(n) = term else {
            return false;
        };
        let words = iri_words(n);
        let mut tokens = words
            .split_whitespace()
            .filter(|w| w.chars().count() >= 3)
            .peekable();
        tokens.peek().is_some() && tokens.all(|w| self.words.contains(&stem(w)))
    }
}

struct Walk<'a> {
    reader: &'a Reader,
    graph: Term,
    intent: Intent,
    metrics: &'a mut VectorMetrics,
    type_matches: HashMap<Term, bool>,
}
impl Walk<'_> {
    fn type_match(&mut self, node: &Term) -> Result<bool> {
        if !matches!(node, Term::NamedNode(_)) {
            return Ok(false);
        }
        if let Some(&found) = self.type_matches.get(node) {
            return Ok(found);
        }
        if self.type_matches.len() >= TYPE_PROBES {
            return Ok(false);
        }
        self.metrics.follow_probes += 1;
        let mut found = false;
        for q in self
            .reader
            .internal_quads_for_pattern(
                Some(node),
                Some(&rdf::TYPE.into_owned().into()),
                None,
                Some(Some(&self.graph)),
            )
            .take(TYPES)
        {
            self.reader.check_cancelled()?;
            let q = q?;
            self.metrics.follow_rows += 1;
            if let Term::NamedNode(class) = q.object
                && self.intent.matches(&class)
            {
                found = true;
                break;
            }
        }
        self.type_matches.insert(node.clone(), found);
        Ok(found)
    }

    fn probe(
        &mut self,
        seed: &Hit,
        index: usize,
        pivot: &Term,
        inverse: bool,
        top: &mut Top<'_>,
    ) -> Result<()> {
        let source = &seed.context.statement;
        let predicate = self
            .intent
            .same
            .is_some()
            .then(|| Term::from(source.predicate.clone()));
        let named = self.intent.names(pivot);
        let direct = self.intent.names(&source.subject) || self.intent.names(&source.object);
        let (s, o) = if inverse {
            (None, Some(pivot))
        } else {
            (Some(pivot), None)
        };
        self.metrics.follow_probes += 1;
        let graph = self.graph.clone();
        let rows =
            self.reader
                .internal_quads_for_pattern(s, predicate.as_ref(), o, Some(Some(&graph)));
        for q in rows.take(FANOUT) {
            self.reader.check_cancelled()?;
            let q = q?;
            self.metrics.follow_rows += 1;
            let Term::NamedNode(p) = q.predicate else {
                anyhow::bail!("non-IRI predicate")
            };
            let next = if inverse { &q.subject } else { &q.object };
            if next == pivot
                || next == &source.subject
                || next == &source.object
                || p == rdfs::LABEL
                || p == rdfs::COMMENT
                || (p == rdf::TYPE && self.intent.same.is_none())
            {
                continue;
            }
            // An exact (predicate, object) join also works for typed literals.
            // An unconstrained neighbor needs independent relation evidence.
            if self.intent.same.is_none() && (!self.intent.matches(&p) || self.intent.names(next)) {
                continue;
            }
            let typed = self.type_match(next)?;
            let score = if self.intent.same.is_some() {
                // Prefer peers with an asserted class named by the question.
                if typed && !top.typed {
                    top.typed = true;
                    top.edges.clear();
                }
                if top.typed && !typed {
                    continue;
                }
                seed.score
            } else {
                // The direct answer retains first place unless a named anchor
                // leads to the exact property requested at the question head.
                let focus = direct
                    && !inverse
                    && self.intent.asks_for(&p)
                    && !self
                        .intent
                        .asks_for(&top.anchors[0].context.statement.predicate);
                if focus {
                    seed.score + 0.025
                } else {
                    let cost = if typed {
                        0.002
                    } else if direct && !named {
                        0.008
                    } else {
                        0.02
                    };
                    seed.score - cost
                }
            };
            let t = Statement {
                subject: q.subject,
                predicate: p,
                object: q.object,
            };
            top.offer(index, score, t, inverse)?;
        }
        Ok(())
    }
}

fn term_bytes(t: &Term) -> usize {
    match t {
        Term::NamedNode(n) => n.as_str().len(),
        Term::BlankNode(n) => n.as_str().len(),
        Term::Literal(l) => {
            l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
        }
    }
}

struct Top<'a> {
    anchors: &'a [Hit],
    graph: &'a str,
    limit: usize,
    edges: Vec<Step>,
    budget: crate::memory::Reservation,
    typed: bool,
    shared: bool,
}
impl Top<'_> {
    fn offer(
        &mut self,
        anchor: usize,
        score: f64,
        statement: Statement,
        inverse: bool,
    ) -> Result<()> {
        if self.limit == 0
            || (self.edges.len() == self.limit && self.edges.last().unwrap().score > score)
        {
            return Ok(());
        }
        if !self.shared
            && self
                .anchors
                .iter()
                .any(|a| a.context.statement == statement)
        {
            return Ok(());
        }
        if let Some(i) = self
            .edges
            .iter()
            .position(|e| e.edge.as_ref().unwrap().statement == statement)
        {
            if self.edges[i].score >= score {
                return Ok(());
            }
            self.edges.remove(i);
        }
        let iri = statement.iri(self.graph);
        let i = self.edges.partition_point(|x| {
            x.score > score || (x.score == score && x.edge.as_ref().unwrap().iri < iri)
        });
        if i >= self.limit {
            return Ok(());
        }
        if self.edges.len() == self.limit {
            self.edges.pop();
        }
        self.edges.insert(
            i,
            Step {
                anchor,
                score,
                edge: Some(Box::new(Edge {
                    statement,
                    iri,
                    inverse,
                })),
            },
        );
        let bytes = self
            .edges
            .iter()
            .map(|x| {
                let e = x.edge.as_ref().unwrap();
                size_of::<Step>()
                    + size_of::<Edge>()
                    + e.iri.len()
                    + e.statement.predicate.as_str().len()
                    + term_bytes(&e.statement.subject)
                    + term_bytes(&e.statement.object)
            })
            .sum();
        ensure!(
            self.budget.resize(bytes),
            "RDF traversal exceeds configured workspace"
        );
        Ok(())
    }
}
impl Follow {
    pub(crate) fn execute(
        self,
        rd: &Reader,
        graph: &str,
        text: &str,
        seeds: &[Hit],
        k: usize,
        metrics: &mut VectorMetrics,
    ) -> Result<Vec<Step>> {
        rd.check_cancelled()?;
        let intent = Intent::new(text, self);
        let mut top = Top {
            anchors: seeds,
            graph,
            typed: false,
            shared: intent.same.is_some(),
            limit: if intent.same.is_some() {
                k.min(FANOUT)
            } else {
                k.div_ceil(2).min(ANCHORS)
            },
            edges: Vec::new(),
            budget: rd.memory.working(),
        };
        let mut walk = Walk {
            reader: rd,
            graph: NamedNode::new(graph)?.into(),
            intent,
            metrics,
            type_matches: HashMap::new(),
        };
        if let Some(i) = walk.intent.shared_anchor(seeds) {
            let seed = &seeds[i];
            walk.probe(seed, i, &seed.context.statement.object, true, &mut top)?;
        } else if !top.shared {
            let mut seen = HashSet::new();
            for (index, seed) in seeds.iter().take(ANCHORS).enumerate() {
                let t = &seed.context.statement;
                for pivot in [&t.subject, &t.object] {
                    if matches!(pivot, Term::NamedNode(_) | Term::BlankNode(_))
                        && seen.insert(pivot)
                    {
                        walk.probe(seed, index, pivot, false, &mut top)?;
                        walk.probe(seed, index, pivot, true, &mut top)?;
                    }
                }
            }
        }
        let mut result = top.edges;
        if !top.shared || (result.is_empty() && self == Self::Auto) {
            result.extend(seeds.iter().enumerate().map(|(anchor, s)| Step {
                anchor,
                score: s.score,
                edge: None,
            }));
        }
        result.sort_by(|a, b| b.score.total_cmp(&a.score));
        result.truncate(k);
        metrics.follow_hits += result.iter().filter(|x| x.edge.is_some()).count() as u64;
        let stats = rd.stats.borrow();
        metrics.rdf_bytes += stats.bytes;
        metrics.rdf_reads += stats.reads;
        Ok(result)
    }
}
