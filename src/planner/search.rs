//! Connected-subset search. Every node contains only arena indices and
//! aggregate estimates. Only the selected plan is lowered into algebra.
use super::{
    Planner, Planning,
    graph::{Eligible, Graph, bits},
};
use crate::reader::Reader;

const MAX_CANDIDATES: u32 = 20_000;
const MAX_DP: usize = 10;
const FRONTIER: usize = 3;
const MAX_BUILD: f64 = 128. * 1024. * 1024.;

#[derive(Clone, Copy, Debug)]
pub(super) enum Op {
    Scan(usize),
    Hash(usize, usize),
    Lateral(usize, usize),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Node {
    pub op: Op,
    pub set: u32,
    pub vars: u64,
    pub rows: f64,
    pub peak: f64,
    pub gets: f64,
    pub bytes: f64,
    cost: f64,
    first: f64,
}

#[derive(Default, Copy, Clone)]
struct State {
    ids: [usize; FRONTIER],
    len: usize,
}

impl State {
    fn ids(&self) -> &[usize] {
        &self.ids[..self.len]
    }
    fn insert(&mut self, id: usize, nodes: &[Node]) {
        let new = nodes[id];
        let mut next = State::default();
        for &old in self.ids() {
            if nodes[old].dominates(new) {
                return;
            }
            if !new.dominates(nodes[old]) {
                next.ids[next.len] = old;
                next.len += 1;
            }
        }
        let pos = next.ids().partition_point(|&i| !new.better(nodes[i]));
        if pos < FRONTIER {
            next.ids[pos..].rotate_right(1);
            next.ids[pos] = id;
            next.len = (next.len + 1).min(FRONTIER);
        }
        *self = next;
    }
}
impl Node {
    fn better(self, b: Self) -> bool {
        self.cost
            .total_cmp(&b.cost)
            .then(self.peak.total_cmp(&b.peak))
            .then(self.first.total_cmp(&b.first))
            .is_lt()
    }
    fn dominates(self, b: Self) -> bool {
        self.cost <= b.cost && self.peak <= b.peak && self.first <= b.first
    }
}

// Relative work in microseconds, with independent remote ranges grouped
// into waves. Bound probes are sequential. Estimates never drop solutions.
fn remote(gets: f64, bytes: f64) -> f64 {
    (gets / crate::reader::BATCH as f64).ceil() * 1000. + bytes / 250.
}

pub(super) struct Search<'a> {
    graph: &'a Graph,
    pub nodes: Vec<Node>,
    pub counts: &'a mut Planning,
    reader: &'a Reader,
}

impl<'a> Search<'a> {
    pub fn new(graph: &'a Graph, reader: &'a Reader, counts: &'a mut Planning) -> Self {
        let nodes = graph
            .leaves
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let start = 16. * l.sections.max(1) as f64 + remote(l.gets, l.bytes);
                Node {
                    op: Op::Scan(i),
                    set: 1 << i,
                    vars: l.vars,
                    rows: l.rows,
                    peak: 0.,
                    cost: start + l.rows,
                    first: start,
                    gets: l.gets,
                    bytes: l.bytes,
                }
            })
            .collect();
        Self {
            graph,
            nodes,
            reader,
            counts,
        }
    }

    fn join(&mut self, a: usize, b: usize, rows: f64, lateral: bool) -> Option<Node> {
        self.counts.candidates += 1;
        let (l, r) = (self.nodes[a], self.nodes[b]);
        let keys = l.vars & r.vars;
        debug_assert!(keys != 0 && l.set & r.set == 0);
        let mut node = Node {
            op: Op::Hash(a, b),
            set: l.set | r.set,
            vars: l.vars | r.vars,
            rows,
            cost: l.cost + r.cost + 0.28 * l.rows + 0.06 * r.rows + 0.12 * rows,
            first: l.cost + r.first + 0.28 * l.rows,
            peak: l.peak,
            gets: l.gets + r.gets,
            bytes: l.bytes + r.bytes,
        };
        if lateral {
            let Op::Scan(i) = r.op else { return None };
            let leaf = self.graph.leaves[i];
            let per_probe = if keys == r.vars {
                1.
            } else if keys & leaf.s != 0 {
                r.rows / leaf.ndv[0]
            } else {
                r.rows / leaf.ndv[1]
            };
            let point = 16. * leaf.sections.max(1) as f64 + per_probe;
            let (misses, transferred) = if leaf.gets == 0. {
                (0., 0.)
            } else if keys & leaf.s != 0 && self.reader.planner != Planner::PosEstimate {
                // The average NDV model treats keys as independent. After
                // closing a cycle that can severely undercount remote seeks.
                // Stress the estimate toward the largest input on a log scale.
                let mut largest = l.rows;
                for k in bits(l.set) {
                    let input = self.graph.leaves[k];
                    largest = largest.max(input.rows);
                }
                let probes = if self.graph.cyclic(l.set, l.vars) {
                    (l.rows * largest).sqrt()
                } else {
                    l.rows
                };
                let ranges = probes.min(leaf.spo_pages).max(1.);
                (ranges, ranges * 32768.)
            } else {
                let ranges = l
                    .rows
                    .min((leaf.rows / crate::format::ROWS as f64).ceil())
                    .max(1.);
                (ranges, leaf.bytes.min(ranges * 32768.))
            };
            node.op = Op::Lateral(a, b);
            node.cost = l.cost + l.rows * point + 0.12 * rows + misses * 1000. + transferred / 250.;
            node.first = l.first + point + remote(misses.min(1.), transferred.min(32768.));
            node.gets = l.gets + misses;
            node.bytes = l.bytes + transferred;
        } else {
            // spareval materializes RDF terms on the left. Its table stays
            // alive during the right iterator. Budget for payload and slack.
            let build = l.rows * (256. + 160. * f64::from(l.vars.count_ones()));
            node.peak = build + l.peak.max(r.peak);
            if node.peak > MAX_BUILD {
                return None;
            }
        }
        if self.graph.cycle_edges != 0 && node.set & self.graph.cycle_edges != 0 {
            // Charge a broad unary restriction applied before joining
            // the other relation on its variable. A selective predicate
            // can still save enough downstream work to be worthwhile.
            for (unary, other) in [(l, r), (r, l)] {
                if unary.vars.count_ones() != 1 {
                    continue;
                }
                let incident = self.graph.incident[unary.vars.trailing_zeros() as usize]
                    & self.graph.cycle_edges;
                if incident & other.set == 0 || incident & !other.set == 0 {
                    continue;
                }
                node.cost += unary.rows.min(other.rows);
            }
        }
        Some(node)
    }

    fn alternatives(&mut self, a: usize, b: usize, rows: f64, reverse: bool) -> [Option<Node>; 4] {
        [
            self.join(a, b, rows, false),
            self.join(b, a, rows, false),
            self.join(a, b, rows, true),
            if reverse {
                self.join(b, a, rows, true)
            } else {
                None
            },
        ]
    }

    fn chain(&mut self, start: usize, order: Option<&[usize]>) -> Eligible<usize> {
        let mut root = start;
        for step in 1..self.graph.leaves.len() {
            if self.reader.check_cancelled().is_err() {
                return Err("cancelled");
            }
            let left = self.nodes[root];
            let mut next = self.graph.frontier(left.vars, left.set);
            if let Some(sequence) = order {
                next &= 1 << sequence[step]
            }
            let mut best = None;
            for right in bits(next) {
                let rows = self.graph.cardinality(left.set | 1 << right);
                for n in self
                    .alternatives(root, right, rows, false)
                    .into_iter()
                    .flatten()
                {
                    if best.is_none_or(|old| n.better(old)) {
                        best = Some(n)
                    }
                }
            }
            root = self.nodes.len();
            self.nodes.push(best.ok_or("memory")?);
        }
        Ok(root)
    }

    pub fn run(&mut self, mode: Planner, fixed: Option<&[usize]>) -> Eligible<usize> {
        if let Some(order) = fixed {
            self.counts.search_mode = "fixed";
            return self.chain(order[0], Some(order));
        }
        let n = self.graph.leaves.len();
        let mut starts: Vec<_> = (0..n).collect();
        starts.sort_by(|&a, &b| self.nodes[a].cost.total_cmp(&self.nodes[b].cost));
        let mut best = self.chain(starts[0], None)?;
        for &start in starts.iter().skip(1).take(2) {
            if self.nodes[start].cost > self.nodes[starts[0]].cost * 1.05 {
                break;
            }
            let other = self.chain(start, None)?;
            if self.nodes[other].better(self.nodes[best]) {
                best = other
            }
        }
        self.counts.search_mode = "greedy";
        if n > MAX_DP || mode == Planner::Greedy {
            return Ok(best);
        }
        let linear = matches!(mode, Planner::LeftDp | Planner::AdaptiveReordered);
        let mut memo = vec![State::default(); 1 << n];
        for i in 0..n {
            memo[1 << i].insert(i, &self.nodes)
        }
        self.counts.states = n;
        // Numeric subset order visits both children before the parent.
        for set in 3..=self.graph.all {
            if set.is_power_of_two() {
                continue;
            }
            if self.reader.check_cancelled().is_err() {
                return Err("cancelled");
            }
            let rows = self.graph.cardinality(set);
            let mut state = State::default();
            let mut a = (set - 1) & set;
            while a != 0 {
                let b = set ^ a;
                if a & 1u32.wrapping_shl(set.trailing_zeros()) != 0
                    && (!linear || a.is_power_of_two() || b.is_power_of_two())
                {
                    for &i in memo[a as usize].ids() {
                        for &j in memo[b as usize].ids() {
                            if self.nodes[i].vars & self.nodes[j].vars == 0 {
                                continue;
                            }
                            if self.counts.candidates + 4 > MAX_CANDIDATES {
                                self.counts.search_mode = "greedy-cap";
                                return Ok(best);
                            }
                            for node in self.alternatives(i, j, rows, true).into_iter().flatten() {
                                let id = self.nodes.len();
                                self.nodes.push(node);
                                state.insert(id, &self.nodes);
                            }
                        }
                    }
                }
                a = (a - 1) & set;
            }
            if state.len > 0 {
                memo[set as usize] = state;
                self.counts.states += 1;
            }
        }
        self.counts.search_mode = if linear { "left-dp" } else { "dp" };
        if let Some(&id) = memo[self.graph.all as usize].ids().first()
            && self.nodes[id].better(self.nodes[best])
        {
            best = id;
        }
        Ok(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::Database;
    use spargebra::SparqlParser;

    // Enumerate ordered binary trees without memoization or dominance pruning.
    // Keep lateral constraints and orientation separate from the DP recurrence.
    fn exhaustive(s: &mut Search<'_>, set: u32) -> Vec<usize> {
        if set.is_power_of_two() {
            return vec![set.trailing_zeros() as usize];
        }
        let rows = s.graph.cardinality(set);
        let mut result = Vec::new();
        for a in 1..set {
            if a & !set != 0 {
                continue;
            }
            let b = set ^ a;
            let left = exhaustive(s, a);
            let right = exhaustive(s, b);
            for i in left {
                for &j in &right {
                    if s.nodes[i].vars & s.nodes[j].vars == 0 {
                        continue;
                    }
                    for lateral in [false, true] {
                        if lateral && !b.is_power_of_two() {
                            continue;
                        }
                        if let Some(node) = s.join(i, j, rows, lateral) {
                            result.push(s.nodes.len());
                            s.nodes.push(node);
                        }
                    }
                }
            }
        }
        result
    }

    #[test]
    fn compare_with_all_connected_trees() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Database::local(tmp.path())?;
        db.update(
            "rows",
            "INSERT DATA { <urn:a> <urn:p> <urn:b>, <urn:c> . <urn:b> <urn:p> <urn:c> . }",
        )?;
        let snap = db.snapshot(None)?;
        let rd = &snap.reader;
        let mut body = String::new();
        for i in 0..6 {
            body.push_str(&format!("?v{i} <urn:p> ?v{} . ", i + 1));
            if i == 0 {
                continue;
            }
            let q = SparqlParser::new().parse_query(&format!("SELECT * WHERE {{ {body} }}"))?;
            let graph = Graph::extract(rd, &q).unwrap();
            let mut stats = Planning::default();
            let mut s = Search::new(&graph, rd, &mut stats);
            let idx = s.run(Planner::Hypergraph, None).unwrap();
            let best = s.nodes[idx];
            let alternatives = exhaustive(&mut s, graph.all);
            let min = alternatives
                .iter()
                .map(|&i| s.nodes[i].cost)
                .reduce(f64::min)
                .unwrap();
            assert_eq!(best.cost, min, "{i}");
        }
        assert_eq!(rd.metrics().reads, 0);
        Ok(())
    }

    #[test]
    fn bounded_arena_and_safe_estimates() {
        // Vec can double once after passing 16,384 elements.
        assert!(32_768 * size_of::<Node>() + (1 << MAX_DP) * size_of::<State>() <= 4 << 20);
        let g = Graph {
            leaves: vec![
                super::super::graph::Leaf {
                    rows: u64::MAX as f64,
                    ndv: [1., 1.],
                    ..Default::default()
                };
                32
            ],
            vars: vec![],
            incident: [0; 64],
            cycle_edges: 0,
            all: u32::MAX,
        };
        assert_eq!(g.cardinality(u32::MAX), 1e18);
    }
}
