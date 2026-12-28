//! Price a scan against a batch of dependent probes. Estimates never establish
//! membership. The executor can choose a hash join only on complete, bound input.
use super::Planner;
use crate::{
    predicates::{Frequency, Match},
    reader::Reader,
    routing::Scope,
};
use sparopt::algebra::{GraphPattern as G, GroundTermPattern as Term, NamedNodePattern as Name};

#[derive(Default, Clone, Copy)]
struct Access {
    rows: f64,
    scan: f64,
    probe: f64,
    sections: usize,
    anchored: bool,
    unknown: bool,
}

impl Reader {
    fn access(&self, op: &G) -> Option<Access> {
        let G::QuadPattern {
            subject,
            predicate: Name::NamedNode(p),
            object,
            graph_name: None,
        } = op
        else {
            return None;
        };
        let scope = if self.policy.union {
            Scope::All
        } else {
            Scope::One(None)
        };
        let pred = p.to_string();
        let constant = |v: &Term| (!matches!(v, Term::Variable(_))).then(|| v.to_string());
        let pat = [constant(subject), Some(pred.clone()), constant(object)];
        let fixed = pat[0].as_deref().or(pat[2].as_deref());
        let key = fixed.map(|v| crate::cardinality::value_key(&pred, pat[0].is_some(), v));
        let stats = self.catalog.stats(&pred);
        let posts = self.catalog.lookup(&pred);
        let mut cost = Access {
            anchored: fixed.is_some(),
            ..Default::default()
        };
        let mut cold = 0.;
        let mut scan_bytes = 0.;
        for (i, start) in self.segments_for(scope, true) {
            for (j, s) in self.catalog.sections(i).enumerate() {
                let ord = start + j;
                if matches!(posts.as_ref().map(|x| x.section(ord)), Some(Match::Absent))
                    || !s.matches(&pat, false)
                {
                    continue;
                }
                cost.sections += 1;
                let (rows, bytes) = match stats.as_ref().and_then(|v| v.find(ord as u32)) {
                    Some(Frequency(_, n, ns, no, bytes)) => {
                        let rows = if let Some(key) = key {
                            self.catalog.value_count(ord, key).unwrap_or_else(|| {
                                n.div_ceil(if pat[0].is_some() { ns } else { no })
                            })
                        } else {
                            n
                        };
                        (rows as f64, bytes as f64 * rows as f64 / n as f64)
                    }
                    None => {
                        // Older imports provide postings but no histograms.
                        // Permit a correlated anchor on one endpoint, never
                        // promote an unbounded unknown predicate to a hash scan.
                        cost.unknown = true;
                        let n = if fixed.is_some() {
                            (s.triples as f64).sqrt().ceil()
                        } else {
                            s.triples as f64
                        };
                        (n, n * 12.)
                    }
                };
                cost.rows += rows;
                if !self.has_small(i, s) {
                    cold += 1.;
                    scan_bytes += bytes.max(4096.);
                }
            }
        }
        // The external directory covers every graph, so a bound lookup can
        // reject sections before fetching their dictionary or POS directory.
        let routed = self.routing_eligible_for_cost(&pat, scope);
        let (route_bytes, route_gets) = if routed {
            self.routing_cost(if pat[0].is_some() { 0 } else { 1 }, fixed)
        } else {
            (0., 0.)
        };
        let gain = if routed && fixed.is_some() { 0.04 } else { 1. };
        let remote = self.source.remote();
        let range_us = if remote { 1000. } else { 6. };
        let bytes_us = if remote { 250. } else { 2000. };
        let open = cost.sections as f64 * 16.;
        cost.scan = cost.rows
            + open
            + (cold * range_us + scan_bytes / bytes_us) * gain
            + if routed && fixed.is_some() {
                route_bytes / bytes_us + range_us * route_gets
            } else {
                0.
            };
        cost.probe = 16.
            + open.sqrt()
            + if cold == 0. {
                0.
            } else if routed {
                range_us + route_bytes / bytes_us
            } else {
                range_us * cold.min(4.)
            };
        Some(cost)
    }

    pub(crate) fn can_price_join(&self) -> bool {
        self.optimizations.io_joins
            && self.interleaved.is_none()
            && self.routing_eligible_for_cost(
                &[None, None, None],
                if self.policy.union {
                    Scope::All
                } else {
                    Scope::One(None)
                },
            )
    }

    pub(crate) fn scan_threshold(&self, op: &G) -> Option<usize> {
        if !self.optimizations.cost_joins
            || self.planner != Planner::Hypergraph
            || self.policy.full
            || self.memory.options.workspace_bytes != 0
        {
            return None;
        }
        // For a one-variable RHS a complete, bound input admits an exact
        // existence join. Price it after consuming the left input, when
        // the actual keys, cache contents and remaining budget are known.
        if self.can_price_join()
            && let G::QuadPattern {
                subject, object, ..
            } = op
            && (matches!(subject, Term::Variable(_)) != matches!(object, Term::Variable(_)))
        {
            return Some(4);
        }
        let a = self.access(op)?;
        if !a.anchored && (a.unknown || a.rows > 100_000.) {
            return None;
        }
        // A constant already has a direct index prefix. Use a conservative
        // threshold to account for sparse matches and repeated cached keys.
        let threshold = (a.scan / a.probe).ceil().max(4.) as usize;
        (threshold < 8192).then_some(threshold)
    }
}

fn flatten<'a>(p: &'a G, leaves: &mut Vec<&'a G>) -> bool {
    match p {
        G::Lateral { left, right } | G::Join { left, right, .. } => {
            flatten(left, leaves) && flatten(right, leaves)
        }
        G::QuadPattern {
            predicate: Name::NamedNode(_),
            graph_name: None,
            ..
        } if leaves.len() < 32 => {
            leaves.push(p);
            true
        }
        _ => false,
    }
}

// Only reorder connected positive quad islands. Do not lift a condition
// across a filter, subquery, LIMIT, OPTIONAL, UNION or service boundary.
fn reorder(rd: &Reader, p: &G) -> Option<G> {
    let mut leaves = Vec::new();
    if !flatten(p, &mut leaves) || leaves.len() < 2 {
        return None;
    }
    let mut remaining = Vec::new();
    for leaf in leaves {
        let mut vars = vec![];
        leaf.lookup_used_variables(&mut |v| vars.push(v));
        if vars.is_empty() || (vars.len() == 2 && vars[0] == vars[1]) {
            return None;
        }
        remaining.push((leaf, rd.access(leaf)?, vars));
    }
    // Preserve the DP plan for unanchored joins. Unknown distributions
    // never justify an unconditional broad hash build.
    if !remaining.iter().any(|(_, a, _)| a.anchored) {
        return None;
    }
    // Section frequency is a poor proxy for the number of occurrences of
    // a particular value. Keep the original anchor order when we have no
    // value distribution, especially for common objects such as literals.
    let unknown_anchor = remaining.iter().any(|(_, a, _)| a.anchored && a.unknown);
    let mut bound = Vec::new();
    let mut plan = None;
    while !remaining.is_empty() {
        let pos = remaining
            .iter()
            .enumerate()
            .filter(|(_, (_, _, vars))| bound.is_empty() || vars.iter().any(|v| bound.contains(v)))
            .min_by(|(_, (_, a, _)), (_, (_, b, _))| {
                b.anchored.cmp(&a.anchored).then_with(|| {
                    if a.anchored && unknown_anchor {
                        std::cmp::Ordering::Equal
                    } else {
                        a.scan.total_cmp(&b.scan)
                    }
                })
            })?
            .0;
        let (leaf, _, vars) = remaining.remove(pos);
        bound.extend(vars);
        plan = Some(match plan {
            None => leaf.clone(),
            Some(left) => G::lateral(left, leaf.clone()),
        });
    }
    plan
}

fn order_islands(rd: &Reader, p: &mut G) {
    if matches!(p, G::Join { .. } | G::Lateral { .. })
        && let Some(plan) = reorder(rd, p)
    {
        *p = plan;
        rd.record(|m| m.cost_joins += 1);
        return;
    }
    match p {
        G::Project { inner, .. }
        | G::Group { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Extend { inner, .. }
        | G::Filter { inner, .. } => order_islands(rd, inner),
        G::Union { inner } => {
            for branch in inner {
                order_islands(rd, branch)
            }
        }
        G::Join { left, right, .. }
        | G::Lateral { left, right }
        | G::LeftJoin { left, right, .. } => {
            order_islands(rd, left);
            order_islands(rd, right)
        }
        _ => (),
    }
}

// Positive UNIONs can hide an inexpensive probe on an already-bound endpoint.
// Both inputs must be pure relations for exchanging the two sides to be safe.
fn positive(p: &G) -> bool {
    match p {
        G::QuadPattern {
            graph_name: None,
            predicate: Name::NamedNode(_),
            ..
        } => true,
        G::Lateral { left, right } | G::Join { left, right, .. } => {
            positive(left) && positive(right)
        }
        G::Union { inner } => inner.iter().all(positive),
        _ => false,
    }
}

fn variables(p: &G) -> Vec<oxrdf::Variable> {
    let mut vars = vec![];
    p.lookup_used_variables(&mut |v| {
        if !vars.contains(v) {
            vars.push(v.clone())
        }
    });
    vars
}

fn correlate(rd: &Reader, p: &mut G, outer: &[oxrdf::Variable]) {
    match p {
        G::Lateral { left, right } => {
            let bound = |x: &G| variables(x).iter().any(|v| outer.contains(v));
            if !outer.is_empty()
                && !bound(left)
                && bound(right)
                && positive(left)
                && positive(right)
            {
                std::mem::swap(left, right);
                rd.record(|m| m.correlated_joins += 1);
            }
            correlate(rd, left, outer);
            let mut known = outer.to_vec();
            known.extend(variables(left));
            correlate(rd, right, &known);
        }
        G::Union { inner } => {
            for branch in inner {
                correlate(rd, branch, outer)
            }
        }
        G::Join { left, right, .. } => {
            correlate(rd, left, outer);
            correlate(rd, right, outer);
        }
        G::Project { inner, .. }
        | G::Group { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Extend { inner, .. }
        | G::Filter { inner, .. } => correlate(rd, inner, &[]),
        _ => (),
    }
}

// A top-level DISTINCT needs only existence of a prefix once all its hidden
// variables are dead. Keep the sort variables until ORDER BY has run. REDUCED
// is a hint, so exceeding its memory allowance leaves the final DISTINCT exact.
fn reduce_prefix(rd: &Reader, p: &mut G, live: &[oxrdf::Variable], count: &mut usize) {
    let G::Lateral { left, right } = p else {
        return;
    };
    let mut required = live.to_vec();
    required.extend(variables(right));
    let all = variables(left);
    let kept = all
        .iter()
        .filter(|v| required.contains(v))
        .cloned()
        .collect::<Vec<_>>();
    reduce_prefix(rd, left, &kept, count);
    if *count < 2
        && kept.len() == 1
        && kept.len() < all.len()
        && matches!(left.as_ref(), G::Lateral { .. })
    {
        let inner = std::mem::replace(left.as_mut(), G::empty());
        **left = G::Reduced {
            inner: Box::new(G::Project {
                inner: Box::new(inner),
                variables: kept,
            }),
        };
        *count += 1;
        rd.record(|m| m.reduced_joins += 1);
    }
}

// Do not descend through Slice. Changing the sequence or removing
// duplicates before an unstable sort can change which tied row is returned.
pub(crate) fn refine(rd: &Reader, p: &mut G) {
    use sparopt::algebra::{Expression, OrderExpression as Order};
    order_islands(rd, p);
    correlate(rd, p, &[]);
    let G::Distinct { inner } = p else { return };
    let G::Project { inner, variables } = inner.as_mut() else {
        return;
    };
    let mut live = variables.clone();
    let mut p = inner.as_mut();
    if let G::OrderBy { inner, expression } = p {
        for key in expression {
            match key {
                Order::Asc(Expression::Variable(v)) | Order::Desc(Expression::Variable(v)) => {
                    live.push(v.clone())
                }
                _ => return,
            }
        }
        p = inner;
    }
    if positive(p) {
        reduce_prefix(rd, p, &live, &mut 0);
    }
}

/// Costs are estimates for choosing a physical operator. The normal read
/// path still accounts every range and enforces the actual query limits.
#[derive(Clone, Copy, Default)]
pub(crate) struct IoCost {
    pub reads: u64,
    pub bytes: u64,
}

impl IoCost {
    pub fn add(&mut self, bytes: u64) {
        self.reads = self.reads.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
    }

    fn fits(self, (reads, bytes): (u64, u64)) -> bool {
        self.reads <= reads && self.bytes <= bytes
    }

    fn prefer(self, alternative: Self, remaining: (u64, u64), remote: bool) -> bool {
        match (self.fits(remaining), alternative.fits(remaining)) {
            (true, false) => true,
            (false, true) => false,
            _ => self.price(remote) < alternative.price(remote),
        }
    }

    fn price(self, remote: bool) -> u64 {
        // Same latency and throughput model as access(), in equivalent bytes.
        self.bytes.saturating_add(
            self.reads
                .saturating_mul(if remote { 250_000 } else { 12_000 }),
        )
    }
}

/// The fixed-endpoint route has already been charged to both plans.
pub(crate) struct JoinPrice {
    pub routing: IoCost,
    pub rdf: IoCost,
    pub prefix: IoCost,
    pub available: (u64, u64),
}

impl JoinPrice {
    fn probes(&self) -> IoCost {
        IoCost {
            reads: self.routing.reads.saturating_add(self.rdf.reads),
            bytes: self.routing.bytes.saturating_add(self.rdf.bytes),
        }
    }

    fn remaining_prefix(&self, remaining: (u64, u64)) -> IoCost {
        // Opening the first directory already spent part of the prefix
        // estimate. Do not count it a second time against the live limits.
        IoCost {
            reads: self
                .prefix
                .reads
                .saturating_sub(self.available.0.saturating_sub(remaining.0)),
            bytes: self
                .prefix
                .bytes
                .saturating_sub(self.available.1.saturating_sub(remaining.1)),
        }
    }

    pub fn prefer_probes(&self, rd: &Reader) -> bool {
        let remaining = rd.remaining_io();
        self.probes().prefer(
            self.remaining_prefix(remaining),
            remaining,
            rd.source.remote(),
        )
    }

    /// The first available directory provides a width sample before the
    /// first leaf fetch. Ignore both boundary leaves. Allow one additional
    /// random dictionary check per full interior leaf, capped by unbound
    /// blocks per section. Adjacent index leaves can share a range GET.
    pub fn widen(&mut self, leaves: usize, blocks: u64, sections: usize, bytes: u64) {
        let extra = (leaves.saturating_sub(2) as u64)
            .min(blocks)
            .saturating_mul(sections as u64);
        self.prefix.reads = self.prefix.reads.saturating_add(extra);
        self.prefix.bytes = self
            .prefix
            .bytes
            .saturating_add(extra.saturating_mul(bytes));
    }

    pub fn record(&self, rd: &Reader, probe: bool, wide: bool) {
        let remaining = rd.remaining_io();
        let probes = self.probes();
        rd.record(|m| {
            m.io_estimated_routing_reads += self.routing.reads;
            m.io_estimated_rdf_reads += self.rdf.reads;
            m.io_estimated_prefix_reads += self.prefix.reads;
            m.io_rdf_switches += u64::from(
                !probe
                    && self
                        .routing
                        .prefer(self.prefix, self.available, rd.source.remote()),
            );
            m.io_wide_switches += u64::from(wide);
            m.io_budget_choices += u64::from(
                !probes.fits(remaining) || !self.remaining_prefix(remaining).fits(remaining),
            );
            m.io_probes += u64::from(probe);
            m.io_semijoins += u64::from(!probe);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{IoCost, JoinPrice};

    #[test]
    fn measured_prefix_width_can_reverse_a_decision_before_fetching_leaves() {
        let mut price = JoinPrice {
            routing: IoCost {
                reads: 2,
                bytes: 200,
            },
            rdf: IoCost {
                reads: 12,
                bytes: 1200,
            },
            prefix: IoCost {
                reads: 10,
                bytes: 1000,
            },
            available: (20, 2000),
        };
        let remaining = (17, 1700);
        assert!(price.routing.prefer(price.prefix, price.available, true));
        assert!(!price.probes().prefer(price.prefix, price.available, true));
        price.widen(2, 8, 4, 100);
        assert_eq!(price.remaining_prefix(remaining).reads, 7);
        price.widen(12, 3, 4, 100);
        let revised = price.remaining_prefix(remaining);
        assert_eq!((revised.reads, revised.bytes), (19, 1900));
        assert!(price.probes().prefer(revised, remaining, true));
    }

    #[test]
    fn compare_request_latency_and_transfer_under_both_limits() {
        let many = IoCost {
            reads: 10,
            bytes: 10_000,
        };
        let few = IoCost {
            reads: 1,
            bytes: 250_000,
        };
        let enough = (20, 1_000_000);
        assert!(few.prefer(many, enough, true));
        assert!(many.prefer(few, enough, false));
        assert!(!few.prefer(many, (20, 249_999), true));
        assert!(!many.prefer(few, (9, 1_000_000), false));
        // A cache hit does not spend any remaining budget.
        assert!(IoCost::default().prefer(few, (0, 0), true));
    }
}
