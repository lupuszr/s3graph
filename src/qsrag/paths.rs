//! Rank topic-rooted chains without enumerating every walk through the graph.
use super::{Features, Selection, model::cosine};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, VecDeque},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ranking {
    /// Unmodified QR-GAT ranking.
    Triples,
    /// Combine question–predicate cosine and QR-GAT, still selecting independent triples.
    Hybrid,
    /// Select paths with only QR-GAT as the edge signal.
    LogitPaths,
    /// Select paths with both signals, scoring only newly emitted suffixes.
    Paths,
    /// Compare complete topic-to-terminal chains with a branching cost.
    Chains,
    /// Discount repeated predicate/object claims when selecting suffixes.
    DiversePaths,
    /// Compare complete chains and discount repeated claims.
    DiverseChains,
    /// Choose one path strategy from the raw, gated QR-GAT shortlist.
    #[default]
    AdaptivePaths,
}

/// A decision uses only the evidence budget and the shortlisted RDF IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RankingDecision {
    pub chosen: Ranking,
    pub budget: usize,
    /// Number of raw scores inspected for repetition, including fixed-budget lookahead.
    pub inspected: usize,
    pub eligible: usize,
    /// Occurrences beyond the first for non-topic predicate/object pairs.
    pub repeats: usize,
    pub largest_group: usize,
}

impl RankingDecision {
    const MIN_BUDGET: usize = 50;

    fn decide(f: &Features<'_>, shortlist: &[usize], budget: usize, eligible: usize) -> Self {
        let mut inspected = 0;
        let mut groups = HashMap::new();
        let mut repeats = 0;
        let mut largest_group = 0;
        for &i in shortlist {
            // A majority inside k may be a small cluster right at the cutoff.
            // Require it to persist over a second window. If that prefix is
            // nearly unique, look deeper for repeats that packing can pull in.
            if inspected >= budget.saturating_mul(2) && repeats >= 2 {
                break;
            }
            inspected += 1;
            let [s, p, o] = f.triples[i];
            if f.topics[s] || f.topics[o] {
                continue;
            }
            let count = groups.entry((p, o)).or_insert(0usize);
            *count += 1;
            repeats += usize::from(*count > 1);
            largest_group = largest_group.max(*count);
        }
        // Small samples gave unreliable crowding signals. Preserve direct
        // evidence when no filtering is needed or there is just one repeat.
        let chosen = if budget < Self::MIN_BUDGET || budget == eligible || repeats < 2 {
            Ranking::Paths
        } else if largest_group > inspected / 2 {
            Ranking::Chains
        } else {
            Ranking::DiversePaths
        };
        Self {
            chosen,
            budget,
            inspected,
            eligible,
            repeats,
            largest_group,
        }
    }
}

pub(super) struct Ranked {
    pub selected: Vec<usize>,
    pub routes: Vec<Route>,
    pub decision: Option<RankingDecision>,
}

/// Scores are relative to this candidate graph. Ranks and positions start at one.
#[derive(Serialize, Debug)]
pub struct Rerank {
    /// Combined edge score after the optional repeated-claim discount.
    pub edge_score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_rank: Option<usize>,
    pub score: f64,
    /// Previous edge of the route, addressed by its original QR-GAT rank.
    pub parent_rank: Option<usize>,
    /// Zero for independent triples and disconnected fallback edges.
    pub hops: usize,
    /// Position in the returned evidence, or null if excluded.
    pub position: Option<usize>,
    /// Terminal of the suffix that brought this triple into the result.
    pub terminal_rank: Option<usize>,
    /// Priority of the winning suffix or complete chain at admission.
    pub gain: Option<f64>,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Route {
    edge: f64,
    repeat_rank: usize,
    total: f64,
    admitted: Option<(usize, f64)>,
    parent: Option<usize>,
    hops: usize,
}

impl Route {
    pub(super) fn explain(&self, ranks: &[usize], position: Option<usize>) -> Rerank {
        Rerank {
            edge_score: self.edge,
            repeat_rank: (self.repeat_rank != 0).then_some(self.repeat_rank),
            score: self.total,
            parent_rank: self.parent.map(|e| ranks[e]),
            hops: self.hops,
            position,
            terminal_rank: self.admitted.map(|(end, _)| ranks[end]),
            gain: self.admitted.map(|(_, gain)| gain),
        }
    }
}

impl Ranking {
    /// Choose independent path-ranking options. Both off reproduces `Paths`.
    pub fn paths(whole_chains: bool, diversify: bool) -> Self {
        match (whole_chains, diversify) {
            (false, false) => Self::Paths,
            (true, false) => Self::Chains,
            (false, true) => Self::DiversePaths,
            (true, true) => Self::DiverseChains,
        }
    }

    /// Select unique input indices in evidence order, using the same budget and
    /// eligibility gate as the original selector. No extra model calls.
    pub fn select(
        self,
        f: &Features<'_>,
        logits: &[f32],
        selection: Selection,
    ) -> Result<Vec<usize>> {
        Ok(self.rank(f, logits, selection)?.selected)
    }

    /// Return the selected positions and the routing statistics, if requested.
    pub fn select_with_decision(
        self,
        f: &Features<'_>,
        logits: &[f32],
        selection: Selection,
    ) -> Result<(Vec<usize>, Option<RankingDecision>)> {
        let result = self.rank(f, logits, selection)?;
        Ok((result.selected, result.decision))
    }

    pub(super) fn rank(
        self,
        f: &Features<'_>,
        logits: &[f32],
        selection: Selection,
    ) -> Result<Ranked> {
        ensure!(
            f.triples.len() == logits.len(),
            "expected one logit per triple"
        );
        // Keep the already sorted tail available to the fixed-budget router.
        // The mass-based selection already follows the score distribution.
        let (baseline, budget) = match (self, selection) {
            (Self::AdaptivePaths, Selection::TopK(k)) if k >= RankingDecision::MIN_BUDGET => {
                let probe = selection.eligible_order(logits)?;
                let budget = k.min(probe.len());
                (probe, budget)
            }
            _ => {
                let selected = selection.select(logits)?;
                let budget = selected.len();
                (selected, budget)
            }
        };
        if self == Self::Triples || logits.is_empty() {
            return Ok(Ranked {
                selected: baseline,
                routes: Vec::new(),
                decision: (self == Self::AdaptivePaths)
                    .then(|| RankingDecision::decide(f, &[], 0, 0)),
            });
        }
        ensure!(
            f.topics.len() == f.nodes.len() && f.topics.contains(&true),
            "invalid topic flags"
        );
        let mut ids = Vec::new();
        for (i, &[s, p, o]) in f.triples.iter().enumerate() {
            ensure!(
                s < f.topics.len() && o < f.topics.len() && p < f.relations.len(),
                "invalid QR-GAT triple index"
            );
            if selection.eligible(logits[i]) {
                ids.push(i);
            }
        }
        let decision = (self == Self::AdaptivePaths)
            .then(|| RankingDecision::decide(f, &baseline, budget, ids.len()));
        let mode = decision.map_or(self, |d| d.chosen);
        let mut routes = vec![Route::default(); logits.len()];
        if ids.is_empty() {
            return Ok(Ranked {
                selected: baseline,
                routes,
                decision,
            });
        }
        add_standardized(&mut routes, &ids, |i| f64::from(logits[i]));
        if mode != Self::LogitPaths {
            let mut similarities = Vec::with_capacity(f.relations.len());
            for relation in f.relations {
                ensure!(
                    relation.len() == f.question.len(),
                    "embedding dimension mismatch"
                );
                let value = cosine(f.question, relation);
                ensure!(value.is_finite(), "invalid predicate cosine");
                similarities.push(value);
            }
            add_standardized(&mut routes, &ids, |i| similarities[f.triples[i][1]]);
        }
        if matches!(mode, Self::DiversePaths | Self::DiverseChains) {
            discount_repeats(f, &ids, &mut routes);
        }
        for &e in &ids {
            routes[e].total = routes[e].edge;
        }
        if mode == Self::Hybrid {
            ids.sort_by(|&a, &b| routes[b].edge.total_cmp(&routes[a].edge));
            ids.truncate(budget);
            return Ok(Ranked {
                selected: ids,
                routes,
                decision,
            });
        }
        let whole = matches!(mode, Self::Chains | Self::DiverseChains);
        link(f, &ids, &mut routes, whole);
        Ok(Ranked {
            selected: pack(&ids, &mut routes, budget, whole),
            routes,
            decision,
        })
    }
}

// Many unrelated subjects can share a property and value. Give the first
// occurrence full credit, then divide each repeat's exponential weight by
// its ordinal. Use exact RDF IDs, including language and datatype identity.
// Keep every edge eligible, since the repeated fact may be a useful bridge.
fn discount_repeats(f: &Features<'_>, ids: &[usize], routes: &mut [Route]) {
    let mut order = ids.to_vec();
    let direct = |e: usize| {
        let [s, _, o] = f.triples[e];
        f.topics[s] || f.topics[o]
    };
    order.sort_unstable_by(|&a, &b| {
        direct(b)
            .cmp(&direct(a))
            .then_with(|| routes[b].edge.total_cmp(&routes[a].edge))
            .then_with(|| a.cmp(&b))
    });
    let mut counts = HashMap::new();
    for e in order {
        let [_, p, o] = f.triples[e];
        let count = counts.entry((p, o)).or_insert(0usize);
        *count += 1;
        routes[e].repeat_rank = *count;
        routes[e].edge -= (*count as f64).ln();
    }
}

// Center the two signals independently over eligible edges. A constant
// signal carries no ranking information and adds nothing to a longer path.
fn add_standardized(routes: &mut [Route], ids: &[usize], value: impl Fn(usize) -> f64) {
    let n = ids.len() as f64;
    let origin = value(ids[0]);
    let mean = ids.iter().map(|&i| value(i) - origin).sum::<f64>() / n;
    let centered = |i| (value(i) - origin) - mean;
    let std = (ids.iter().map(|&i| centered(i).powi(2)).sum::<f64>() / n).sqrt();
    if std > 0. {
        for &i in ids {
            routes[i].edge += centered(i) / std;
        }
    }
}

// Multi-source BFS finalizes all parents at distance d before expanding d+1.
// A route to an edge uses the highest-scoring shortest prefix to either
// endpoint. Original RDF directions are never changed in the evidence.
fn link(f: &Features<'_>, ids: &[usize], routes: &mut [Route], whole: bool) {
    let mut adj = vec![Vec::new(); f.topics.len()];
    for &e in ids {
        let [a, _, b] = f.triples[e];
        adj[a].push((e, b));
        if a != b {
            adj[b].push((e, a));
        }
    }
    let mut queue = VecDeque::new();
    let mut depth = vec![usize::MAX; adj.len()];
    let mut best = vec![None::<usize>; adj.len()];
    for (v, &topic) in f.topics.iter().enumerate() {
        if topic {
            depth[v] = 0;
            queue.push_back(v);
        }
    }
    while let Some(v) = queue.pop_front() {
        // One route through a high-degree junction is weaker evidence than
        // a route through a single continuation. Exclude the arrival edge.
        // The seed is given, so its degree never penalizes a direct answer.
        let prefix = best[v].map_or(0., |e| {
            let cost = if whole {
                (adj[v].len().saturating_sub(1).max(1) as f64).ln()
            } else {
                0.
            };
            routes[e].total - cost
        });
        let hops = depth[v] + 1;
        for &(e, w) in &adj[v] {
            if depth[w] < depth[v] {
                continue;
            }
            let route = &mut routes[e];
            let total = prefix + route.edge;
            if route.hops == 0 || total > route.total {
                route.parent = best[v];
                route.total = total;
                route.hops = hops;
            }
            if depth[w] == usize::MAX {
                depth[w] = hops;
                queue.push_back(w);
            }
            if depth[w] == hops
                && best[w].is_none_or(|prev| {
                    total > routes[prev].total || (total == routes[prev].total && e < prev)
                })
            {
                best[w] = Some(e);
            }
        }
    }
}

/// One live heap entry per disjoint subtree of the remaining prefix forest.
#[derive(Clone, Copy)]
struct Suffix {
    root: usize,
    end: usize,
    cost: usize,
    gain: f64,
}

impl PartialEq for Suffix {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Suffix {}
impl Ord for Suffix {
    fn cmp(&self, other: &Self) -> Ordering {
        // Each terminal belongs to exactly one active subtree. Ties keep input order.
        self.gain
            .total_cmp(&other.gain)
            .then_with(|| other.end.cmp(&self.end))
    }
}
impl PartialOrd for Suffix {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn pack(ids: &[usize], routes: &mut [Route], budget: usize, whole: bool) -> Vec<usize> {
    let mut children = vec![Vec::new(); routes.len()];
    let mut disconnected = Vec::new();
    for &e in ids {
        if let Some(parent) = routes[e].parent {
            children[parent].push(e);
        } else if routes[e].hops == 0 {
            disconnected.push(e);
        }
    }

    // Walk only the newly exposed subtree. Reuse one stack even for a deep chain.
    let mut stack = Vec::new();
    let mut best = |root: usize, limit: usize| {
        let mut winner = Suffix {
            root,
            end: root,
            cost: 1,
            gain: if whole {
                routes[root].total
            } else {
                routes[root].edge
            },
        };
        stack.push(winner);
        while let Some(path) = stack.pop() {
            winner = winner.max(path);
            if path.cost < limit {
                for &child in &children[path.end] {
                    stack.push(Suffix {
                        root,
                        end: child,
                        cost: path.cost + 1,
                        gain: if whole {
                            routes[child].total
                        } else {
                            path.gain + routes[child].edge
                        },
                    });
                }
            }
        }
        winner
    };

    let mut queue: BinaryHeap<_> = ids
        .iter()
        .copied()
        .filter(|&e| routes[e].hops == 1)
        .map(|e| best(e, budget))
        .collect();
    let mut selected = Vec::with_capacity(budget);
    let mut choices = Vec::new();
    while selected.len() < budget {
        let Some(winner) = queue.pop() else { break };
        let remaining = budget - selected.len();
        if winner.cost > remaining {
            // The former maximum is an upper bound. Revisit this subtree only
            // if it could still beat all the other paths in the queue.
            queue.push(best(winner.root, remaining));
            continue;
        }
        let start = selected.len();
        let mut e = winner.end;
        let mut next = None;
        loop {
            selected.push(e);
            if remaining > winner.cost {
                // Pay for each shared prefix once. Only the whole-chain
                // variant retains its context when ranking the siblings.
                for &child in &children[e] {
                    if Some(child) != next {
                        queue.push(best(child, remaining - winner.cost));
                    }
                }
            }
            if e == winner.root {
                break;
            }
            next = Some(e);
            e = routes[e].parent.expect("suffix descends from root");
        }
        selected[start..].reverse();
        choices.push((start, winner));
    }
    for (start, path) in choices {
        for &e in &selected[start..start + path.cost] {
            routes[e].admitted = Some((path.end, path.gain));
        }
    }
    // A strict gate can sever an otherwise reachable branch. Never restore
    // a rejected bridge. Exhaust connected options before filling spare slots.
    if selected.len() < budget {
        disconnected.sort_by(|&a, &b| routes[b].edge.total_cmp(&routes[a].edge));
        selected.extend(disconnected.into_iter().take(budget - selected.len()));
    }
    selected
}
