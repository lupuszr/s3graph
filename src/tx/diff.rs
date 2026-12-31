//! Logical graph diff. A common immutable segment list and identical masks
//! prove equality. Changed graphs use RDF set semantics, including duplicates.
use super::{Database, Snapshot};
use crate::spareval::QueryableDataset;
use anyhow::{Result, ensure};
use oxrdf::{NamedNode, Term};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize)]
pub struct Diff {
    pub from: u64,
    pub to: u64,
    pub created_graphs: Vec<String>,
    pub dropped_graphs: Vec<String>,
    /// Sorted N-Quads lines using stored blank node identities.
    pub added: Vec<String>,
    pub removed: Vec<String>,
}
pub(super) fn groups(snapshot: &Snapshot) -> BTreeMap<&str, Vec<usize>> {
    let c = &snapshot.reader.catalog;
    let mut out: BTreeMap<_, Vec<usize>> = std::iter::once("")
        .chain(c.graph_names())
        .map(|g| (g, vec![]))
        .collect();
    for i in 0..c.segment_count() {
        let graph = c.segment_graph(i).map_or("", |g| c.graph_name(g as usize));
        out.get_mut(graph).unwrap().push(i);
    }
    out
}
pub(super) fn equal(a: &Snapshot, b: &Snapshot, left: &[usize], right: &[usize]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(&i, &j)| {
            let x = a.reader.catalog.sections(i).next().unwrap();
            let y = b.reader.catalog.sections(j).next().unwrap();
            x.root() == y.root()
                && (0..3).all(|order| x.index(order) == y.index(order))
                && a.reader.deleted.get(i, 0) == b.reader.deleted.get(j, 0)
        })
}
fn lines(s: &Snapshot, g: &str, budget: &mut usize) -> Result<BTreeSet<String>> {
    let graph = if g.is_empty() {
        None
    } else {
        Some(Term::from(NamedNode::new(g)?))
    };
    let suffix = graph.as_ref().map_or_else(String::new, |t| format!(" {t}"));
    let mut out = BTreeSet::new();
    for q in (&s.reader).internal_quads_for_pattern(None, None, None, Some(graph.as_ref())) {
        let q = q?;
        let line = format!("{} {} {}{suffix} .", q.subject, q.predicate, q.object);
        ensure!(line.len() <= *budget, super::HistoryError::DiffTooLarge);
        *budget -= line.len();
        out.insert(line);
    }
    Ok(out)
}
impl Database {
    /// Both versions stay pinned while computing the difference.
    pub fn diff(&self, from: u64, to: u64) -> Result<Diff> {
        self.compare(from, Some(to))
    }
    /// Resolve the comparison target and both snapshots from the same HEAD.
    pub fn diff_to_latest(&self, from: u64) -> Result<Diff> {
        self.compare(from, None)
    }
    fn compare(&self, from: u64, to: Option<u64>) -> Result<Diff> {
        let lease = self.0.lease()?;
        let (head, _) = super::Head::read(&self.0)?;
        let to = to.unwrap_or(head.version);
        let a = self.read_snapshot(lease.clone(), &head, super::history::Target::Version(from))?;
        let b = self.read_snapshot(lease, &head, super::history::Target::Version(to))?;
        between(a, b)
    }
}
pub(super) fn between(a: Snapshot, b: Snapshot) -> Result<Diff> {
    let (from, to) = (a.version, b.version);
    let (left, right) = (groups(&a), groups(&b));
    let mut d = Diff {
        from,
        to,
        created_graphs: vec![],
        dropped_graphs: vec![],
        added: vec![],
        removed: vec![],
    };
    let mut budget = 32 << 20;
    for g in left
        .keys()
        .chain(right.keys())
        .copied()
        .collect::<BTreeSet<_>>()
    {
        match (left.get(g), right.get(g)) {
            (Some(x), Some(y)) if equal(&a, &b, x, y) => continue,
            (None, _) => d.created_graphs.push(g.to_owned()),
            (_, None) => d.dropped_graphs.push(g.to_owned()),
            _ => {}
        }
        let x = lines(&a, g, &mut budget)?;
        let y = lines(&b, g, &mut budget)?;
        d.added.extend(y.difference(&x).cloned());
        d.removed.extend(x.difference(&y).cloned());
    }
    d.added.sort_unstable();
    d.removed.sort_unstable();
    Ok(d)
}
