//! Direct spareval adapter. Eligible BGPs share exact query-local IDs across
//! dictionaries. The general evaluator exchanges RDF terms.
use crate::spareval::{InternalQuad, QueryEvaluator, QueryResults, QueryableDataset};
use crate::{format::TERMS, predicates::Match, reader::Reader, routing::Scope as GraphScope};
use anyhow::{Context, Result, ensure};
use genawaiter::rc::{Co, Gen};
use oxrdf::{NamedNode, Term};
use spargebra::{
    Query, SparqlParser,
    algebra::{Expression, GraphPattern as G, OrderExpression},
    term::{GroundTerm, NamedNodePattern},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io,
    rc::Rc,
};

mod aggregate;
mod count;
mod neighbors;
mod nonempty;
#[cfg(feature = "lateral")]
mod physical;
pub(crate) use neighbors::{NeighborBatch, Probe};
#[cfg(feature = "lateral")]
mod graph_join;
#[cfg(feature = "lateral")]
mod ids;
mod index;
mod seen;
mod stream;
#[cfg(feature = "lateral")]
mod successor;
mod terms;
#[cfg(feature = "lateral")]
mod traversal;
pub use stream::{Answer, Binding, QueryStream};
pub(crate) use terms::TermCache;

pub(crate) const MAX_SEEN: usize = 250_000;
type Item = io::Result<InternalQuad<Term>>;
type Scope = Option<Option<Term>>;
type Pattern = [Option<String>; 3];
type CandidateList<'a> = (
    Vec<(usize, crate::catalog::SectionRef<'a>)>,
    Vec<Option<u32>>,
);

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

fn graph_selection(q: &Query, rd: &Reader) -> Option<Vec<u32>> {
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
    if rd.routes.is_some() {
        let mut ids: Vec<_> = names
            .into_iter()
            .filter_map(|name| rd.graph_id(name))
            .collect();
        ids.sort_unstable();
        Some(ids)
    } else {
        Some(
            rd.catalog
                .graph_names()
                .enumerate()
                .filter_map(|(i, g)| names.contains(g).then_some(i as u32))
                .collect(),
        )
    }
}

impl Reader {
    pub(crate) fn check_cancelled(&self) -> Result<()> {
        if let Some(gate) = self.traversal.get() {
            gate.time(self)?;
        }
        if let Some(token) = &self.cancellation {
            ensure!(!token.is_cancelled(), "query cancelled");
        }
        Ok(())
    }

    async fn scan(
        &self,
        pat: Pattern,
        predicate: Option<Term>,
        scope: Scope,
        allowed: Option<&BTreeSet<u32>>,
        co: &Co<Item>,
    ) -> Result<()> {
        let default = scope == Some(None);
        let graph = match (&scope, allowed) {
            (_, Some(ids)) if ids.is_empty() => return Ok(()),
            (Some(Some(Term::NamedNode(n))), _) => {
                let Some(id) = self.graph_id(n.as_str()) else {
                    return Ok(());
                };
                if allowed.is_some_and(|ids| !ids.contains(&id)) {
                    return Ok(());
                }
                GraphScope::One(Some(id))
            }
            (Some(Some(_)), _) => return Ok(()),
            (_, Some(ids)) if ids.len() == 1 => GraphScope::One(ids.first().copied()),
            (Some(None), None) if !self.policy.union => GraphScope::One(None),
            (Some(None), _) => GraphScope::All,
            (None, _) => GraphScope::Named,
        };
        let mut candidates = vec![];
        let mut local_ids = vec![];
        self.visit_candidates(&pat, graph, allowed, |i, _, s, id| {
            local_ids.push(id);
            candidates.push((i, s));
            Ok(())
        })?;
        self.scan_candidates(
            &pat,
            predicate.as_ref(),
            graph,
            default,
            (candidates, local_ids),
            co,
        )
        .await
    }

    fn visit_candidates<'a>(
        &'a self,
        pat: &Pattern,
        graph: GraphScope,
        allowed_graphs: Option<&BTreeSet<u32>>,
        mut visit: impl FnMut(usize, usize, crate::catalog::SectionRef<'a>, Option<u32>) -> Result<()>,
    ) -> Result<()> {
        let postings = pat[1].as_deref().and_then(|p| self.catalog.lookup(p));
        let mut consider =
            |i, ordinal, s: crate::catalog::SectionRef<'a>, routed: Option<u32>| -> Result<()> {
                if !s.matches(pat, self.policy.full) || !self.may_match_terms(s, pat) {
                    return Ok(());
                }
                let id = match postings.as_ref().map(|p| p.section(ordinal)) {
                    Some(Match::Absent) => {
                        self.record(|m| m.predicate_skips += 1);
                        return Ok(());
                    }
                    Some(Match::Local(id)) => Some(id),
                    _ => None,
                };
                visit(i, ordinal, s, routed.or(id))
            };
        let included = |i| {
            allowed_graphs.is_none_or(|ids| {
                self.catalog
                    .segment_graph(i)
                    .is_some_and(|id| ids.contains(&id))
            })
        };
        if let Some(routes) = self
            .entity_index
            .as_ref()
            .and_then(|idx| idx.candidates(pat))
        {
            self.record(|m| {
                m.entity_probes += 1;
                m.segment_checks += routes.len() as u64
            });
            for route in routes {
                self.check_cancelled()?;
                let i = route.segment as usize;
                let g = self.catalog.segment_graph(i);
                let allowed = match graph {
                    GraphScope::All => true,
                    GraphScope::Named => g.is_some(),
                    GraphScope::One(name) => g == name,
                };
                if allowed && included(i) {
                    let pred = match pat[1]
                        .as_deref()
                        .and_then(|term| self.entity_index.as_ref()?.predicate_for(route, term))
                    {
                        Some(None) => {
                            self.record(|m| m.relation_skips += 1);
                            continue;
                        }
                        Some(Some(id)) => {
                            self.record(|m| m.relation_hits += 1);
                            Some(id)
                        }
                        None => None,
                    };
                    consider(
                        i,
                        route.ordinal as usize,
                        self.catalog
                            .sections(i)
                            .nth(route.section as usize)
                            .context("missing entity section")?,
                        pred,
                    )?;
                }
            }
        } else if let Some(hits) = self.routed_hits(pat, graph, allowed_graphs)? {
            self.record(|m| {
                m.ibf_probes += 1;
                m.ibf_candidates += hits.len() as u64;
            });
            let mut previous = None;
            for (i, j, ordinal) in hits {
                self.check_cancelled()?;
                if previous != Some(i) {
                    self.record(|m| m.segment_checks += 1);
                    previous = Some(i);
                }
                let g = self.catalog.segment_graph(i);
                let allowed = match graph {
                    GraphScope::All => true,
                    GraphScope::Named => g.is_some(),
                    GraphScope::One(name) => g == name,
                };
                if allowed && included(i) {
                    consider(
                        i,
                        ordinal,
                        self.catalog
                            .sections(i)
                            .nth(j)
                            .context("missing filter section")?,
                        None,
                    )?;
                }
            }
        } else {
            for (i, first) in self.segments_for(graph, false) {
                self.check_cancelled()?;
                if included(i) {
                    for (j, s) in self.catalog.sections(i).enumerate() {
                        consider(i, first + j, s, None)?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn scan_candidates(
        &self,
        pat: &Pattern,
        predicate: Option<&Term>,
        graph: GraphScope,
        default: bool,
        (candidates, local_ids): CandidateList<'_>,
        co: &Co<Item>,
    ) -> Result<()> {
        // A section is already a set. GRAPH ?g keeps each graph distinct,
        // while the union default graph collapses all names into one.
        let multiple = candidates.len() > 1;
        let mut counts = HashMap::new();
        if multiple && self.policy.graph_dedup && matches!(graph, GraphScope::Named) {
            for &(i, _) in &candidates {
                *counts
                    .entry(self.catalog.segment_graph(i))
                    .or_insert(0usize) += 1;
            }
        }
        let mut seen = seen::Seen::new(self, &candidates);
        let reuse = self.policy.share_terms && (multiple || self.catalog.segment_count() > 1);
        let mut window = terms::ReuseWindow::default();
        let mut bound: [Option<Term>; 3] = [None, None, None];
        let mut local_ids = local_ids.into_iter();
        let learning = self.learn_ibf(pat, candidates.len());
        let mut captured = Vec::new();
        let mut remaining = candidates.as_slice();
        while !remaining.is_empty() {
            self.check_cancelled()?;
            let (batch, rest) = remaining.split_at(self.prefetch_for_scan(remaining, learning)?);
            if learning {
                self.capture_ibf(batch, &mut captured);
            }
            remaining = rest;
            for (j, &(i, s)) in batch.iter().enumerate() {
                let part = candidates.len() - rest.len() - batch.len() + j;
                let dedup =
                    multiple && (counts.is_empty() || counts[&self.catalog.segment_graph(i)] > 1);
                let predicate_id = local_ids.next().context("missing candidate")?;
                let view = self.section(i, s);
                let deleted = self.deleted.get(i, s.start);
                let graph_name = if default {
                    None
                } else {
                    Some(Term::from(NamedNode::new(view.graph())?))
                };
                let d = view.dict()?;
                let subject = pat[0].as_deref().filter(|s| {
                    self.policy.subject_cache
                        && !self.policy.copy
                        && s.len() <= 1024
                        && pat[1].is_some()
                });
                let cached = if let Some(term) = subject {
                    let range = view.subject_range(term)?;
                    self.record(|stats| {
                        if range.is_some() {
                            stats.subject_hits += 1
                        } else {
                            stats.subject_misses += 1
                        }
                    });
                    range
                } else {
                    None
                };
                let mut ids = [None; 3];
                let mut routed = [None; 3];
                let mut miss = false;
                for (j, slot) in ids.iter_mut().enumerate() {
                    if let Some(term) = &pat[j] {
                        if j == 0
                            && let Some((id, _)) = &cached
                        {
                            *slot = Some(*id);
                            continue;
                        }
                        if j == 1 {
                            if let Some(id) = predicate_id {
                                ensure!(
                                    (id as usize) < d.n,
                                    "catalog predicate ID outside dictionary"
                                );
                                self.record(|m| m.predicate_id_hits += 1);
                                *slot = Some(id);
                                continue;
                            }
                            self.record(|m| m.predicate_lookups += 1);
                        }
                        if j != 1
                            && let Some((id, pages)) = self
                                .entity_index
                                .as_ref()
                                .and_then(|idx| idx.lookup(term, j, i, s.start))
                        {
                            ensure!((id as usize) < d.n, "entity ID outside dictionary");
                            self.record(|m| m.entity_id_hits += 1);
                            *slot = Some(id);
                            if bound[j].is_none() {
                                bound[j] = Some(term.parse()?);
                            }
                            routed[j] = Some(pages);
                            continue;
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
                let known = [
                    ids[0].filter(|_| routed[0].is_some()),
                    predicate_id,
                    ids[2].filter(|_| routed[2].is_some()),
                ];
                let range = index::IndexRange::new(ids);
                for page in range.routed_pages(&view, &d, cached.map(|(_, b)| b), routed)? {
                    self.check_cancelled()?;
                    let (b, pin) = page?;
                    if let (Some(term), Some(id), Some(pin)) = (subject, ids[0], pin.as_ref()) {
                        view.remember_subject(term, id, pin, &b);
                    }
                    range.gather_except(&view, &d, &b, known, None)?;
                    let share = reuse && window.next_leaf();
                    let mut mapped = HashMap::<u32, Term>::new();
                    let mut shared = HashMap::<u32, Rc<Term>>::new();
                    let mut owned = 0;
                    for row in range.rows(&b) {
                        if deleted.is_some_and(|mask| mask.contains(&row)) {
                            continue;
                        }
                        let mut term = |id: u32| -> Result<Term> {
                            if Some(id) == predicate_id {
                                return predicate.cloned().context("missing bound predicate");
                            }
                            for slot in [0, 2] {
                                if known[slot] == Some(id) {
                                    return bound[slot].clone().context("missing routed entity");
                                }
                            }
                            if share {
                                if let Some(v) = shared.get(&id) {
                                    return Ok(v.as_ref().clone());
                                }
                            } else if let Some(v) = mapped.get(&id) {
                                return Ok(v.clone());
                            }
                            let j = id as usize / TERMS;
                            let data = view.dictionary_block(&d, id as usize)?;
                            let page = d.block(j, id as usize % TERMS / d.frame_terms, &data)?;
                            let v = page.word(id as usize % d.frame_terms)?;
                            self.record(|m| m.prefix_lookups += d.lookups.replace(0));
                            owned += v.len();
                            if share {
                                let t = self.terms.borrow_mut().resolve(
                                    v,
                                    self.diagnostics
                                        .then(|| self.stats.borrow_mut())
                                        .as_deref_mut(),
                                    &mut window,
                                )?;
                                if owned < 2 << 20 {
                                    shared.insert(id, t.clone());
                                }
                                return Ok(Rc::unwrap_or_clone(t));
                            }
                            let t = std::str::from_utf8(&v)?.parse::<Term>()?;
                            if owned < 2 << 20 {
                                mapped.insert(id, t.clone());
                            }
                            Ok(t)
                        };
                        let triple = [term(row[0])?, term(row[1])?, term(row[2])?];
                        if dedup {
                            self.record(|m| m.dedup_checks += 1);
                            if !seen.insert(part, row, &graph_name, &triple)? {
                                continue;
                            }
                        }
                        self.record(|m| m.yielded += 1);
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
        if learning {
            self.finish_ibf(captured);
        }
        Ok(())
    }
    /// Collect a complete answer. Use query_stream to avoid retaining all rows.
    pub fn query(&self, text: &str) -> Result<Answer> {
        self.query_stream(text)?.collect()
    }

    /// Pull rows from this reader. Keep the reader alive and drop the stream
    /// to cancel evaluation without visiting the remaining rows.
    pub fn query_stream(&self, text: &str) -> Result<QueryStream<'_>> {
        self.parsed_stream(SparqlParser::new().parse_query(text)?)
    }

    pub(crate) fn parsed_stream(&self, q: Query) -> Result<QueryStream<'_>> {
        self.project_stream(q, Term::to_string)
    }

    pub(crate) fn project_stream<'a, T: 'a>(
        &'a self,
        mut q: Query,
        project: fn(&Term) -> T,
    ) -> Result<QueryStream<'a, T>> {
        self.check_cancelled()?;
        crate::planner::iri_filter::push_down(&mut q);
        if self.optimizations.index_aggregates
            && !self.policy.full
            && let Some(name) = nonempty::target(&q)
        {
            return self.nonempty_graphs(name, project);
        }
        if let Some(lookup) = &self.count_lookup
            && let Some((graph, name)) =
                count::target(&q, self.policy.union, self.optimizations.index_aggregates)
        {
            let n = lookup(graph)?;
            self.memory
                .counters
                .counts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let value = project(&Term::Literal(oxrdf::Literal::from(n)));
            return Ok(QueryStream::select(
                vec![name.to_owned()],
                std::iter::once(Ok(vec![Some(value)])),
                self.policy.max_select_rows,
            ));
        }
        if self.optimizations.index_aggregates
            && !self.policy.full
            && let Some(output) = aggregate::execute(self, &q, project)?
        {
            self.record(|m| m.indexed_aggregates += 1);
            return Ok(output);
        }
        // The native optimizations assume the reader's ordinary graph scope.
        let explicit = q.dataset().is_some();
        let selected = if explicit {
            None
        } else {
            graph_selection(&q, self)
        };
        #[cfg(feature = "lateral")]
        use crate::planner::Planner;
        use crate::planner::Planning;
        let requested = self.planner;
        self.stats.borrow_mut().planning = Planning {
            planner_requested: requested.name(),
            ..Default::default()
        };
        #[cfg(feature = "lateral")]
        if requested == Planner::Hypergraph
            && crate::planner::paths::Strategy::BatchPath.enabled()
            && let Some(stream) = traversal::execute(self, &q, project)?
        {
            return Ok(stream);
        }
        #[cfg(feature = "lateral")]
        let custom = if matches!(
            requested,
            Planner::Legacy | Planner::Adaptive | Planner::Stock
        ) {
            None
        } else {
            crate::planner::prepare(self, &q, false)?
        };
        // Decide eligibility on the original algebra, before an absent OPTIONAL
        // can be removed and leave behind a different, simpler query.
        if !explicit && self.policy.prune_optional {
            crate::prune::prune(self, &mut q, selected.as_deref())?;
        }
        #[cfg(feature = "lateral")]
        let adaptive = match requested {
            Planner::Stock => false,
            Planner::Adaptive | Planner::AdaptiveReordered => true,
            _ => self.policy.adaptive_joins,
        };
        #[cfg(feature = "lateral")]
        if !explicit && adaptive {
            let reorder = requested == Planner::AdaptiveReordered && custom.is_some();
            if custom.is_none() || reorder {
                let start = std::time::Instant::now();
                if let Some(answer) = crate::adaptive::execute(self, &q, custom.as_ref(), project) {
                    let m = &mut self.stats.borrow_mut().planning;
                    m.planner_used = if reorder {
                        requested.name()
                    } else {
                        "adaptive"
                    };
                    m.executor_used = "adaptive";
                    m.plan_ns += start.elapsed().as_nanos() as u64;
                    return Ok(answer);
                }
            }
            if reorder {
                self.stats.borrow_mut().planning.fallback_reason = Some("adaptive-shape");
            }
            if self.routes.is_some() && self.catalog.graph_count() > 1 {
                let joins = graph_join::plan(&mut q);
                self.record(|m| m.graph_lateral_joins += joins);
            }
        }
        {
            let m = &mut self.stats.borrow_mut().planning;
            m.planner_used = "stock";
            m.executor_used = "spareval";
        }
        let mut eval = QueryEvaluator::new();
        if let Some(registry) = &self.projections {
            let options = if requested == crate::planner::Planner::Stock {
                crate::planner::VectorPlanning {
                    prefilter: false,
                    probe: false,
                }
            } else {
                self.vector_planning
            };
            eval = registry.register(eval, self, &q, options.prefilter);
            #[cfg(feature = "lateral")]
            if !explicit && options.probe && crate::planner::vector::probe(&mut q) {
                registry.record_probe();
                let m = &mut self.stats.borrow_mut().planning;
                m.planner_used = "vector";
                m.fallback_reason = None;
            }
        }
        if let Some(token) = &self.cancellation {
            eval = eval.with_cancellation_token(token.clone());
        }
        #[cfg(feature = "lateral")]
        if !explicit && adaptive {
            successor::plan(self, &eval, &mut q)?;
        }
        let mut prepared = eval.prepare(&q);
        if let Some(graphs) = selected {
            let names = graphs
                .into_iter()
                .map(|id| NamedNode::new(self.catalog.graph_name(id as usize)).map(Into::into))
                .collect::<Result<_, _>>()?;
            prepared.dataset_mut().set_available_named_graphs(names);
        }
        let results = if let Some(dataset) = q.dataset() {
            // Delegate both scopes to the adapter. Otherwise spareval opens one
            // iterator per named graph, preventing cross-graph range prefetch.
            *prepared.dataset_mut() = Default::default();
            let from = self.dataset_ids(&dataset.default);
            let graphs = dataset.named.as_deref().unwrap_or_default();
            let named = if graphs == dataset.default {
                from.clone()
            } else {
                self.dataset_ids(graphs)
            };
            prepared.execute(ExplicitDataset {
                reader: self,
                from,
                named,
            })?
        } else {
            #[cfg(feature = "lateral")]
            if let Some(plan) = custom.filter(|_| requested != Planner::AdaptiveReordered) {
                let dataset = ids::Bindings::for_bgp(self, &q)?;
                let start = std::time::Instant::now();
                let choose = |_: &sparopt::algebra::GraphPattern| {
                    let m = &mut self.stats.borrow_mut().planning;
                    m.plan_ns += start.elapsed().as_nanos() as u64;
                    m.planner_used = requested.name();
                    Some(plan)
                };
                if let Some(dataset) = dataset {
                    prepared.execute_with_planner(dataset, choose)?
                } else {
                    prepared.execute_with_planner(self, choose)?
                }
            } else if self.optimizations.cost_joins
                && requested == Planner::Hypergraph
                && !self.policy.full
                && self.memory.options.workspace_bytes == 0
            {
                prepared.execute_with_planner(self, |pattern| {
                    let mut optimized = sparopt::Optimizer::optimize_graph_pattern(pattern.clone());
                    crate::planner::cost::refine(self, &mut optimized);
                    Some(optimized)
                })?
            } else {
                prepared.execute(self)?
            }
            #[cfg(not(feature = "lateral"))]
            prepared.execute(self)?
        };
        Ok(match results {
            QueryResults::Boolean(v) => QueryStream::Ask(v),
            QueryResults::Solutions(rows) => {
                let vars = rows
                    .variables()
                    .iter()
                    .map(|v| v.as_str().to_owned())
                    .collect();
                QueryStream::select(
                    vars,
                    rows.map(move |r| {
                        Ok(r?
                            .values()
                            .iter()
                            .map(|v| v.as_ref().map(project))
                            .collect())
                    }),
                    self.policy.max_select_rows,
                )
            }
            QueryResults::Graph(rows) => {
                QueryStream::graph(rows.map(|r| Ok(format!("{} .", r?))), &self.memory)
            }
        })
    }
}

impl<'a> QueryableDataset<'a> for &'a Reader {
    #[cfg(feature = "lateral")]
    fn scan_threshold(&self, op: &sparopt::algebra::GraphPattern) -> Option<usize> {
        Reader::scan_threshold(self, op)
    }

    #[cfg(feature = "lateral")]
    fn supports_bound_join(&self) -> bool {
        self.can_price_join()
    }

    #[cfg(feature = "lateral")]
    fn bound_join(
        &self,
        op: &sparopt::algebra::GraphPattern,
        role: usize,
        keys: &[&Term],
    ) -> io::Result<crate::spareval::BoundJoin> {
        self.physical_join(op, 2 * role, keys)
            .map_err(io::Error::other)
    }

    #[cfg(feature = "lateral")]
    fn payload_bytes(&self, term: &Term) -> usize {
        seen::payload(term)
    }

    #[cfg(feature = "lateral")]
    fn memo_bytes(&self) -> usize {
        if self.optimizations.cost_joins
            && self.planner == crate::planner::Planner::Hypergraph
            && !self.policy.full
            && self.memory.options.workspace_bytes == 0
        {
            (self.cache_limit() / 16).min(2 << 20)
        } else {
            0
        }
    }
    #[cfg(feature = "lateral")]
    fn record_memo_hit(&self) {
        self.record(|m| m.memo_hits += 1);
    }

    fn record_join_choice(&self, _planned_hash: bool, hash: bool) {
        self.record(|m| {
            m.planning.join_checks += 1;
            m.cost_switches += u64::from(hash);
        });
    }

    #[cfg(feature = "lateral")]
    fn batch_probes(&self, p: &NamedNode) -> bool {
        self.external_probes() && self.batch_eligible(&p.to_string())
    }

    #[cfg(feature = "lateral")]
    fn prefetch_join_keys(&self, role: usize, keys: &[&Term]) -> io::Result<()> {
        self.warm_partitions(role, keys).map_err(io::Error::other)
    }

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
        rd.catalog
            .graph_names()
            .map(|g| NamedNode::new(g).map(Into::into).map_err(io::Error::other))
    }
    fn contains_internal_graph_name(&self, g: &Term) -> io::Result<bool> {
        Ok(matches!(g,Term::NamedNode(n) if self.graph_id(n.as_str()).is_some()))
    }
    fn internal_quads_for_pattern(
        &self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
        g: Option<Option<&Term>>,
    ) -> impl Iterator<Item = Item> + use<'a> {
        self.quad_iter(s, p, o, g, None)
    }
}

// FROM merges triples into one default graph. FROM NAMED keeps the
// graph identity in every quad, including for unbound GRAPH variables.
struct ExplicitDataset<'a> {
    reader: &'a Reader,
    from: Rc<BTreeSet<u32>>,
    named: Rc<BTreeSet<u32>>,
}

impl<'a> QueryableDataset<'a> for ExplicitDataset<'a> {
    type InternalTerm = Term;
    type Error = io::Error;

    fn internalize_term(&self, t: Term) -> io::Result<Term> {
        Ok(t)
    }

    fn externalize_term(&self, t: Term) -> io::Result<Term> {
        Ok(t)
    }

    fn internal_named_graphs(&self) -> impl Iterator<Item = io::Result<Term>> + use<'a> {
        // Empty graphs are visible to GRAPH ?g {} even without a single quad.
        let reader = self.reader;
        let ids: Vec<_> = self.named.iter().copied().collect();
        ids.into_iter().map(move |id| {
            NamedNode::new(reader.catalog.graph_name(id as usize))
                .map(Into::into)
                .map_err(io::Error::other)
        })
    }

    fn contains_internal_graph_name(&self, graph: &Term) -> io::Result<bool> {
        Ok(
            matches!(graph, Term::NamedNode(n) if self.reader.graph_id(n.as_str())
            .is_some_and(|id| self.named.contains(&id))),
        )
    }

    fn internal_quads_for_pattern(
        &self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
        g: Option<Option<&Term>>,
    ) -> impl Iterator<Item = Item> + use<'a> {
        let allowed = match g {
            Some(None) => &self.from,
            _ => &self.named,
        };
        self.reader.quad_iter(s, p, o, g, Some(allowed.clone()))
    }
}

impl Reader {
    fn dataset_ids(&self, graphs: &[NamedNode]) -> Rc<BTreeSet<u32>> {
        if self.routes.is_none() && graphs.len() > 1 {
            // Without a graph directory, resolve the whole list in one pass.
            let names: HashSet<_> = graphs.iter().map(NamedNode::as_str).collect();
            return Rc::new(
                self.catalog
                    .graph_names()
                    .enumerate()
                    .filter_map(|(i, g)| names.contains(g).then_some(i as u32))
                    .collect(),
            );
        }
        Rc::new(
            graphs
                .iter()
                .filter_map(|g| self.graph_id(g.as_str()))
                .collect(),
        )
    }

    fn quad_iter<'a>(
        &'a self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
        g: Option<Option<&Term>>,
        allowed: Option<Rc<BTreeSet<u32>>>,
    ) -> impl Iterator<Item = Item> + use<'a> {
        self.record(|m| m.calls += 1);
        let pat = [s, p, o].map(|x| x.map(ToString::to_string));
        let predicate = p.cloned();
        let scope = g.map(|x| x.cloned());
        Gen::new(move |co| async move {
            if let Err(e) = self
                .scan(pat, predicate, scope, allowed.as_deref(), &co)
                .await
            {
                co.yield_(Err(io::Error::other(e))).await
            }
        })
        .into_iter()
        // OPTIONAL can poll a missed scan again after emitting the left row.
        .fuse()
    }
}
