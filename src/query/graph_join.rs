//! Keep the general evaluator for grouping, OPTIONAL and graph construction,
//! but give its right-hand scan a graph ID before it opens any RDF segments.
use oxrdf::Variable;
use spargebra::{
    Query,
    algebra::GraphPattern as G,
    term::{GroundTerm, NamedNodePattern as Name, TermPattern as Term},
};
use std::mem::take;

pub(super) fn plan(query: &mut Query) -> u64 {
    let pattern = match query {
        Query::Select { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Describe { pattern, .. } => pattern,
    };
    visit(pattern)
}

fn visit(pattern: &mut G) -> u64 {
    match pattern {
        G::LeftJoin {
            left,
            right,
            expression,
        } => {
            let nested = visit(left) + visit(right);
            if expression.is_some() || !can_probe(left, right) {
                return nested;
            }
            // A OPTIONAL B -> A LATERAL { {} OPTIONAL B }. The empty BGP
            // is the singleton identity. A missing graph still emits A once.
            let input = take(left);
            *pattern = G::Lateral {
                left: input,
                right: Box::new(take(pattern)),
            };
            nested + 1
        }
        G::Join { left, right } | G::Union { left, right } | G::Minus { left, right } => {
            visit(left) + visit(right)
        }
        G::Graph { inner, .. }
        | G::Filter { inner, .. }
        | G::Extend { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Project { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Slice { inner, .. }
        | G::Group { inner, .. } => visit(inner),
        // Keep remote operations and explicitly correlated scopes intact.
        G::Service { .. }
        | G::Lateral { .. }
        | G::Bgp { .. }
        | G::Values { .. }
        | G::Path { .. } => 0,
    }
}

fn can_probe(left: &G, right: &G) -> bool {
    let G::Graph {
        name: Name::Variable(g),
        inner,
    } = right
    else {
        return false;
    };
    let G::Bgp { patterns } = inner.as_ref() else {
        return false;
    };
    let [t] = patterns.as_slice() else {
        return false;
    };
    // Only the unrestricted scan is guaranteed to read every named graph.
    // Leave selective scans, shared triple variables and filters to sparopt.
    let (Term::Variable(s), Name::Variable(p), Term::Variable(o)) =
        (&t.subject, &t.predicate, &t.object)
    else {
        return false;
    };
    if s == p || p == o || s == o || [s, p, o].contains(&g) || !drives_graph(left, g) {
        return false;
    }
    let mut shared = false;
    left.on_in_scope_variable(|v| shared |= v == s || v == p || v == o);
    !shared
}

// A variable in scope can still be unbound. Require a mandatory source on
// every branch. Avoid turning a wildcard scan on the left into a graph probe
// for each triple in that same scan.
fn drives_graph(pattern: &G, g: &Variable) -> bool {
    match pattern {
        G::Bgp { patterns } => patterns.iter().any(|t| {
            matches!(t.predicate, Name::NamedNode(_))
                && (matches!(&t.subject, Term::Variable(v) if v == g)
                    || matches!(&t.object, Term::Variable(v) if v == g))
        }),
        G::Graph { name, inner } => {
            if let G::Bgp { patterns } = inner.as_ref()
                && matches!(name, Name::Variable(v) if v == g)
            {
                return patterns
                    .iter()
                    .any(|t| matches!(t.predicate, Name::NamedNode(_)));
            }
            drives_graph(inner, g)
        }
        G::Values {
            variables,
            bindings,
        } => variables.iter().position(|v| v == g).is_some_and(|i| {
            !bindings.is_empty()
                && bindings
                    .iter()
                    .all(|row| matches!(row.get(i), Some(Some(GroundTerm::NamedNode(_)))))
        }),
        G::Join { left, right } => drives_graph(left, g) || drives_graph(right, g),
        G::Union { left, right } => drives_graph(left, g) && drives_graph(right, g),
        G::LeftJoin { left, .. } | G::Minus { left, .. } | G::Lateral { left, .. } => {
            drives_graph(left, g)
        }
        G::Group {
            variables, inner, ..
        }
        | G::Project { variables, inner } => variables.contains(g) && drives_graph(inner, g),
        G::Filter { inner, .. }
        | G::Extend { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Slice { inner, .. } => drives_graph(inner, g),
        G::Service { .. } | G::Path { .. } => false,
    }
}
