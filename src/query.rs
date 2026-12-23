//! Direct spareval adapter. Only full RDF terms cross a dictionary boundary.
use crate::{
    format::{Section, TERMS},
    pack,
    predicates::Match,
    reader::{Kind, Reader},
};
use anyhow::{Context, Result, ensure};
use genawaiter::rc::{Co, Gen};
use oxrdf::{NamedNode, NamedOrBlankNode, Term};
use serde::Serialize;
use spareval::{InternalQuad, QueryEvaluator, QueryResults, QueryableDataset};
use spargebra::{
    Query, SparqlParser,
    algebra::{Expression, GraphPattern as G, OrderExpression},
    term::{GroundTerm, NamedNodePattern},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io,
};
type Item = io::Result<InternalQuad<Term>>;
type Scope = Option<Option<Term>>;
type Pattern = [Option<String>; 3];

// Restrict unbound scans only when the whole SELECT joins a VALUES table to
// a single GRAPH. Nested graph scopes and expressions such as EXISTS can
// observe other graphs, so leave those queries to the general evaluator.
fn single_scope(p: &G) -> bool {
    match p {
        G::Bgp { .. } | G::Path { .. } | G::Values { .. } => true,
        G::Join { left, right }
        | G::Union { left, right }
        | G::LeftJoin {
            left,
            right,
            expression: None,
        } => single_scope(left) && single_scope(right),
        _ => false,
    }
}

fn graph_selection(q: &Query, catalog: &[String]) -> Option<Vec<NamedOrBlankNode>> {
    let Query::Select { pattern, .. } = q else {
        return None;
    };
    let mut pattern = pattern;
    loop {
        pattern = match pattern {
            G::Project { inner, .. } | G::Slice { inner, .. } | G::Distinct { inner } => inner,
            G::OrderBy { inner, expression }
                if expression.iter().all(|e| {
                    matches!(
                        e,
                        OrderExpression::Asc(Expression::Variable(_))
                            | OrderExpression::Desc(Expression::Variable(_))
                    )
                }) =>
            {
                inner
            }
            _ => break,
        };
    }
    let G::Join { left, right } = pattern else {
        return None;
    };
    let (values, graph) = match (left.as_ref(), right.as_ref()) {
        (v @ G::Values { .. }, g) | (g, v @ G::Values { .. }) => (v, g),
        _ => return None,
    };
    let G::Graph {
        name: NamedNodePattern::Variable(var),
        inner,
    } = graph
    else {
        return None;
    };
    let G::Values {
        variables,
        bindings,
    } = values
    else {
        return None;
    };
    let column = variables.iter().position(|v| v == var)?;
    if !single_scope(inner) {
        return None;
    }
    // Preserve duplicate VALUES rows in the original algebra. Only the
    // dataset's graph list is a set. UNDEF leaves the graph unrestricted.
    let mut names = HashSet::new();
    for row in bindings {
        let Some(GroundTerm::NamedNode(name)) = row.get(column)? else {
            return None;
        };
        names.insert(name.as_str());
    }
    catalog
        .iter()
        .filter(|g| names.contains(g.as_str()))
        .map(|g| NamedNode::new(g.as_str()).ok().map(Into::into))
        .collect()
}

fn matches(s: &Section, pat: &Pattern, full: bool) -> bool {
    if let Some(p) = &pat[1]
        && !s.predicates.is_empty()
        && !s.predicates.contains(p)
    {
        return false;
    }
    if full {
        return true;
    }
    if let (Some(v), Some([a, b])) = (&pat[0], &s.subjects)
        && (v < a || v > b)
    {
        return false;
    }
    if let Some(o) = &pat[2]
        && !s.objects.is_empty()
        && !s.objects.contains(o)
    {
        return false;
    }
    true
}
impl Reader {
    async fn scan(
        &self,
        pat: Pattern,
        predicate: Option<Term>,
        scope: Scope,
        co: &Co<Item>,
    ) -> Result<()> {
        let default = scope == Some(None);
        let union = default && self.policy.union;
        let graph = match &scope {
            Some(Some(Term::NamedNode(n))) => {
                let Some(id) = self.catalog.graphs.iter().position(|s| s == n.as_str()) else {
                    return Ok(());
                };
                Some(id as u32)
            }
            Some(Some(_)) => return Ok(()),
            _ => None,
        };
        let postings = pat[1]
            .as_deref()
            .and_then(|p| self.catalog.predicate_index.as_ref()?.lookup(p));
        let mut candidates = vec![];
        let mut local_ids = vec![];
        let mut next_section = 0;
        for (i, seg) in self.catalog.segments.iter().enumerate() {
            let first = next_section;
            next_section += seg.sections.len();
            if !union
                && if scope.is_none() {
                    seg.graph_id.is_none()
                } else {
                    seg.graph_id != graph
                }
            {
                continue;
            }
            for (j, s) in seg.sections.iter().enumerate() {
                if matches(s, &pat, self.policy.full) {
                    let id = match postings.as_ref().map(|p| p.section(first + j)) {
                        Some(Match::Absent) => {
                            self.stats.borrow_mut().predicate_skips += 1;
                            continue;
                        }
                        Some(Match::Local(id)) => Some(id),
                        _ => None,
                    };
                    local_ids.push(id);
                    candidates.push((i, s))
                }
            }
        }
        let mut seen = HashSet::new();
        let mut local_ids = local_ids.into_iter();
        let mut remaining = candidates.as_slice();
        while !remaining.is_empty() {
            let (batch, rest) = remaining.split_at(self.prefetch_batch(remaining)?);
            remaining = rest;
            for &(i, s) in batch {
                let predicate_id = local_ids.next().context("missing candidate")?;
                let view = self.section(i, s);
                let graph_name = if default {
                    None
                } else {
                    Some(Term::from(NamedNode::new(view.graph())?))
                };
                let d = view.dict()?;
                let mut ids = [None; 3];
                let mut miss = false;
                for (j, slot) in ids.iter_mut().enumerate() {
                    if let Some(term) = &pat[j] {
                        if j == 1 {
                            if let Some(id) = predicate_id {
                                ensure!(
                                    (id as usize) < d.n,
                                    "catalog predicate ID outside dictionary"
                                );
                                self.stats.borrow_mut().predicate_id_hits += 1;
                                *slot = Some(id);
                                continue;
                            }
                            self.stats.borrow_mut().predicate_lookups += 1;
                        }
                        *slot = view.lookup(&d, term.as_bytes())?;
                        if slot.is_none() {
                            miss = true;
                            break;
                        }
                    }
                }
                if miss {
                    continue;
                }
                let count = ids.iter().flatten().count();
                let order = (0..3)
                    .find(|j| (0..count).all(|k| ids[(j + k) % 3].is_some()))
                    .unwrap();
                ids.rotate_left(order);
                let lo = ids.map(|x| x.unwrap_or(0));
                let hi = ids.map(|x| x.unwrap_or(u32::MAX));
                let leaves = view.leaves(order, lo, hi)?;
                for window in leaves.chunks(32) {
                    view.gather(
                        &window.iter().map(|e| &e.pin).collect::<Vec<_>>(),
                        Kind::Index,
                    )?;
                    for leaf in window {
                        let b = view.page(&leaf.pin, Kind::Index)?;
                        ensure!(pack::row(&b) == leaf.first, "incorrect lower bound");
                        let mut pages = BTreeSet::new();
                        let mut prev = None;
                        for raw in b.chunks_exact(12) {
                            let row = pack::row(raw);
                            ensure!(
                                prev.is_none_or(|p| p < row)
                                    && row.iter().all(|&x| (x as usize) < d.n),
                                "invalid leaf"
                            );
                            prev = Some(row);
                            if row >= lo && row <= hi {
                                pages.extend(
                                    row.into_iter()
                                        .filter(|&x| Some(x) != predicate_id)
                                        .map(|x| x as usize / TERMS),
                                )
                            }
                        }
                        let kind = Kind::dictionary(&d);
                        let needed: Vec<_> = pages.iter().map(|&j| &d.pages[j]).collect();
                        view.gather(&needed, kind)?;
                        let mut mapped = HashMap::<u32, Term>::new();
                        let mut owned = 0;
                        for raw in b.chunks_exact(12) {
                            let mut row = pack::row(raw);
                            if row < lo
                                || row > hi
                                || ids
                                    .iter()
                                    .zip(row)
                                    .any(|(v, x)| v.is_some_and(|id| id != x))
                            {
                                continue;
                            }
                            row.rotate_right(order);
                            let mut term = |id: u32| -> Result<Term> {
                                if Some(id) == predicate_id {
                                    return predicate.clone().context("missing bound predicate");
                                }
                                if let Some(v) = mapped.get(&id) {
                                    return Ok(v.clone());
                                }
                                let j = id as usize / TERMS;
                                let data = view.dictionary_block(&d, id as usize)?;
                                let page =
                                    d.block(j, id as usize % TERMS / d.frame_terms, &data)?;
                                let v = page.word(id as usize % d.frame_terms)?;
                                self.stats.borrow_mut().prefix_lookups += d.lookups.replace(0);
                                let t = std::str::from_utf8(&v)?.parse::<Term>()?;
                                owned += v.len();
                                if owned < 2 << 20 {
                                    mapped.insert(id, t.clone());
                                }
                                Ok(t)
                            };
                            let triple = [term(row[0])?, term(row[1])?, term(row[2])?];
                            if candidates.len() > 1
                                && !seen.insert((graph_name.clone(), triple.clone()))
                            {
                                continue;
                            }
                            ensure!(
                                seen.len() <= 250_000,
                                "cross-section deduplication budget exceeded"
                            );
                            self.stats.borrow_mut().yielded += 1;
                            let [subject, predicate, object] = triple;
                            co.yield_(Ok(InternalQuad {
                                subject,
                                predicate,
                                object,
                                graph_name: graph_name.clone(),
                            }))
                            .await;
                        }
                    }
                }
            }
        }
        Ok(())
    }
    pub fn query(&self, text: &str) -> Result<Answer> {
        let q = SparqlParser::new().parse_query(text)?;
        ensure!(q.dataset().is_none(), "FROM is unsupported");
        let eval = QueryEvaluator::new();
        let mut prepared = eval.prepare(&q);
        if let Some(graphs) = graph_selection(&q, &self.catalog.graphs) {
            prepared.dataset_mut().set_available_named_graphs(graphs);
        }
        Ok(match prepared.execute(self)? {
            QueryResults::Boolean(v) => Answer::Ask(v),
            QueryResults::Solutions(rows) => {
                let vars = rows
                    .variables()
                    .iter()
                    .map(|v| v.as_str().to_owned())
                    .collect();
                let mut out = vec![];
                let mut bytes = 0;
                for r in rows {
                    let r = r?;
                    let row: Vec<_> = r
                        .values()
                        .iter()
                        .map(|v| v.as_ref().map(ToString::to_string))
                        .collect();
                    bytes += row.iter().flatten().map(String::len).sum::<usize>();
                    ensure!(
                        out.len() < 65536 && bytes <= 16 << 20,
                        "answer budget exceeded"
                    );
                    out.push(row)
                }
                Answer::Select { vars, rows: out }
            }
            QueryResults::Graph(rows) => {
                let mut triples = BTreeSet::new();
                let mut bytes = 0;
                for row in rows {
                    let t = format!("{} .", row?);
                    bytes += t.len();
                    ensure!(
                        bytes <= 16 << 20 && triples.len() < 65536,
                        "answer budget exceeded"
                    );
                    triples.insert(t);
                }
                Answer::Graph(triples.into_iter().collect())
            }
        })
    }
}
#[derive(Debug, Serialize, PartialEq, Eq)]
pub enum Answer {
    Ask(bool),
    Select {
        vars: Vec<String>,
        rows: Vec<Vec<Option<String>>>,
    },
    Graph(Vec<String>),
}
impl<'a> QueryableDataset<'a> for &'a Reader {
    type InternalTerm = Term;
    type Error = io::Error;
    fn internalize_term(&self, t: Term) -> io::Result<Term> {
        Ok(t)
    }
    fn externalize_term(&self, t: Term) -> io::Result<Term> {
        Ok(t)
    }
    fn internal_named_graphs(&self) -> impl Iterator<Item = io::Result<Term>> + use<'a> {
        let rd: &'a Reader = self;
        rd.catalog.graphs.iter().map(|g| {
            NamedNode::new(g.as_str())
                .map(Into::into)
                .map_err(io::Error::other)
        })
    }
    fn contains_internal_graph_name(&self, g: &Term) -> io::Result<bool> {
        Ok(matches!(g,Term::NamedNode(n) if self.catalog.graphs.iter().any(|x|x==n.as_str())))
    }
    fn internal_quads_for_pattern(
        &self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
        g: Option<Option<&Term>>,
    ) -> impl Iterator<Item = Item> + use<'a> {
        let rd: &'a Reader = self;
        rd.stats.borrow_mut().calls += 1;
        let pat = [s, p, o].map(|x| x.map(ToString::to_string));
        let predicate = p.cloned();
        let scope = g.map(|x| x.cloned());
        Gen::new(move |co| async move {
            if let Err(e) = rd.scan(pat, predicate, scope, &co).await {
                co.yield_(Err(io::Error::other(e))).await
            }
        })
        .into_iter()
        // OPTIONAL can poll a missed scan again after emitting the left row.
        .fuse()
    }
}
