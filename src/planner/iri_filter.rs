//! Give index and join selection the constant in FILTER(?v = <iri>).
use oxrdf::{NamedNode, Variable};
use spargebra::{
    Query,
    algebra::{Expression as E, GraphPattern as G},
    term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern},
};
use std::{collections::BTreeMap, mem::take};

pub(crate) fn push_down(query: &mut Query) {
    let pattern = match query {
        Query::Select { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Describe { pattern, .. }
        | Query::Ask { pattern, .. } => pattern,
    };
    visit(pattern);
}

// A filter may constrain only its own mandatory BGP. Visit other scopes
// independently, without carrying bindings into or out of them.
fn visit(pattern: &mut G) {
    match pattern {
        G::Filter { expr, inner } => {
            let G::Bgp { patterns } = inner.as_mut() else {
                return visit(inner);
            };
            let Some(values) = bind_iris(patterns, expr) else {
                return;
            };
            let joined = G::Join {
                left: Box::new(values),
                right: take(inner),
            };
            // A conjunction can still contain residual or conflicting tests.
            if matches!(expr, E::And(..)) {
                **inner = joined;
            } else {
                *pattern = joined;
            }
        }
        G::Join { left, right }
        | G::LeftJoin { left, right, .. }
        | G::Union { left, right }
        | G::Minus { left, right } => {
            visit(left);
            visit(right);
        }
        G::Graph { inner, .. }
        | G::Extend { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Project { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Slice { inner, .. }
        | G::Group { inner, .. } => visit(inner),
        #[cfg(feature = "lateral")]
        G::Lateral { .. } => (),
        G::Service { .. } | G::Bgp { .. } | G::Path { .. } | G::Values { .. } => (),
    }
}

fn bind_iris(patterns: &mut [TriplePattern], expr: &E) -> Option<G> {
    let mut constants = BTreeMap::new();
    collect(expr, &mut constants);
    if constants.is_empty() {
        return None;
    }
    for triple in patterns {
        for term in [&mut triple.subject, &mut triple.object] {
            if let TermPattern::Variable(v) = term
                && let Some((iri, used)) = constants.get_mut(v)
            {
                *term = TermPattern::NamedNode((*iri).clone());
                *used = true;
            }
        }
        if let NamedNodePattern::Variable(v) = &triple.predicate
            && let Some((iri, used)) = constants.get_mut(v)
        {
            triple.predicate = NamedNodePattern::NamedNode((*iri).clone());
            *used = true;
        }
    }
    // A one-row VALUES restores every replaced variable, including
    // SELECT *, and checks compatibility with incoming bindings.
    // Never introduce a binding for an absent variable.
    let (variables, row): (Vec<_>, Vec<_>) = constants
        .into_iter()
        .filter(|(_, (_, used))| *used)
        .map(|(v, (iri, _))| (v.clone(), Some(GroundTerm::NamedNode(iri.clone()))))
        .unzip();
    if variables.is_empty() {
        return None;
    }
    Some(G::Values {
        variables,
        bindings: vec![row],
    })
}

// Only necessary conjuncts qualify. IRI equality implies RDF identity,
// whereas, for example, distinct integer literals can compare equal.
fn collect<'a>(expr: &'a E, out: &mut BTreeMap<&'a Variable, (&'a NamedNode, bool)>) {
    match expr {
        E::And(a, b) => {
            collect(a, out);
            collect(b, out);
        }
        E::Equal(a, b) | E::SameTerm(a, b) => {
            if let (E::Variable(v), E::NamedNode(iri)) | (E::NamedNode(iri), E::Variable(v)) =
                (a.as_ref(), b.as_ref())
            {
                out.entry(v).or_insert((iri, false));
            }
        }
        _ => (),
    }
}
