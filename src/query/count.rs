//! Only an unrestricted triple pattern in one graph has the exact cardinality
//! stored in the pinned activity tree. Reject any other algebra.
use super::{Expression, G, NamedNodePattern, Query};
use spargebra::algebra::AggregateExpression;
use spargebra::term::TermPattern;

pub(super) fn target(q: &Query, union: bool) -> Option<(&str, &str)> {
    let Query::Select {
        dataset: None,
        pattern: G::Project { inner, variables },
        ..
    } = q
    else {
        return None;
    };
    let [alias] = variables.as_slice() else {
        return None;
    };
    let G::Extend {
        inner,
        variable,
        expression: Expression::Variable(result),
    } = inner.as_ref()
    else {
        return None;
    };
    let G::Group {
        inner,
        variables,
        aggregates,
    } = inner.as_ref()
    else {
        return None;
    };
    let [(id, AggregateExpression::CountSolutions { distinct: false })] = aggregates.as_slice()
    else {
        return None;
    };
    if alias != variable || id != result || !variables.is_empty() {
        return None;
    }
    let (graph, pattern) = match inner.as_ref() {
        G::Graph {
            name: NamedNodePattern::NamedNode(name),
            inner,
        } => (name.as_str(), inner.as_ref()),
        p if !union => ("", p),
        _ => return None,
    };
    let G::Bgp { patterns } = pattern else {
        return None;
    };
    let [t] = patterns.as_slice() else {
        return None;
    };
    let (TermPattern::Variable(s), NamedNodePattern::Variable(p), TermPattern::Variable(o)) =
        (&t.subject, &t.predicate, &t.object)
    else {
        return None;
    };
    (s != p && p != o && s != o).then_some((graph, alias.as_str()))
}
