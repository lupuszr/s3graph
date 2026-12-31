//! Physical plan for fixed-length, broad paths in one graph. Only the final
//! binding is observable, so a frontier stores multiplicities, not tuples.
use super::{
    GraphScope, QueryStream, Reader,
    ids::{Bindings, Id},
};
use crate::spareval::QueryableDataset;
use anyhow::Result;
use oxrdf::{NamedNode, Term, Variable};
use spargebra::{
    Query,
    algebra::GraphPattern as G,
    term::{NamedNodePattern as N, TermPattern as T},
};
use std::time::Instant;

struct Walk<'a> {
    graph: Option<&'a NamedNode>,
    root: &'a NamedNode,
    output: &'a Variable,
    predicates: Vec<&'a NamedNode>,
    steps: Vec<(usize, bool)>,
}

impl<'a> Walk<'a> {
    /// Accept either spelling of a simple chain. A repeated variable, a
    /// branch or another constant would require retaining more bindings.
    fn parse(q: &'a Query) -> Option<Self> {
        let Query::Select {
            pattern: G::Project { inner, variables },
            dataset: None,
            ..
        } = q
        else {
            return None;
        };
        let [output] = variables.as_slice() else {
            return None;
        };
        let (graph, body) = match inner.as_ref() {
            G::Graph {
                name: N::NamedNode(n),
                inner,
            } => (Some(n), inner.as_ref()),
            other => (None, other),
        };
        let G::Bgp { patterns } = body else {
            return None;
        };
        if !(2..=32).contains(&patterns.len()) {
            return None;
        }
        let mut remaining: Vec<_> = patterns.iter().collect();
        let mut current = patterns
            .iter()
            .flat_map(|p| [&p.subject, &p.object])
            .find(|v| matches!(v, T::NamedNode(_)))?;
        let T::NamedNode(root) = current else {
            return None;
        };
        let mut seen = vec![current];
        let mut predicates = Vec::new();
        let mut steps = Vec::with_capacity(remaining.len());
        while !remaining.is_empty() {
            let i = remaining
                .iter()
                .position(|p| &p.subject == current || &p.object == current)?;
            let p = remaining.swap_remove(i);
            let N::NamedNode(name) = &p.predicate else {
                return None;
            };
            let rev = &p.object == current;
            current = if rev { &p.subject } else { &p.object };
            if !matches!(current, T::Variable(_) | T::BlankNode(_)) || seen.contains(&current) {
                return None;
            }
            seen.push(current);
            let slot = predicates
                .iter()
                .position(|&v| v == name)
                .unwrap_or_else(|| {
                    predicates.push(name);
                    predicates.len() - 1
                });
            steps.push((slot, rev));
        }
        if !matches!(current,T::Variable(v) if v==output) {
            return None;
        }
        // A one-off join between two different relations cannot amortize
        // materializing them. Let the costed join plan handle that case.
        if steps.len() == 2 && predicates.len() == 2 {
            return None;
        }
        Some(Self {
            graph,
            root,
            output,
            predicates,
            steps,
        })
    }
}

pub(super) fn execute<'a, TOut: 'a>(
    rd: &'a Reader,
    q: &Query,
    project: fn(&Term) -> TOut,
) -> Result<Option<QueryStream<'a, TOut>>> {
    if rd.policy.union || rd.policy.full {
        return Ok(None);
    }
    let Some(walk) = Walk::parse(q) else {
        return Ok(None);
    };
    let graph_id = match walk.graph {
        Some(n) => {
            let Some(id) = rd.graph_id(n.as_str()) else {
                return Ok(None);
            };
            Some(id)
        }
        None => None,
    };
    let start = Instant::now();
    let mut upper = 0usize;
    // Every physical row has one predicate. Scanning each distinct relation
    // once bounds the sum of table sizes even without frequency metadata.
    for (i, _) in rd.segments_for(GraphScope::One(graph_id), true) {
        rd.check_cancelled()?;
        for section in rd.catalog.sections(i) {
            upper = upper.saturating_add(usize::try_from(section.triples).unwrap_or(usize::MAX));
        }
    }
    // Allow at most three dense IDs per row, two u64 frontiers and space
    // for growing vectors of (u32,u32) edges. Larger graphs use normal joins.
    const MIN_WIDTH: usize = 64;
    let bytes = upper.saturating_mul(64).saturating_add(4096);
    if upper < MIN_WIDTH || bytes > crate::adaptive::JOIN_BYTES {
        return Ok(None);
    }
    let mut budget = rd.memory.working();
    if !budget.resize(bytes) {
        return Ok(None);
    }
    let root = Term::from(walk.root.clone());
    let pred = Term::from(walk.predicates[0].clone());
    let graph = walk.graph.cloned().map(Term::from);
    let backward = walk.steps[0].1;
    let plan_ns = start.elapsed().as_nanos() as u64;
    let mut sample = rd.quad_iter(
        (!backward).then_some(&root),
        Some(&pred),
        backward.then_some(&root),
        Some(graph.as_ref()),
        None,
    );
    // Confirm fan-out before paying for any unbound scan. This probe is
    // bounded even if the anchor has millions of neighbors.
    for _ in 0..MIN_WIDTH.max(upper / 4096) {
        if sample.next().transpose()?.is_none() {
            return Ok(None);
        }
    }
    drop(sample);
    let Some(dataset) = Bindings::for_bgp(rd, q)? else {
        return Ok(None);
    };
    let root = dataset.internalize_term(root)?;
    let mut high = root.get() as usize;
    let mut tables = Vec::new();
    for p in walk.predicates {
        let id = dataset.internalize_term(p.clone().into())?;
        let mut edges = vec![];
        // The regular ID iterator handles cross-dictionary identity, masks,
        // graph scope and deduplication before computing path counts.
        for quad in
            dataset.internal_quads_for_pattern(None, Some(&id), None, Some(dataset.graph.as_ref()))
        {
            let q = quad?;
            if edges.len().is_multiple_of(4096) {
                rd.check_cancelled()?;
            }
            high = high.max(q.subject.get().max(q.object.get()) as usize);
            edges.push((q.subject, q.object));
        }
        tables.push(edges);
    }
    if high > upper * 3 + 64 {
        return Ok(None);
    }
    let mut current = vec![0u64; high + 1];
    let mut next = vec![0u64; high + 1];
    current[root.get() as usize] = 1;
    for (index, backward) in walk.steps {
        next.fill(0);
        let mut any = false;
        for chunk in tables[index].chunks(4096) {
            rd.check_cancelled()?;
            for &(s, o) in chunk {
                let (from, to) = if backward { (o, s) } else { (s, o) };
                let weight = current[from.get() as usize];
                if weight != 0 {
                    let slot = &mut next[to.get() as usize];
                    // No rows have escaped. Delegate to the streaming evaluator
                    // rather than wrapping the multiplicity or clipping answers.
                    let Some(n) = slot.checked_add(weight) else {
                        return Ok(None);
                    };
                    *slot = n;
                    any = true;
                }
            }
        }
        std::mem::swap(&mut current, &mut next);
        if !any {
            break;
        }
    }
    drop(tables);
    drop(next);
    let _ = budget.resize(current.len() * size_of::<u64>());
    {
        let m = &mut rd.stats.borrow_mut().planning;
        m.planner_used = "hypergraph";
        m.executor_used = "batch-path";
        m.search_mode = "chain";
        m.plan_ns += plan_ns;
    }
    let rows = current
        .into_iter()
        .enumerate()
        .filter(|(_, n)| *n != 0)
        .flat_map(|(i, n)| (0..n).map(move |_| i))
        .map(move |i| {
            let _keep = &budget;
            rd.check_cancelled()?;
            let term = dataset.externalize_term(Id::try_from(u32::try_from(i)?)?)?;
            Ok(vec![Some(project(&term))])
        });
    Ok(Some(QueryStream::select(
        vec![walk.output.as_str().to_owned()],
        rows,
        rd.policy.max_select_rows,
    )))
}
