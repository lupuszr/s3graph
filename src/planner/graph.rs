//! Extract a connected BGP without touching RDF pages or changing cache recency.
use crate::{
    predicates::{Frequency, Match},
    query::MAX_SEEN,
    reader::Reader,
    routing::Scope,
};
use oxrdf::Variable;
use spargebra::{
    Query,
    algebra::GraphPattern as G,
    term::{NamedNodePattern as Name, TermPattern as T},
};

pub(super) type Eligible<T> = Result<T, &'static str>;

pub(super) fn bits(mut mask: u32) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(i)
    })
}

#[derive(Default, Clone, Copy)]
pub(super) struct Leaf {
    pub vars: u64,
    pub s: u64,
    pub o: u64,
    pub rows: f64,
    pub ndv: [f64; 2],
    pub gets: f64,
    pub bytes: f64,
    pub sections: usize,
    pub unknown_rows: u64,
    pub spo_pages: f64,
    pub value_hits: u32,
}
pub(super) struct Graph {
    pub leaves: Vec<Leaf>,
    pub vars: Vec<Variable>,
    pub incident: [u32; 64],
    pub all: u32,
    pub cycle_edges: u32,
}

#[derive(Default)]
struct Distribution {
    total: u64,
    max: u64,
}
impl Distribution {
    fn add(&mut self, n: u64) {
        self.total = self.total.saturating_add(n);
        self.max = self.max.max(n);
    }
    // The actual union may lie anywhere between the largest local count
    // and the sum. Avoid assuming either disjoint or identical dictionaries.
    fn midpoint(&self, rows: f64) -> f64 {
        ((self.total as f64 * self.max as f64).sqrt())
            .min(rows)
            .max(1.)
    }
}

impl Graph {
    fn variable(&mut self, term: &T, i: usize) -> Eligible<u64> {
        match term {
            T::Variable(v) => {
                let slot = self.vars.iter().position(|x| x == v).unwrap_or_else(|| {
                    self.vars.push(v.clone());
                    self.vars.len() - 1
                });
                if slot >= 64 {
                    return Err("variables");
                }
                self.incident[slot] |= 1u32 << i;
                Ok(1u64 << slot)
            }
            T::BlankNode(_) => Err("blank"),
            _ => Ok(0),
        }
    }

    // A connected subset has a cycle once its binary edges reach
    // the number of variables. Unary constraints add no such edge.
    pub fn cyclic(&self, set: u32, vars: u64) -> bool {
        bits(set)
            .filter(|&i| self.leaves[i].vars.count_ones() == 2)
            .count()
            >= vars.count_ones() as usize
    }

    // An edge participates in a cycle iff its endpoints remain
    // connected when that edge is removed. Exclude bridges and tails.
    fn find_cycle_edges(&self) -> u32 {
        let binary = bits(self.all)
            .filter(|&i| self.leaves[i].vars.count_ones() == 2)
            .fold(0u32, |mask, i| mask | (1 << i));
        if binary.count_ones() < self.vars.len() as u32 {
            return 0;
        }
        let mut cycles = 0;
        for i in bits(binary) {
            let edge = self.leaves[i];
            let mut reach = edge.s;
            let mut used = 1 << i;
            while reach & edge.o == 0 {
                let next = self.frontier(reach, used) & binary;
                if next == 0 {
                    break;
                }
                used |= next;
                for j in bits(next) {
                    reach |= self.leaves[j].vars;
                }
            }
            if reach & edge.o != 0 {
                cycles |= 1 << i;
            }
        }
        cycles
    }

    pub fn frontier(&self, mut vars: u64, used: u32) -> u32 {
        let mut neighbors = 0;
        while vars != 0 {
            neighbors |= self.incident[vars.trailing_zeros() as usize];
            vars &= vars - 1;
        }
        neighbors & !used
    }

    pub fn extract(rd: &Reader, q: &Query) -> Eligible<Self> {
        if rd.policy.union || q.dataset().is_some() {
            return Err("scope");
        }
        let Query::Select {
            pattern: G::Project { inner, .. },
            ..
        } = q
        else {
            return Err("shape");
        };
        let (body, scope) = match inner.as_ref() {
            G::Graph {
                name: Name::NamedNode(name),
                inner,
            } => {
                let id = rd.graph_id(name.as_str()).ok_or("missing-graph")?;
                (inner.as_ref(), Scope::One(Some(id)))
            }
            g => (g, Scope::One(None)),
        };
        let G::Bgp { patterns } = body else {
            return Err("shape");
        };
        let n = patterns.len();
        if n < 2 {
            return Err("single");
        }
        if n > 32 {
            return Err("width");
        }
        let mut graph = Self {
            leaves: Vec::with_capacity(n),
            vars: vec![],
            incident: [0; 64],
            cycle_edges: 0,
            all: u32::MAX >> (32 - n),
        };
        for (i, t) in patterns.iter().enumerate() {
            let Name::NamedNode(_) = &t.predicate else {
                return Err("predicate");
            };
            let s = graph.variable(&t.subject, i)?;
            let o = graph.variable(&t.object, i)?;
            if s == o {
                return Err("ground-or-repeated");
            }
            graph.leaves.push(Leaf {
                vars: s | o,
                s,
                o,
                ..Default::default()
            });
        }
        let use_values = matches!(
            rd.planner,
            super::Planner::Hypergraph | super::Planner::HypergraphStats
        );
        let mut seen = 1;
        let mut vars = graph.leaves[0].vars;
        while seen != graph.all {
            let next = graph.frontier(vars, seen);
            if next == 0 {
                return Err("disconnected");
            }
            seen |= next;
            for j in bits(next) {
                vars |= graph.leaves[j].vars;
            }
        }

        // One catalog lookup per distinct predicate, one pass over its
        // sections. Retain a separate estimate for every occurrence.
        for (i, t) in patterns.iter().enumerate() {
            if patterns[..i]
                .iter()
                .any(|prev| prev.predicate == t.predicate)
            {
                continue;
            }
            let term = t.predicate.to_string();
            let stats = rd.catalog.stats(&term);
            let postings = rd.catalog.lookup(&term);
            let constant = |x: &T| (!matches!(x, T::Variable(_))).then(|| x.to_string());
            let mut group = patterns
                .iter()
                .enumerate()
                .filter(|(_, other)| other.predicate == t.predicate)
                .map(|(j, other)| {
                    let pattern = [
                        constant(&other.subject),
                        Some(term.clone()),
                        constant(&other.object),
                    ];
                    let key = if use_values {
                        pattern[0]
                            .as_ref()
                            .or(pattern[2].as_ref())
                            .map(|x| crate::cardinality::value_key(&term, pattern[0].is_some(), x))
                    } else {
                        None
                    };
                    (
                        j,
                        pattern,
                        [Distribution::default(), Distribution::default()],
                        0u64,
                        key,
                    )
                })
                .collect::<Vec<_>>();
            for (segment, base) in rd.segments_for(scope, true) {
                if rd.check_cancelled().is_err() {
                    return Err("cancelled");
                }
                for (index, section) in rd.catalog.sections(segment).enumerate() {
                    let ord = base + index;
                    if matches!(
                        postings.as_ref().map(|p| p.section(ord)),
                        Some(Match::Absent)
                    ) {
                        continue;
                    }
                    let f = stats.as_ref().and_then(|a| a.find(ord as u32));
                    for (j, pattern, dist, upper, key) in &mut group {
                        if !section.matches(pattern, rd.policy.full) {
                            continue;
                        }
                        let leaf = &mut graph.leaves[*j];
                        let (count, subjects, objects, bytes) = match f {
                            Some(Frequency(_, n, s, o, bytes)) => (n, s, o, bytes),
                            None => {
                                // Older snapshots, incomplete indexes and exhausted
                                // statistics budgets can leave a posting unprofiled.
                                // Charge a full section even for a bound endpoint.
                                // This affects cost only, never membership.
                                leaf.unknown_rows =
                                    leaf.unknown_rows.saturating_add(section.triples);
                                if leaf.unknown_rows > crate::format::ROWS as u64
                                    && !super::paths::Strategy::EstimateUnknown.enabled()
                                {
                                    return Err("stats");
                                }
                                (section.triples, 1, 1, section.triples.saturating_mul(12))
                            }
                        };
                        *upper = upper.saturating_add(count);
                        leaf.sections += 1;
                        // The adaptive path still deduplicates full RDF terms.
                        // Translated BGP scans deduplicate ID pairs and can spill.
                        if rd.planner == super::Planner::AdaptiveReordered
                            && leaf.sections > 1
                            && !rd.memory.options.compact_seen
                            && rd.memory.options.workspace_bytes == 0
                            && *upper > MAX_SEEN as u64
                        {
                            return Err("dedup");
                        }
                        let rows = if let Some(n) = key.and_then(|k| rd.catalog.value_count(ord, k))
                        {
                            leaf.value_hits += 1;
                            n.min(count)
                        } else if leaf.s == 0 {
                            count.div_ceil(subjects)
                        } else if leaf.o == 0 {
                            count.div_ceil(objects)
                        } else {
                            count
                        };
                        leaf.rows += rows as f64;
                        dist[0].add(subjects.min(rows));
                        dist[1].add(objects.min(rows));
                        if rd.source.remote() && !rd.has_small(segment, section) {
                            let b = bytes as f64 * rows as f64 / count as f64;
                            let pages = rows.div_ceil(crate::format::ROWS as u64).max(1);
                            let ranges = if rd.policy.single || rd.policy.max_range_bytes == 0 {
                                pages as f64
                            } else {
                                (b / rd.policy.max_range_bytes as f64).ceil().max(1.)
                            };
                            // A probe with bound S and P searches across all SPO
                            // leaves, even if the POS run for P is very short.
                            leaf.spo_pages +=
                                section.triples.div_ceil(crate::format::ROWS as u64) as f64;
                            leaf.gets += ranges;
                            leaf.bytes += b;
                        }
                    }
                }
            }
            for (j, _, dist, _, _) in group {
                let leaf = &mut graph.leaves[j];
                // A fixed (S,P) or (P,O) has one distinct remaining term per
                // matching triple. For an unbound column that is unique in
                // every section, estimate disjoint keys across partitions.
                // This is a cost assumption, never a uniqueness constraint.
                leaf.ndv = dist.map(|d| {
                    if use_values && (leaf.s == 0 || leaf.o == 0 || d.total as f64 == leaf.rows) {
                        leaf.rows.max(1.)
                    } else {
                        d.midpoint(leaf.rows)
                    }
                });
                // Preserve a real scan even if the estimate is zero.
                leaf.rows = leaf.rows.max(1.);
            }
        }
        if rd.planner == super::Planner::Hypergraph {
            graph.cycle_edges = graph.find_cycle_edges();
        }
        Ok(graph)
    }

    // Compute once per subset in a canonical order. For each variable,
    // multiply the leaf cardinalities and divide by all but the smallest NDV.
    pub fn cardinality(&self, mask: u32) -> f64 {
        let mut minima = [0f64; 64];
        let mut rows = 1f64;
        let mut cycle_vars = 0u64;
        let mut cycle_support = f64::INFINITY;
        let mut vars = 0u64;
        for i in bits(mask) {
            let leaf = self.leaves[i];
            rows *= leaf.rows;
            vars |= leaf.vars;
            if self.cycle_edges & (1 << i) != 0 {
                cycle_vars |= leaf.vars;
                cycle_support = cycle_support.min(leaf.ndv[0]).min(leaf.ndv[1]);
            }
            for (var, n) in [(leaf.s, leaf.ndv[0]), (leaf.o, leaf.ndv[1])] {
                if var == 0 {
                    continue;
                }
                let prev = &mut minima[var.trailing_zeros() as usize];
                if *prev > 0. {
                    rows /= n.max(*prev);
                    *prev = prev.min(n);
                } else {
                    *prev = n
                }
            }
        }
        // Closing an already connected path tests correlated endpoints.
        // A uniform independence estimate can collapse to almost zero.
        // Temper it toward one match per distinct key of the narrowest
        // role. This is a risk estimate, not a lower bound on results.
        if cycle_vars != 0 && rows < cycle_support && self.cyclic(mask, vars) {
            for i in bits(mask & !self.cycle_edges) {
                let l = self.leaves[i];
                if l.vars.count_ones() == 1 && l.vars & cycle_vars != 0 {
                    cycle_support = cycle_support.min(l.rows);
                }
            }
            if rows < cycle_support {
                rows = (rows.max(1.) * cycle_support).sqrt();
            }
        }
        rows.clamp(1., 1e18)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_membership_excludes_bridges_tails_and_constants() {
        // Triangle, bridge, two parallel edges, tail, unary restriction.
        let edges = [
            (0, 1),
            (1, 2),
            (2, 0),
            (2, 3),
            (3, 4),
            (4, 3),
            (4, 5),
            (5, 6),
        ];
        let mut graph = Graph {
            leaves: vec![],
            vars: (0..6)
                .map(|i| Variable::new_unchecked(format!("x{i}")))
                .collect(),
            incident: [0; 64],
            cycle_edges: 0,
            all: 0,
        };
        for (i, (a, b)) in edges.into_iter().enumerate() {
            let s = 1 << a;
            let o = if b == 6 { 0 } else { 1 << b };
            graph.incident[a] |= 1 << i;
            if o != 0 {
                graph.incident[b] |= 1 << i;
            }
            graph.all |= 1 << i;
            graph.leaves.push(Leaf {
                s,
                o,
                vars: s | o,
                rows: 100.,
                ndv: [100., 100.],
                ..Default::default()
            });
        }
        graph.cycle_edges = graph.find_cycle_edges();
        assert_eq!(graph.cycle_edges, 0b0011_0111);
        assert_eq!(graph.cardinality(0b11), 100.);
        assert_eq!(graph.cardinality(0b111), 10.);
        // A full triangle with one open branch of a second cycle.
        assert_eq!(graph.cardinality(0b11111), 10.);
        graph.all = 0b1101_1011;
        assert_eq!(graph.find_cycle_edges(), 0);
    }

    #[test]
    fn only_binary_edges_close_a_connected_cycle() {
        let graph = Graph {
            leaves: [0b011, 0b110, 0b001, 0b101]
                .map(|vars| Leaf {
                    vars,
                    ..Default::default()
                })
                .to_vec(),
            vars: vec![],
            incident: [0; 64],
            cycle_edges: 0,
            all: 15,
        };
        assert!(!graph.cyclic(0b0111, 0b111));
        assert!(graph.cyclic(0b1011, 0b111));
        assert!(graph.cyclic(0b1111, 0b111));
    }
}
