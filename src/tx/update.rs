//! SPARQL Update over a private manifest. WHERE observes the complete
//! previous operation and all its solutions precede the delete/insert phases.
use super::{Transaction, manifest::Manifest};
use crate::{
    pack,
    reader::{Kind, Reader},
};
use anyhow::{Context, Result, bail, ensure};
use oxrdf::{BlankNode, NamedNode, Term};
use spareval::{DeleteInsertQuad, QueryEvaluator, QueryableDataset};
use spargebra::{GraphUpdateOperation as Op, SparqlParser, algebra::GraphTarget};
use std::collections::{BTreeMap, BTreeSet, HashMap};

type Triple = [String; 3];
type Changes = BTreeMap<String, BTreeSet<Triple>>;
const MAX_CHANGES: usize = 250_000;
const CHANGE_BYTES: usize = 32 << 20;

#[derive(Default)]
struct Delta {
    inserts: Changes,
    deletes: Changes,
    count: usize,
    bytes: usize,
}
impl Delta {
    fn add(&mut self, insert: bool, graph: String, row: Triple) -> Result<()> {
        self.bytes += graph.len() + row.iter().map(String::len).sum::<usize>();
        self.count += 1;
        ensure!(
            self.count <= MAX_CHANGES && self.bytes <= CHANGE_BYTES,
            "update expansion budget exceeded"
        );
        let changes = if insert {
            &mut self.inserts
        } else {
            &mut self.deletes
        };
        changes.entry(graph).or_default().insert(row);
        Ok(())
    }
}

impl Transaction {
    pub(super) fn execute(&mut self, text: &str) -> Result<()> {
        ensure!(text.len() <= CHANGE_BYTES, "update text budget exceeded");
        let update = SparqlParser::new().parse_update(text)?;
        for op in update.operations {
            let mut delta = Delta::default();
            self.append_only &= matches!(op, Op::InsertData { .. });
            if !self.append_only {
                self.expand()?;
            }
            match op {
                Op::InsertData { data } => {
                    let mut blanks = HashMap::<BlankNode, BlankNode>::new();
                    let mut fresh = |t: Term| match t {
                        Term::BlankNode(b) => blanks.entry(b).or_default().to_string(),
                        t => t.to_string(),
                    };
                    for q in data {
                        let graph = match q.graph_name {
                            spargebra::term::GraphName::DefaultGraph => String::new(),
                            spargebra::term::GraphName::NamedNode(n) => n.into_string(),
                        };
                        delta.add(
                            true,
                            graph,
                            [
                                fresh(q.subject.into()),
                                q.predicate.to_string(),
                                fresh(q.object),
                            ],
                        )?;
                    }
                }
                Op::DeleteData { data } => {
                    for q in data {
                        let graph = match q.graph_name {
                            spargebra::term::GraphName::DefaultGraph => String::new(),
                            spargebra::term::GraphName::NamedNode(n) => n.into_string(),
                        };
                        delta.add(
                            false,
                            graph,
                            [
                                q.subject.to_string(),
                                q.predicate.to_string(),
                                q.object.to_string(),
                            ],
                        )?;
                    }
                }
                Op::DeleteInsert {
                    delete,
                    insert,
                    using,
                    pattern,
                } => {
                    let reader = self.reader()?;
                    // Buffer the complete delta before mutating the graph store.
                    // spareval scopes template blanks per solution and applies
                    // the WITH / USING dataset only to the WHERE evaluation.
                    let evaluator = QueryEvaluator::new();
                    let changes = evaluator
                        .prepare_delete_insert(
                            delete,
                            insert,
                            update.base_iri.clone(),
                            using,
                            &pattern,
                        )
                        .execute(&reader)?;
                    for change in changes {
                        let (insert, q) = match change? {
                            DeleteInsertQuad::Delete(q) => (false, q),
                            DeleteInsertQuad::Insert(q) => (true, q),
                        };
                        let graph = match q.graph_name {
                            oxrdf::GraphName::DefaultGraph => String::new(),
                            oxrdf::GraphName::NamedNode(n) => n.into_string(),
                            oxrdf::GraphName::BlankNode(_) => bail!("graph names must be IRIs"),
                        };
                        delta.add(
                            insert,
                            graph,
                            [
                                q.subject.to_string(),
                                q.predicate.to_string(),
                                q.object.to_string(),
                            ],
                        )?;
                    }
                }
                Op::Create { silent, graph } => {
                    ensure!(
                        silent || !self.work.graphs.iter().any(|g| g == graph.as_str()),
                        "graph exists"
                    );
                    self.work.graph(graph.as_str())?;
                }
                Op::Clear { graph, silent } => self.work.clear(graph, silent, false)?,
                Op::Drop { graph, silent } => self.work.clear(graph, silent, true)?,
                Op::Load { .. } => bail!("LOAD is unsupported"),
            }
            if !delta.deletes.is_empty() {
                let rd = self.reader()?;
                self.work.erase(&rd, &delta.deletes)?;
            }
            for (graph, rows) in delta.inserts {
                self.work.append(&self.lease.backend, &graph, rows)?;
            }
        }
        Ok(())
    }

    pub(super) fn copy_graphs(&mut self, rd: &Reader) -> Result<()> {
        self.append_only = false;
        self.work.graphs = rd.catalog.graph_names().map(str::to_owned).collect();
        for name in std::iter::once("").chain(rd.catalog.graph_names()) {
            self.copy_graph(rd, name)?;
        }
        Ok(())
    }
    pub(super) fn copy_graph(&mut self, rd: &Reader, name: &str) -> Result<()> {
        let graph = if name.is_empty() {
            None
        } else {
            Some(Term::from(NamedNode::new(name)?))
        };
        let mut buffer = BTreeSet::new();
        let mut bytes = 0;
        for q in rd.internal_quads_for_pattern(None, None, None, Some(graph.as_ref())) {
            let q = q?;
            let row = [
                q.subject.to_string(),
                q.predicate.to_string(),
                q.object.to_string(),
            ];
            bytes += row.iter().map(String::len).sum::<usize>();
            buffer.insert(row);
            if buffer.len() >= MAX_CHANGES || bytes >= CHANGE_BYTES {
                self.work
                    .append(&self.lease.backend, name, std::mem::take(&mut buffer))?;
                bytes = 0;
            }
        }
        if !buffer.is_empty() {
            self.work.append(&self.lease.backend, name, buffer)?
        }
        Ok(())
    }
}

impl Manifest {
    fn clear(&mut self, target: GraphTarget, silent: bool, drop_name: bool) -> Result<()> {
        match target {
            GraphTarget::DefaultGraph => self.parts.retain(|p| p.segment.graph_id.is_some()),
            GraphTarget::NamedGraphs | GraphTarget::AllGraphs => {
                let all = matches!(target, GraphTarget::AllGraphs);
                self.parts.retain(|p| !all && p.segment.graph_id.is_none());
                if drop_name {
                    self.graphs.clear()
                }
            }
            GraphTarget::NamedNode(n) => {
                let Some(i) = self.graphs.iter().position(|s| s == n.as_str()) else {
                    ensure!(silent, "unknown graph");
                    return Ok(());
                };
                self.parts.retain(|p| p.segment.graph_id != Some(i as u32));
                if drop_name {
                    self.graphs.remove(i);
                    for part in &mut self.parts {
                        if let Some(id) = &mut part.segment.graph_id
                            && *id > i as u32
                        {
                            *id -= 1
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn erase(&mut self, rd: &Reader, deletes: &Changes) -> Result<()> {
        for (i, part) in self.parts.iter_mut().enumerate() {
            let name = part
                .segment
                .graph_id
                .map_or("", |g| self.graphs[g as usize].as_str());
            let Some(triples) = deletes.get(name) else {
                continue;
            };
            let view = rd.section(i, rd.catalog.sections(i).next().context("empty part")?);
            let dict = view.dict()?;
            'row: for terms in triples {
                let mut ids = [0; 3];
                for (term, slot) in terms.iter().zip(&mut ids) {
                    let Some(id) = view.lookup(&dict, term.as_bytes())? else {
                        continue 'row;
                    };
                    *slot = id;
                }
                if part.deleted.contains(&ids) {
                    continue;
                }
                // All three terms can occur without this particular edge.
                for leaf in view.leaves(0, ids, ids)? {
                    let data = view.page(&leaf.pin, Kind::Index)?;
                    let (rows, tail) = data.as_chunks::<12>();
                    ensure!(
                        tail.is_empty() && !rows.is_empty() && pack::row(&rows[0]) == leaf.first,
                        "invalid SPO page"
                    );
                    if rows.binary_search_by_key(&ids, |r| pack::row(r)).is_ok() {
                        part.dirty |= part.deleted.insert(ids);
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}
