//! Conservative routing for one parsed query or update request.
//! Unsupported algebra uses the full snapshot.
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
use spargebra::{
    Query,
    algebra::{Expression, Function, GraphPattern as G},
    term::NamedNodePattern,
};
use std::{collections::BTreeSet, ops::Bound, str::from_utf8};

pub(super) const WIDTH: usize = 64;
pub(super) struct Summary(pub [u8; WIDTH]);
impl Default for Summary {
    fn default() -> Self {
        Self([0; WIDTH])
    }
}
fn probes(value: &str) -> [u8; 4] {
    let h = Sha256::digest(value.as_bytes());
    [h[0], h[1], h[2], h[3]]
}
fn add(bits: &mut [u8], value: &str) {
    for b in probes(value) {
        bits[(b / 8) as usize] |= 1 << (b % 8)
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
    fingerprint: std::sync::OnceLock<[u8; 32]>,
    patterns: Vec<Pattern>,
    directory: Directory,
}
enum Directory {
    All,
    Prefix(String),
    // Fixed GRAPH clauses can still have predicate and default graph constraints.
    Fixed(BTreeSet<String>),
    // An explicit dataset admits every part of the listed graphs and only those.
    // Exact graph names are needed only once. Retain four bit positions
    // per graph for summary checks instead of duplicating every IRI.
    Dataset(BTreeSet<String>, Box<[[u8; 4]]>),
}
impl Selection {
    /// Fingerprint the routing constraints, not result variables or RDF
    /// bindings. Do not retain a second copy of a large FROM NAMED list.
    pub fn fingerprint(&self) -> [u8; 32] {
        *self.fingerprint.get_or_init(|| self.compute_fingerprint())
    }
    pub(super) fn charge(&self) -> usize {
        let directory = match &self.directory {
            Directory::All => 0,
            Directory::Prefix(s) => s.capacity(),
            Directory::Fixed(set) | Directory::Dataset(set, _) => {
                set.iter().map(|s| s.capacity() + 64).sum()
            }
        };
        let probes = match &self.directory {
            Directory::Dataset(_, bits) => size_of_val(bits.as_ref()),
            _ => 0,
        };
        directory
            + probes
            + self.patterns.capacity() * size_of::<Pattern>()
            + self
                .patterns
                .iter()
                .map(|p| {
                    p.graph.as_ref().map_or(0, String::capacity)
                        + p.predicate.as_ref().map_or(0, String::capacity)
                })
                .sum::<usize>()
    }
    fn compute_fingerprint(&self) -> [u8; 32] {
        fn field(hash: &mut Sha256, value: Option<&str>) {
            if let Some(value) = value {
                hash.update((value.len() as u64).to_le_bytes());
                hash.update(value.as_bytes());
            } else {
                hash.update(u64::MAX.to_le_bytes());
            }
        }
        let mut hash = Sha256::new();
        match &self.directory {
            Directory::All => hash.update([0]),
            Directory::Prefix(p) => {
                hash.update([1]);
                field(&mut hash, Some(p));
            }
            Directory::Fixed(names) | Directory::Dataset(names, _) => {
                let dataset = matches!(self.directory, Directory::Dataset(..));
                hash.update([if dataset { 2 } else { 3 }]);
                hash.update((names.len() as u64).to_le_bytes());
                for name in names {
                    field(&mut hash, Some(name));
                }
                if dataset {
                    // An explicit dataset selects all parts of exactly these names.
                    return hash.finalize().into();
                }
            }
        }
        for p in &self.patterns {
            field(&mut hash, p.graph.as_deref());
            field(&mut hash, p.predicate.as_deref());
        }
        hash.finalize().into()
    }
    pub(super) fn graphs(names: &BTreeSet<String>) -> Option<Self> {
        if names.len() > 64 {
            return None;
        }
        Some(Self {
            fingerprint: Default::default(),
            patterns: Self::graph_patterns(names),
            directory: Directory::All,
        })
    }
    /// Every part of each input AND target graph is required. Predicate
    /// pruning here could miss a duplicate to mask or a section to drop.
    pub(super) fn update<'a>(
        operations: impl IntoIterator<Item = &'a spargebra::GraphUpdateOperation>,
    ) -> Option<Self> {
        use spargebra::{
            GraphUpdateOperation as Op,
            algebra::GraphTarget,
            term::{GraphName, GraphNamePattern},
        };
        fn data_graph(name: &GraphName) -> &str {
            match name {
                GraphName::NamedNode(n) => n.as_str(),
                GraphName::DefaultGraph => "",
            }
        }
        let mut names = BTreeSet::new();
        for op in operations {
            match op {
                Op::Create { graph, .. } => {
                    names.insert(graph.as_str().to_owned());
                }
                Op::Clear { graph, .. } | Op::Drop { graph, .. } => {
                    let name = match graph {
                        GraphTarget::NamedNode(n) => n.as_str(),
                        GraphTarget::DefaultGraph => "",
                        _ => return None,
                    };
                    names.insert(name.to_owned());
                }
                Op::InsertData { data } => {
                    for q in data {
                        names.insert(data_graph(&q.graph_name).to_owned());
                    }
                }
                Op::DeleteData { data } => {
                    for q in data {
                        names.insert(data_graph(&q.graph_name).to_owned());
                    }
                }
                Op::DeleteInsert {
                    delete,
                    insert,
                    pattern,
                    using: None,
                } => {
                    for graph in delete
                        .iter()
                        .map(|q| &q.graph_name)
                        .chain(insert.iter().map(|q| &q.graph_name))
                    {
                        let name = match graph {
                            GraphNamePattern::NamedNode(n) => n.as_str(),
                            GraphNamePattern::DefaultGraph => "",
                            GraphNamePattern::Variable(_) => return None,
                        };
                        names.insert(name.to_owned());
                    }
                    let mut reads = Self {
                        fingerprint: Default::default(),
                        patterns: vec![],
                        directory: Directory::Fixed(names),
                    };
                    reads.walk(pattern, Some(""))?;
                    let Directory::Fixed(fixed) = reads.directory else {
                        return None;
                    };
                    names = fixed;
                    if reads
                        .patterns
                        .iter()
                        .any(|p| p.graph.as_deref() == Some(""))
                    {
                        names.insert(String::new());
                    }
                }
                _ => return None,
            }
        }
        Self::exact(names)
    }
    // Only for Selection::update, whose patterns are exact graphs with no
    // predicate restriction. The directory and part roots must be siblings
    // in the same snapshot. Default graph data has no directory key.
    pub(super) fn existing_update_graphs(&self, names: &[bytes::Bytes]) -> Result<Self> {
        let mut existing = BTreeSet::new();
        for name in names {
            existing.insert(from_utf8(name)?.to_owned());
        }
        if self.patterns.iter().any(|p| p.graph.as_deref() == Some("")) {
            existing.insert(String::new());
        }
        Ok(Self {
            fingerprint: Default::default(),
            patterns: Self::graph_patterns(&existing),
            directory: Directory::Fixed(existing),
        })
    }
    pub(super) fn exact(mut names: BTreeSet<String>) -> Option<Self> {
        let mut s = Self::graphs(&names)?;
        names.remove("");
        s.directory = Directory::Fixed(names);
        Some(s)
    }
    pub(super) fn one(name: &str) -> Option<Self> {
        Self::exact(BTreeSet::from([name.to_owned()]))
    }
    pub(super) fn exact_names(&self) -> Option<std::collections::HashSet<[u8; 32]>> {
        let names = self.fixed_graphs()?;
        if self.patterns.iter().any(|p| p.graph.is_none()) {
            return None;
        }
        let mut out = names
            .iter()
            .map(|n| Sha256::digest(n.as_bytes()).into())
            .collect::<std::collections::HashSet<_>>();
        if self.patterns.iter().any(|p| p.graph.as_deref() == Some("")) {
            out.insert(Sha256::digest(b"").into());
        }
        Some(out)
    }
    pub(super) fn single_graph(&self) -> Option<&str> {
        match self.patterns.as_slice() {
            [pattern] => pattern.graph.as_deref(),
            _ => None,
        }
    }
    pub(super) fn has_patterns(&self) -> bool {
        !self.patterns.is_empty()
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
    pub(super) fn parse(q: &Query, union: bool) -> Option<Self> {
        if let Some(dataset) = q.dataset() {
            // Every part visible to this query belongs to the explicit dataset,
            // even for nested patterns that the simple algebra walker skips.
            let names: BTreeSet<_> = dataset
                .default
                .iter()
                .chain(dataset.named.iter().flatten())
                .map(|g| g.as_str().to_owned())
                .collect();
            let bits = names.iter().map(|g| probes(g)).collect();
            return Some(Self {
                fingerprint: Default::default(),
                patterns: Vec::new(),
                directory: Directory::Dataset(names, bits),
            });
        }
        let (Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. }) = q
        else {
            return None;
        };
        let mut s = Self {
            fingerprint: Default::default(),
            patterns: vec![],
            directory: Directory::Fixed(BTreeSet::new()),
        };
        if let Some((prefix, inner)) = graph_prefix(pattern) {
            s.walk(inner, None)?;
            s.directory = Directory::Prefix(prefix.to_owned());
        } else {
            s.walk(pattern, if union { None } else { Some("") })?;
        }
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
            Directory::All | Directory::Prefix(_) => None,
            Directory::Fixed(names) | Directory::Dataset(names, _) => Some(names),
        }
    }
    pub fn includes_graph(&self, name: &str) -> bool {
        match &self.directory {
            Directory::Prefix(prefix) => !name.is_empty() && name.starts_with(prefix),
            _ => self.fixed_graphs().is_none_or(|names| names.contains(name)),
        }
    }
    /// Graph keys are UTF-8 IRIs in byte order. Descend only if the
    /// half-open interval of a child contains a requested graph name.
    pub fn graph_range(&self, low: &[u8], high: Option<&[u8]>) -> Result<bool> {
        if let Directory::Prefix(prefix) = &self.directory {
            let key = prefix.as_bytes();
            // Any key after the prefix that doesn't start with it is past
            // the entire prefix interval. No synthetic UTF-8 successor needed.
            return Ok(low.starts_with(key) || (low < key && high.is_none_or(|end| end > key)));
        }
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
        if summary.len() != WIDTH {
            return true;
        }
        if let Directory::Dataset(_, bits) = &self.directory {
            return bits.iter().any(|positions| {
                positions
                    .iter()
                    .all(|&b| summary[(b / 8) as usize] & (1 << (b % 8)) != 0)
            });
        }
        self.patterns.iter().any(|p| {
            p.required
                .0
                .iter()
                .zip(summary)
                .all(|(need, b)| b & need == *need)
        })
    }
    pub fn matches(&self, c: &CatalogView) -> bool {
        if matches!(self.directory, Directory::Prefix(_)) && !self.includes_graph(graph(c)) {
            return false;
        }
        if let Directory::Dataset(names, _) = &self.directory {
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

// Restrict only a mandatory GRAPH whose variable is tested outside it.
// Keep the original FILTER in the evaluator. An EXISTS, another graph,
// or a filter scoped to just one UNION/OPTIONAL branch must not restrict
// the rest of the dataset.
fn starts_with(e: &Expression) -> Option<(&oxrdf::Variable, &str)> {
    let Expression::FunctionCall(Function::StrStarts, args) = e else {
        return None;
    };
    let [
        Expression::FunctionCall(Function::Str, arg),
        Expression::Literal(prefix),
    ] = args.as_slice()
    else {
        return None;
    };
    let [Expression::Variable(v)] = arg.as_slice() else {
        return None;
    };
    (prefix.datatype() == oxrdf::vocab::xsd::STRING).then_some((v, prefix.value()))
}
fn graph_prefix(mut p: &G) -> Option<(&str, &G)> {
    while let G::Project { inner, .. }
    | G::Slice { inner, .. }
    | G::Distinct { inner }
    | G::Reduced { inner } = p
    {
        p = inner;
    }
    let G::Filter { expr, inner } = p else {
        return None;
    };
    let G::Graph {
        name: NamedNodePattern::Variable(g),
        inner,
    } = inner.as_ref()
    else {
        return None;
    };
    let (var, prefix) = starts_with(expr)?;
    if var != g {
        return None;
    }
    let mut body = inner.as_ref();
    while let G::Filter { expr, inner } = body {
        starts_with(expr)?;
        body = inner;
    }
    matches!(body, G::Bgp { .. }).then_some((prefix, body))
}

/// A single SPARQL query bound to a pinned version and its candidate segments.
pub struct PreparedSnapshot {
    pub version: u64,
    pub timestamp_micros: Option<u64>,
    reader: Reader,
    query: std::sync::Arc<Query>,
    // Drop the reader and its leases before starting the idle timer.
    _pin_usage: Option<super::query_pin::Usage>,
}
impl PreparedSnapshot {
    pub(super) fn graph_view(
        plan: &super::reuse::Parsed,
        mut reader: crate::reader::Reader,
        version: u64,
        union: bool,
    ) -> Result<Self> {
        reader.policy.union = union;
        Ok(Self {
            version,
            timestamp_micros: None,
            reader,
            query: plan.query.clone(),
            _pin_usage: None,
        })
    }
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
        self.reader.parsed_stream((*self.query).clone())
    }
    /// Preserve RDF term types for protocol serializers on both query plans.
    pub fn execute_rdf_stream(&self) -> Result<QueryStream<'_, oxrdf::Term>> {
        self.reader
            .project_stream((*self.query).clone(), oxrdf::Term::clone)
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
        let plan = self.0.reuse.parse(text, union, self.0.options.lazy)?;
        let mut cache = Cache::reader(&self.0);
        let view = self.open_view(target, &mut cache, true)?;
        let mut reader = view
            .selected
            .filtered(view.lease, &mut cache, plan.selection.as_ref())?;
        reader.policy.union = union;
        Ok(PreparedSnapshot {
            version: view.version,
            timestamp_micros: view.time,
            reader,
            query: plan.query.clone(),
            _pin_usage: view.usage,
        })
    }
}

#[cfg(test)]
mod dataset_tests {
    use super::*;

    #[test]
    fn explicit_graph_probes_match_full_summary_masks() -> Result<()> {
        let names = BTreeSet::from(["urn:a".to_string(), "urn:b".to_string()]);
        let full = Selection::graphs(&names).unwrap();
        let q = spargebra::SparqlParser::new()
            .parse_query("SELECT * FROM <urn:a> FROM NAMED <urn:b> WHERE { ?s ?p ?o }")?;
        let compact = Selection::parse(&q, false).unwrap();
        assert_eq!(compact.fixed_graphs(), Some(&names));
        assert!(compact.may_match(&[]));
        assert!(!compact.may_match(&[0; WIDTH]));
        for n in 0..256 {
            let mut summary = Summary::default();
            add(&mut summary.0[32..], "urn:a");
            add(&mut summary.0[..32], &format!("urn:{n}"));
            assert_eq!(compact.may_match(&summary.0), full.may_match(&summary.0));
            add(
                &mut summary.0[..32],
                if n % 2 == 0 { "urn:a" } else { "urn:b" },
            );
            assert!(compact.may_match(&summary.0));
        }
        Ok(())
    }
}
