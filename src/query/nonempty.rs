//! Exact graph existence from the active catalog. Do not assume graph presence
//! implies triple presence. In particular CREATE and CLEAR both leave a name.
use super::{Expression, G, NamedNode, NamedNodePattern, Query, QueryStream, Reader, Term};
use anyhow::{Context, Result};
use spargebra::term::TermPattern;

pub(super) fn target(q: &Query) -> Option<&str> {
    let Query::Select {
        dataset: None,
        pattern: G::Project { inner, variables },
        ..
    } = q
    else {
        return None;
    };
    let [g] = variables.as_slice() else {
        return None;
    };
    let G::Filter {
        expr: Expression::Exists(check),
        inner,
    } = inner.as_ref()
    else {
        return None;
    };
    let G::Graph {
        name: NamedNodePattern::Variable(outer),
        inner,
    } = inner.as_ref()
    else {
        return None;
    };
    if outer != g || !matches!(inner.as_ref(), G::Bgp{patterns} if patterns.is_empty()) {
        return None;
    }
    let check = match check.as_ref() {
        G::Slice {
            start: 0,
            length: Some(1),
            inner,
        } => match inner.as_ref() {
            G::Project {
                variables: vars,
                inner,
            } if vars == variables => inner.as_ref(),
            _ => return None,
        },
        graph @ G::Graph { .. } => graph,
        _ => return None,
    };
    let G::Graph {
        name: NamedNodePattern::Variable(n),
        inner,
    } = check
    else {
        return None;
    };
    let G::Bgp { patterns } = inner.as_ref() else {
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
    (n == g && s != o && s != p && p != o && ![s, p, o].contains(&g)).then_some(g.as_str())
}

impl Reader {
    // Count only visible occurrences within a section. Two sections may
    // contain the same live triple, which cannot change the existence test.
    pub(super) fn nonempty_graphs<'a, T: 'a>(
        &'a self,
        name: &str,
        project: fn(&Term) -> T,
    ) -> Result<QueryStream<'a, T>> {
        let mut live = vec![false; self.catalog.graph_count()];
        for i in 0..self.catalog.segment_count() {
            self.check_cancelled()?;
            let Some(g) = self.catalog.segment_graph(i) else {
                continue;
            };
            if live[g as usize] {
                continue;
            }
            for s in self.catalog.sections(i) {
                let removed = self.deleted.get(i, s.start).map_or(0, |m| m.len() as u64);
                if s.triples
                    .checked_sub(removed)
                    .context("invalid masked count")?
                    > 0
                {
                    live[g as usize] = true;
                    break;
                }
            }
        }
        self.record(|m| m.indexed_aggregates += 1);
        let rows = self
            .catalog
            .graph_names()
            .zip(live)
            .filter(|(_, ok)| *ok)
            .map(move |(g, _)| {
                self.check_cancelled()?;
                Ok(vec![Some(project(&Term::NamedNode(NamedNode::new(g)?)))])
            });
        Ok(QueryStream::select(
            vec![name.to_owned()],
            rows,
            self.policy.max_select_rows,
        ))
    }
}
