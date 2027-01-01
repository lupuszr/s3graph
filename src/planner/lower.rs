use super::{
    Planner, Planning,
    graph::{Eligible, Graph},
    search::{Node, Op, Search},
};
use crate::reader::Reader;
use spargebra::Query;
use sparopt::{
    Optimizer,
    algebra::{GraphPattern as G, JoinAlgorithm},
};
use std::time::Instant;

fn leaves<'a>(g: &'a G, out: &mut Vec<&'a G>) -> Eligible<()> {
    match g {
        G::Join { left, right, .. } | G::Lateral { left, right } => {
            leaves(left, out)?;
            leaves(right, out)?;
        }
        G::QuadPattern { .. } => out.push(g),
        _ => return Err("shape"),
    }
    Ok(())
}

fn stock_order(inner: &G, raw: &[&G]) -> Eligible<Vec<usize>> {
    let opt = Optimizer::optimize_graph_pattern(inner.clone());
    let mut ordered = vec![];
    leaves(&opt, &mut ordered)?;
    if ordered.len() != raw.len() {
        return Err("stock-shape");
    }
    let mut used = 0u32;
    ordered
        .into_iter()
        .map(|g| {
            let i = raw
                .iter()
                .enumerate()
                .position(|(i, &p)| used & (1 << i) == 0 && p == g)
                .ok_or("stock-leaf")?;
            used |= 1 << i;
            Ok(i)
        })
        .collect()
}

struct Lower<'a> {
    graph: &'a Graph,
    leaves: Vec<&'a G>,
    nodes: &'a [Node],
    seen: u32,
    id: String,
    thresholds: Option<&'a mut std::collections::VecDeque<(bool, usize)>>,
    trace: Option<&'a mut Vec<super::Estimate>>,
}
impl Lower<'_> {
    fn build(&mut self, i: usize, linear: bool) -> Eligible<G> {
        let node = self.nodes[i];
        if let Some(trace) = &mut self.trace {
            trace.push(super::Estimate {
                operator: match node.op {
                    Op::Scan(_) => "scan",
                    Op::Hash(..) => "hash",
                    Op::Lateral(..) => "lateral",
                },
                patterns: node.set,
                variables: node.vars,
                rows: node.rows,
                peak_bytes: node.peak.ceil() as u64,
                ranges: node.gets.ceil() as u64,
                bytes: node.bytes.ceil() as u64,
            });
        }
        let (a, b) = match node.op {
            Op::Scan(k) => {
                if self.seen & node.set != 0 {
                    return Err("repeated-leaf");
                }
                self.seen |= node.set;
                self.id.push_str(&k.to_string());
                return Ok(self.leaves[k].clone());
            }
            Op::Hash(a, b) | Op::Lateral(a, b) => (a, b),
        };
        let shared = self.nodes[a].vars & self.nodes[b].vars;
        if shared == 0 {
            return Err("cartesian");
        }
        let lateral = linear || matches!(node.op, Op::Lateral(..));
        let (a, b) = if linear && !self.nodes[b].set.is_power_of_two() {
            (b, a)
        } else {
            (a, b)
        };
        self.id.push(if lateral { 'L' } else { 'H' });
        self.id.push('(');
        let left = self.build(a, linear)?;
        self.id.push(',');
        let right = self.build(b, linear)?;
        self.id.push(')');
        // The evaluator compiles children first. Only joins with a single
        // quad on the right can be executed as a correlated index lookup.
        if let Some(limits) = &mut self.thresholds
            && let Op::Scan(k) = self.nodes[b].op
        {
            let leaf = self.graph.leaves[k];
            // Compare one scan to repeated seeks. Discounts shared cache
            // hits across sections, without assuming every probe is free.
            let point = 12. * (leaf.sections.max(1) as f64).sqrt();
            // A small result after closing a cycle can have subjects
            // scattered across all SPO pages. Preserve the remote scan,
            // as in the search cost model, even with a small build.
            let input = self.nodes[a];
            let limit = if !lateral
                && leaf.gets > 0.
                && shared & leaf.s != 0
                && self.graph.cyclic(input.set, input.vars)
            {
                0
            } else {
                (leaf.rows / point).clamp(1., 1024.) as usize
            };
            limits.push_back((!lateral, limit));
        }
        if lateral {
            if !self.nodes[b].set.is_power_of_two() {
                return Err("lateral-scope");
            }
            Ok(G::lateral(left, right))
        } else {
            use std::fmt::Write;
            let _ = write!(self.id, "[{shared:x}]");
            let keys = self
                .graph
                .vars
                .iter()
                .enumerate()
                .filter(|(i, _)| shared & (1 << i) != 0)
                .map(|(_, v)| v.clone())
                .collect();
            Ok(G::join(
                left,
                right,
                JoinAlgorithm::HashBuildLeftProbeRight { keys },
            ))
        }
    }
}

fn compile(
    rd: &Reader,
    q: &Query,
    mode: Planner,
    metrics: &mut Planning,
    explain: bool,
) -> Eligible<G> {
    let normalized = if super::paths::Strategy::AnonymousNodes.enabled() {
        super::paths::normalize(q)
    } else {
        None
    };
    let q = normalized.as_ref().unwrap_or(q);
    let graph = Graph::extract(rd, q)?;
    metrics.cycle_edges = graph.cycle_edges.count_ones();
    metrics.value_hits = graph.leaves.iter().map(|l| l.value_hits).sum();
    metrics.unprofiled_leaves = graph.leaves.iter().filter(|l| l.unknown_rows > 0).count() as u32;
    let Query::Select { pattern, .. } = q else {
        return Err("shape");
    };
    let G::Project { inner, variables } = G::from(pattern) else {
        return Err("shape");
    };
    let mut raw = vec![];
    leaves(&inner, &mut raw)?;
    if raw.len() != graph.leaves.len() {
        return Err("shape");
    }
    let start = Instant::now();
    let fixed = (mode == Planner::Fixed)
        .then(|| stock_order(&inner, &raw))
        .transpose()?;
    let mut search = Search::new(&graph, rd, metrics);
    let best = search.run(mode, fixed.as_deref())?;
    let nodes = search.nodes;
    metrics.search_ns = start.elapsed().as_nanos() as u64;
    let mut lower = Lower {
        graph: &graph,
        leaves: raw,
        nodes: &nodes,
        seen: 0,
        id: String::new(),
        thresholds: matches!(mode, Planner::Hypergraph | Planner::HypergraphSwitch)
            .then_some(&mut metrics.thresholds),
        trace: explain.then_some(&mut metrics.estimates),
    };
    let plan = lower.build(best, mode == Planner::AdaptiveReordered)?;
    if lower.seen != graph.all {
        return Err("missing-leaf");
    }
    metrics.plan_id = lower.id;
    let node = nodes[best];
    metrics.est_rows = node.rows.ceil() as u64;
    metrics.est_peak_bytes = node.peak.ceil() as u64;
    metrics.est_gets = node.gets.ceil() as u64;
    metrics.est_bytes = node.bytes.ceil() as u64;
    Ok(G::Project {
        inner: Box::new(plan),
        variables,
    })
}

pub(crate) fn prepare(rd: &Reader, q: &Query, explain: bool) -> anyhow::Result<Option<G>> {
    let start = Instant::now();
    let mut stats = Planning {
        planner_requested: rd.planner.name(),
        ..Default::default()
    };
    let result = compile(rd, q, rd.planner, &mut stats, explain);
    rd.check_cancelled()?;
    stats.plan_ns = start.elapsed().as_nanos() as u64;
    if let Err(reason) = &result {
        stats.fallback_reason = Some(reason);
    }
    rd.stats.borrow_mut().planning = stats;
    Ok(result.ok())
}
