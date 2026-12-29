//! Conservative routing for a single parsed query. A filtered reader never
//! escapes the prepared query. Unsupported algebra uses the full snapshot.
use super::{
    Database,
    history::{self, Target},
    tree::Cache,
};
use crate::{
    catalog::CatalogView,
    predicates::Match,
    query::{Answer, QueryStream},
    reader::{Metrics, Reader},
};
use anyhow::Result;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use spargebra::{Query, SparqlParser, algebra::GraphPattern as G, term::NamedNodePattern};
use std::{collections::BTreeSet, ops::Bound, str::from_utf8};

pub(super) const WIDTH: usize = 64;
pub(super) struct Summary(pub [u8; WIDTH]);
impl Default for Summary {
    fn default() -> Self {
        Self([0; WIDTH])
    }
}
fn add(bits: &mut [u8], value: &str) {
    let h = Sha256::digest(value.as_bytes());
    for b in &h[..4] {
        bits[(*b / 8) as usize] |= 1 << (b % 8)
    }
}
fn graph(c: &CatalogView) -> &str {
    c.segment_graph(0).map_or("", |g| c.graph_name(g as usize))
}
impl Summary {
    pub fn include(&mut self, b: Bytes) -> Result<()> {
        let (_, c, _) = history::parse_part(b)?;
        add(&mut self.0[..32], graph(&c));
        if let Some(keys) = c.local_predicates() {
            for key in keys {
                add(&mut self.0[32..], key)
            }
        } else {
            self.0[32..].fill(255);
        }
        Ok(())
    }
    pub fn merge(&mut self, child: &[u8]) {
        if child.is_empty() {
            self.0.fill(255)
        }
        for (a, b) in self.0.iter_mut().zip(child) {
            *a |= *b
        }
    }
}
struct Pattern {
    graph: Option<String>,
    predicate: Option<String>,
    required: Summary,
}
pub(super) struct Selection {
    patterns: Vec<Pattern>,
    directory: Directory,
}
enum Directory {
    All,
    // Fixed GRAPH clauses can still have predicate and default graph constraints.
    Fixed(BTreeSet<String>),
    // An explicit dataset admits every part of the listed graphs and only those.
    Dataset(BTreeSet<String>),
}
impl Selection {
    pub(super) fn graphs(names: &BTreeSet<String>) -> Option<Self> {
        if names.len() > 64 {
            return None;
        }
        Some(Self {
            patterns: Self::graph_patterns(names),
            directory: Directory::All,
        })
    }
    fn graph_patterns(names: &BTreeSet<String>) -> Vec<Pattern> {
        names
            .iter()
            .map(|g| {
                let mut required = Summary::default();
                add(&mut required.0[..32], g);
                Pattern {
                    graph: Some(g.clone()),
                    predicate: None,
                    required,
                }
            })
            .collect()
    }
    fn parse(q: &Query, union: bool) -> Option<Self> {
        if let Some(dataset) = q.dataset() {
            // Every part visible to this query belongs to the explicit dataset,
            // even for nested patterns that the simple algebra walker skips.
            let names: BTreeSet<_> = dataset
                .default
                .iter()
                .chain(dataset.named.iter().flatten())
                .map(|g| g.as_str().to_owned())
                .collect();
            return Some(Self {
                patterns: Self::graph_patterns(&names),
                directory: Directory::Dataset(names),
            });
        }
        let (Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. }) = q
        else {
            return None;
        };
        let mut s = Self {
            patterns: vec![],
            directory: Directory::Fixed(BTreeSet::new()),
        };
        s.walk(pattern, if union { None } else { Some("") })?;
        Some(s)
    }
    fn walk(&mut self, p: &G, scope: Option<&str>) -> Option<()> {
        match p {
            G::Project { inner, .. }
            | G::Distinct { inner }
            | G::Reduced { inner }
            | G::Slice { inner, .. } => self.walk(inner, scope)?,
            G::Join { left, right }
            | G::Union { left, right }
            | G::LeftJoin {
                left,
                right,
                expression: None,
            } => {
                self.walk(left, scope)?;
                self.walk(right, scope)?;
            }
            G::Graph { name, inner } => {
                let name = match name {
                    NamedNodePattern::NamedNode(n) => {
                        if let Directory::Fixed(names) = &mut self.directory {
                            names.insert(n.as_str().to_owned());
                        }
                        Some(n.as_str())
                    }
                    NamedNodePattern::Variable(_) => {
                        self.directory = Directory::All;
                        None
                    }
                };
                self.walk(inner, name)?;
            }
            G::Bgp { patterns } => {
                for p in patterns {
                    let mut required = Summary::default();
                    if let Some(g) = scope {
                        add(&mut required.0[..32], g);
                    } else {
                        self.directory = Directory::All;
                    }
                    let predicate = if let NamedNodePattern::NamedNode(n) = &p.predicate {
                        let term = n.to_string();
                        add(&mut required.0[32..], &term);
                        Some(term)
                    } else {
                        None
                    };
                    self.patterns.push(Pattern {
                        graph: scope.map(str::to_owned),
                        predicate,
                        required,
                    });
                }
            }
            G::Values { .. } => {}
            _ => return None,
        }
        Some(())
    }
    pub fn fixed_graphs(&self) -> Option<&BTreeSet<String>> {
        match &self.directory {
            Directory::All => None,
            Directory::Fixed(names) | Directory::Dataset(names) => Some(names),
        }
    }
    /// Graph keys are UTF-8 IRIs in byte order. Descend only if the
    /// half-open interval of a child contains a requested graph name.
    pub fn graph_range(&self, low: &[u8], high: Option<&[u8]>) -> Result<bool> {
        let Some(names) = self.fixed_graphs() else {
            return Ok(true);
        };
        let lower = Bound::Included(from_utf8(low)?);
        let upper = high
            .map(from_utf8)
            .transpose()?
            .map_or(Bound::Unbounded, Bound::Excluded);
        Ok(names.range::<str, _>((lower, upper)).next().is_some())
    }
    pub fn may_match(&self, summary: &[u8]) -> bool {
        summary.len() != WIDTH
            || self.patterns.iter().any(|p| {
                p.required
                    .0
                    .iter()
                    .zip(summary)
                    .all(|(need, b)| b & need == *need)
            })
    }
    pub fn matches(&self, c: &CatalogView) -> bool {
        if let Directory::Dataset(names) = &self.directory {
            return names.contains(graph(c));
        }
        self.patterns.iter().any(|p| {
            p.graph.as_deref().is_none_or(|g| g == graph(c))
                && p.predicate.as_deref().is_none_or(|t| {
                    !matches!(c.lookup(t).map(|v| v.section(0)), Some(Match::Absent))
                })
        })
    }
}

/// A single SPARQL query bound to a pinned version and its candidate segments.
pub struct PreparedSnapshot {
    pub version: u64,
    pub timestamp_micros: Option<u64>,
    reader: Reader,
    query: Query,
    // Drop the reader and its leases before starting the idle timer.
    _pin_usage: Option<super::query_pin::Usage>,
}
impl PreparedSnapshot {
    /// Configure execution for this prepared query on its existing snapshot.
    pub fn set_optimizations(&mut self, options: crate::reader::ReadOptimizations) {
        self.reader.set_optimizations(options);
    }

    pub fn set_planner(&mut self, planner: crate::planner::Planner) -> Result<()> {
        self.reader.set_planner(planner)
    }
    pub fn execute(&self) -> Result<Answer> {
        self.execute_stream()?.collect()
    }
    /// Stream from this prepared query without releasing its snapshot pin.
    pub fn execute_stream(&self) -> Result<QueryStream<'_>> {
        self.reader.parsed_stream(self.query.clone())
    }
    /// Preserve RDF term types for protocol serializers on both query plans.
    pub fn execute_rdf_stream(&self) -> Result<QueryStream<'_, oxrdf::Term>> {
        self.reader
            .project_stream(self.query.clone(), oxrdf::Term::clone)
    }

    /// Cancel subsequent evaluation and scans through this prepared reader.
    pub fn set_cancellation_token(&mut self, token: crate::spareval::CancellationToken) {
        self.reader.cancellation = Some(token);
    }

    pub fn metrics(&self) -> Metrics {
        self.reader.metrics()
    }
    pub fn replay(&mut self) {
        self.reader.replay()
    }
    pub fn candidate_segments(&self) -> usize {
        self.reader.catalog.segment_count()
    }
}
impl Database {
    /// Open a pinned, query-specific view. Use snapshot() for arbitrary queries.
    pub fn prepare_query(
        &self,
        version: Option<u64>,
        text: &str,
        union: bool,
    ) -> Result<PreparedSnapshot> {
        self.prepare(version.map(Target::Version), text, union)
    }
    pub fn prepare_query_at(&self, time: u64, text: &str, union: bool) -> Result<PreparedSnapshot> {
        self.prepare(Some(Target::Time(time)), text, union)
    }
    fn prepare(&self, target: Option<Target>, text: &str, union: bool) -> Result<PreparedSnapshot> {
        let query = SparqlParser::new().parse_query(text)?;
        let filter = if self.0.options.lazy {
            Selection::parse(&query, union)
        } else {
            None
        };
        let mut cache = Cache::reader(&self.0);
        let view = self.open_view(target, &mut cache, true)?;
        let mut reader = view
            .selected
            .filtered(view.lease, &mut cache, filter.as_ref())?;
        reader.policy.union = union;
        Ok(PreparedSnapshot {
            version: view.version,
            timestamp_micros: view.time,
            reader,
            query,
            _pin_usage: view.usage,
        })
    }
}
