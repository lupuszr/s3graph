//! A correlated EXISTS inside the vector service is a semijoin before top K.
//! An outer graph pattern is a bag join after top K. Never commute these.
pub(crate) mod answer;
pub(crate) mod follow;
use crate::{
    reader::Reader,
    spareval::{QueryEvaluator, QueryResults},
    tx::projection::Statement,
};
use anyhow::{Result, bail, ensure};
use oxrdf::{NamedNodeRef, Term, Variable};
use spargebra::{
    Query,
    algebra::{Expression as E, GraphPattern as G},
    term::NamedNodePattern as Name,
};
use std::collections::HashSet;

/// Physical controls for the two sides of a local vector search.
#[derive(Clone, Copy, Debug)]
pub struct VectorPlanning {
    /// Evaluate cosine only for documents with a qualifying owner.
    pub prefilter: bool,
    /// Use a small top K to bind downstream graph lookups.
    pub probe: bool,
}
impl Default for VectorPlanning {
    fn default() -> Self {
        Self {
            prefilter: true,
            probe: cfg!(feature = "lateral"),
        }
    }
}
impl Reader {
    /// Stock execution preserves scoped top K but disables both shortcuts.
    pub fn set_vector_planning(&mut self, options: VectorPlanning) {
        self.vector_planning = options;
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct VectorMetrics {
    pub searches: u64,
    pub prefilters: u64,
    pub rdf_rows: u64,
    pub rdf_keys: u64,
    pub rdf_reads: u64,
    pub rdf_bytes: u64,
    pub cosines: u64,
    pub eligible: u64,
    pub probes: u64,
    pub linked_entities: u64,
    /// Unique generated aliases used only as ranking evidence.
    pub weak_entities: u64,
    /// Eligible anchors that received a soft entity bonus.
    pub boosted: u64,
    pub entity_fallbacks: u64,
    pub ontology_cosines: u64,
    pub verified_paths: u64,
    pub masked_questions: u64,
    pub predicate_matches: u64,
    pub follow_probes: u64,
    pub follow_rows: u64,
    pub follow_hits: u64,
    pub policy_scored: u64,
    pub policy_reordered: u64,
    pub plans_generated: u64,
    pub plans_executed: u64,
    pub plans_too_broad: u64,
    pub plan_probes: u64,
    pub plan_rows: u64,
    pub direct_attempts: u64,
    pub direct_exits: u64,
    pub expansion_stops: u64,
    pub expansion_reads: u64,
    pub expansion_gets: u64,
    pub expansion_bytes: u64,
    pub verification_reads: u64,
    pub verification_gets: u64,
    pub verification_bytes: u64,
    pub verification_us: u64,
}

/// Fields are in canonical SPO order irrespective of parameter order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Scope {
    pattern: G,
    columns: [Option<Variable>; 3],
}

// Only comparisons between constants or variables bound in the same
// mandatory subpattern. No correlated FILTER-only names or nested SERVICE.
fn local(e: &E, inner: &G) -> bool {
    match e {
        E::NamedNode(_) | E::Literal(_) => true,
        E::Variable(v) => {
            let mut bound = false;
            inner.on_in_scope_variable(|x| bound |= x == v);
            bound
        }
        E::And(a, b)
        | E::Or(a, b)
        | E::Equal(a, b)
        | E::SameTerm(a, b)
        | E::Greater(a, b)
        | E::GreaterOrEqual(a, b)
        | E::Less(a, b)
        | E::LessOrEqual(a, b) => local(a, inner) && local(b, inner),
        E::Not(a) => local(a, inner),
        E::In(a, xs) => local(a, inner) && xs.iter().all(|x| local(x, inner)),
        _ => false,
    }
}

fn validate(p: &G, graph: Option<&Variable>, inside: bool) -> Result<()> {
    match p {
        G::Graph { name, inner } if !inside => {
            if let Name::Variable(v) = name {
                ensure!(Some(v) == graph, "scope graph variable must be vec:graph");
            }
            validate(inner, graph, true)
        }
        G::Join { left, right } => {
            validate(left, graph, inside)?;
            validate(right, graph, inside)
        }
        G::Filter { inner, expr } if local(expr, inner) => validate(inner, graph, inside),
        G::Bgp { patterns } if inside && !patterns.is_empty() => {
            if let Some(graph) = graph {
                let mut reused = false;
                p.on_in_scope_variable(|v| reused |= graph == v);
                ensure!(!reused, "vec:graph may only name the scope graph");
            }
            Ok(())
        }
        _ => bail!("expected mandatory GRAPH patterns and local comparisons in vec:search EXISTS"),
    }
}

impl Scope {
    pub(crate) fn new(
        pattern: &G,
        mut columns: [Option<Variable>; 3],
        graph: Option<&Variable>,
        outputs: &[Variable],
    ) -> Result<Self> {
        validate(pattern, graph, false)?;
        let mut vars = HashSet::new();
        pattern.on_in_scope_variable(|v| {
            vars.insert(v);
        });
        for v in outputs {
            ensure!(
                !vars.contains(v) || Some(v) == graph || columns.iter().flatten().any(|x| x == v),
                "EXISTS cannot depend on match, score or context"
            );
        }
        for col in &mut columns {
            if col.as_ref().is_some_and(|v| !vars.contains(v)) {
                *col = None;
            }
        }
        ensure!(
            columns.iter().any(Option::is_some),
            "EXISTS must share a subject, predicate or object"
        );
        Ok(Self {
            pattern: pattern.clone(),
            columns,
        })
    }

    pub(crate) fn execute(&self, rd: &Reader, graph: &str, m: &mut VectorMetrics) -> Result<Keys> {
        // The private transaction reader can see other graphs, so constrain
        // the dataset even when a snapshot reader was already routed to one.
        let vars: Vec<_> = self.columns.iter().flatten().cloned().collect();
        let q = Query::Select {
            dataset: None,
            base_iri: None,
            pattern: G::Project {
                inner: Box::new(self.pattern.clone()),
                variables: vars,
            },
        };
        let mut eval = QueryEvaluator::new();
        if let Some(t) = &rd.cancellation {
            eval = eval.with_cancellation_token(t.clone());
        }
        let before = {
            let s = rd.stats.borrow();
            (s.reads, s.bytes)
        };
        let mut plan = eval.prepare(&q);
        plan.dataset_mut()
            .set_available_named_graphs(vec![NamedNodeRef::new(graph)?.into_owned().into()]);
        let QueryResults::Solutions(rows) = plan.execute(rd)? else {
            bail!("expected RDF bindings")
        };
        let mut keys = Keys::new(&self.columns, rd);
        for row in rows {
            rd.check_cancelled()?;
            let row = row?;
            m.rdf_rows += 1;
            let mut terms = [None, None, None];
            for (slot, var) in terms.iter_mut().zip(&self.columns) {
                if let Some(v) = var {
                    *slot = Some(
                        row.get(v)
                            .ok_or_else(|| anyhow::anyhow!("unbound scope key"))?
                            .clone(),
                    );
                }
            }
            keys.insert(terms)?;
        }
        m.rdf_keys = keys.len() as u64;
        let stats = rd.stats.borrow();
        m.rdf_reads = stats.reads - before.0;
        m.rdf_bytes = stats.bytes - before.1;
        Ok(keys)
    }
}

// The common subject-only lookup borrows the original RDF term. Composite
// keys retain whole tuples so unrelated subject/object pairs cannot match.
pub(crate) struct Keys {
    columns: [bool; 3],
    subjects: HashSet<Term>,
    tuples: HashSet<[Option<Term>; 3]>,
    charge: crate::memory::Reservation,
    bytes: usize,
}
impl Keys {
    fn new(columns: &[Option<Variable>; 3], rd: &Reader) -> Self {
        Self {
            columns: columns.each_ref().map(Option::is_some),
            subjects: HashSet::new(),
            tuples: HashSet::new(),
            charge: rd.memory.working(),
            bytes: 0,
        }
    }
    pub(crate) fn len(&self) -> usize {
        self.subjects.len() + self.tuples.len()
    }
    fn insert(&mut self, mut terms: [Option<Term>; 3]) -> Result<()> {
        let bytes = terms
            .iter()
            .flatten()
            .map(|t| match t {
                Term::NamedNode(n) => n.as_str().len(),
                Term::BlankNode(b) => b.as_str().len(),
                Term::Literal(l) => {
                    l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
                }
            })
            .sum::<usize>();
        let single = self.columns == [true, false, false];
        let added = if single {
            self.subjects.insert(terms[0].take().unwrap())
        } else {
            self.tuples.insert(terms)
        };
        if added {
            let width = if single {
                size_of::<Term>()
            } else {
                size_of::<[Option<Term>; 3]>()
            };
            self.bytes += bytes + 2 * (width + 8);
            ensure!(
                self.charge.resize(self.bytes),
                "vector semijoin exceeds configured workspace"
            );
        }
        Ok(())
    }
    pub(crate) fn accepts(&self, s: &Statement) -> bool {
        if self.columns == [true, false, false] {
            return self.subjects.contains(&s.subject);
        }
        self.tuples.contains(&[
            self.columns[0].then(|| s.subject.clone()),
            self.columns[1].then(|| s.predicate.clone().into()),
            self.columns[2].then(|| s.object.clone()),
        ])
    }
}

/// Only an unconditional local service can share the outer reader during
/// planning. Keep optional, silent, correlated and explicit-dataset calls lazy.
pub(crate) fn mandatory(query: &Query) -> Option<&G> {
    if query.dataset().is_some() {
        return None;
    }
    let (Query::Select { pattern, .. }
    | Query::Construct { pattern, .. }
    | Query::Ask { pattern, .. }) = query
    else {
        return None;
    };
    let mut root = pattern;
    loop {
        root = match root {
            G::Project { inner, .. }
            | G::OrderBy { inner, .. }
            | G::Distinct { inner }
            | G::Reduced { inner }
            | G::Group { inner, .. } => inner,
            G::Slice { inner, length, .. } if *length != Some(0) => inner,
            G::Join { left, right } if matches!(right.as_ref(), G::Graph { .. }) => left,
            G::Join { left, right } if matches!(left.as_ref(), G::Graph { .. }) => right,
            G::Service {
                name: Name::NamedNode(name),
                silent: false,
                inner,
            } if name.as_str() == SERVICE
                && matches!(
                    inner.as_ref(),
                    G::Filter {
                        expr: E::Exists(_),
                        ..
                    }
                ) =>
            {
                return Some(inner);
            }
            _ => return None,
        }
    }
}
pub(crate) const SERVICE: &str = "urn:s3graph:vector:search";

#[cfg(feature = "lateral")]
pub(crate) fn probe(query: &mut Query) -> bool {
    use spargebra::term::TermPattern as T;
    let (Query::Select { pattern, .. }
    | Query::Construct { pattern, .. }
    | Query::Ask { pattern, .. }) = query
    else {
        return false;
    };
    let mut root = pattern;
    while let G::Project { inner, .. }
    | G::OrderBy { inner, .. }
    | G::Distinct { inner }
    | G::Reduced { inner }
    | G::Slice { inner, .. }
    | G::Group { inner, .. }
    | G::Filter { inner, .. } = root
    {
        root = inner;
    }
    let G::Join { left, right } = root else {
        return false;
    };
    let (service, graph) = if matches!(left.as_ref(), G::Service { .. }) {
        (left, right)
    } else {
        (right, left)
    };
    let G::Service {
        name: Name::NamedNode(n),
        inner,
        silent: false,
    } = service.as_ref()
    else {
        return false;
    };
    if n.as_str() != SERVICE {
        return false;
    }
    let parameters = match inner.as_ref() {
        G::Filter {
            expr: E::Exists(_),
            inner,
        } => inner.as_ref(),
        p => p,
    };
    let G::Bgp { patterns } = parameters else {
        return false;
    };
    let mut available = HashSet::new();
    let mut small = false;
    for t in patterns {
        if let Name::NamedNode(p) = &t.predicate {
            match (p.as_str().strip_prefix("urn:s3graph:vector:"), &t.object) {
                (Some("topK"), T::Literal(k)) => {
                    small = k
                        .value()
                        .parse::<usize>()
                        .is_ok_and(|n| (1..=crate::reader::BATCH).contains(&n))
                }
                (Some("subject" | "predicate" | "object" | "graph"), T::Variable(v)) => {
                    available.insert(v);
                }
                _ => {}
            }
        }
    }
    let G::Graph { name, inner } = graph.as_ref() else {
        return false;
    };
    let G::Bgp { patterns } = inner.as_ref() else {
        return false;
    };
    if !small || patterns.is_empty() || matches!(name, Name::Variable(v) if !available.contains(v))
    {
        return false;
    }
    // Require a bound S or O per triple and avoid correlations with
    // arbitrary filters, optional branches or variable-length paths.
    if !patterns.iter().all(|p| {
        [&p.subject, &p.object]
            .iter()
            .any(|t| matches!(t,T::Variable(v) if available.contains(v)))
    }) {
        return false;
    }
    *root = G::Lateral {
        left: std::mem::take(service),
        right: std::mem::take(graph),
    };
    true
}
