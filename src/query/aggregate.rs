//! Exact shortcuts for a single triple pattern. Statistics used by the planner
//! are never an answer. Unknown overlap delegates to the ordinary set scan.
use super::{
    Expression, G, GraphScope, NamedNodePattern, Pattern, Query, QueryStream, Reader, TERMS,
    index::IndexRange,
};
use crate::{
    reader::{BATCH, Kind},
    spareval::{ExpressionTerm, cmp_terms},
};
use anyhow::{Context, Result};
use oxrdf::{Literal, Term, Variable};
use spargebra::{
    algebra::{AggregateExpression as Agg, AggregateFunction as Fun},
    term::TermPattern,
};
use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap},
};

enum Op {
    Ask,
    Count,
    Groups(usize),
    Extreme(usize, Ordering),
}

struct Plan<'a> {
    graph: Option<&'a str>,
    pattern: Pattern,
    vars: &'a [Variable],
    op: Op,
}

fn parse<'a>(q: &'a Query) -> Option<Plan<'a>> {
    let (body, vars, aggregate) = match q {
        Query::Ask {
            dataset: None,
            pattern: G::Project { inner, .. },
            ..
        } => (inner.as_ref(), &[][..], None),
        Query::Ask {
            dataset: None,
            pattern,
            ..
        } => (pattern, &[][..], None),
        Query::Select {
            dataset: None,
            pattern:
                G::Project {
                    inner,
                    variables: vars,
                },
            ..
        } => {
            let G::Extend {
                inner,
                variable: alias,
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
            let [(id, agg)] = aggregates.as_slice() else {
                return None;
            };
            if id != result || !vars.contains(alias) || vars.len() != variables.len() + 1 {
                return None;
            }
            (inner.as_ref(), vars.as_slice(), Some((variables, agg)))
        }
        _ => return None,
    };
    let (graph, body) = match body {
        G::Graph {
            name: NamedNodePattern::NamedNode(n),
            inner,
        } => (Some(n.as_str()), inner.as_ref()),
        p => (None, p),
    };
    let G::Bgp { patterns } = body else {
        return None;
    };
    let [t] = patterns.as_slice() else {
        return None;
    };
    let slot = |term: &'a TermPattern| match term {
        TermPattern::Variable(v) => Some((Some(v), None)),
        TermPattern::BlankNode(_) => None,
        value => Some((None, Some(value.to_string()))),
    };
    let (s, sv) = slot(&t.subject)?;
    let (o, ov) = slot(&t.object)?;
    let (p, pv) = match &t.predicate {
        NamedNodePattern::Variable(v) => (Some(v), None),
        n => (None, Some(n.to_string())),
    };
    let columns = [s, p, o];
    for (i, v) in columns.iter().enumerate() {
        if v.is_some() && columns[..i].contains(v) {
            return None;
        }
    }
    let op = match aggregate {
        None => Op::Ask,
        Some((groups, agg)) => {
            let column = match agg {
                Agg::CountSolutions { distinct: false } => None,
                Agg::FunctionCall {
                    expr: Expression::Variable(v),
                    distinct: false,
                    ..
                } => Some(columns.iter().position(|c| *c == Some(v))?),
                _ => return None,
            };
            match (agg, groups.as_slice()) {
                (
                    Agg::CountSolutions { .. }
                    | Agg::FunctionCall {
                        name: Fun::Count, ..
                    },
                    [],
                ) => Op::Count,
                (
                    Agg::CountSolutions { .. }
                    | Agg::FunctionCall {
                        name: Fun::Count, ..
                    },
                    [group],
                ) if Some(group) == p => Op::Groups(vars.iter().position(|x| x == group)?),
                (Agg::FunctionCall { name: Fun::Min, .. }, []) => {
                    Op::Extreme(column?, Ordering::Less)
                }
                (Agg::FunctionCall { name: Fun::Max, .. }, []) => {
                    Op::Extreme(column?, Ordering::Greater)
                }
                _ => return None,
            }
        }
    };
    Some(Plan {
        graph,
        pattern: [sv, pv, ov],
        vars,
        op,
    })
}

fn disjoint(parts: &[(usize, crate::catalog::SectionRef<'_>, Option<u32>)]) -> bool {
    if parts.len() < 2 {
        return true;
    }
    let Some(mut bounds) = parts
        .iter()
        .map(|(_, s, _)| s.subject_bounds())
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    bounds.sort_unstable();
    bounds.windows(2).all(|pair| pair[0][1] < pair[1][0])
}

pub(super) fn execute<'a, T: 'a>(
    rd: &'a Reader,
    q: &Query,
    project: fn(&Term) -> T,
) -> Result<Option<QueryStream<'a, T>>> {
    let Some(plan) = parse(q) else {
        return Ok(None);
    };
    let unrestricted = plan.pattern.iter().all(Option::is_none);
    let graph = match plan.graph {
        Some(name) => rd.graph_id(name).map(|id| GraphScope::One(Some(id))),
        None if rd.policy.union => Some(GraphScope::All),
        None => Some(GraphScope::One(None)),
    };
    let mut parts = vec![];
    if let Some(graph) = graph {
        rd.visit_candidates(&plan.pattern, graph, None, |i, _, s, id| {
            parts.push((i, s, id));
            Ok(())
        })?;
    }
    if matches!(plan.op, Op::Groups(_)) && rd.memory.options.workspace_bytes != 0 {
        return Ok(None);
    }
    if matches!(plan.op, Op::Count | Op::Groups(_)) && !disjoint(&parts) {
        return Ok(None);
    }
    let vars = plan.vars.iter().map(|v| v.as_str().to_owned()).collect();
    let mut count = 0u64;
    let mut groups = HashMap::<Term, u64>::new();
    let mut best: Option<ExpressionTerm> = None;
    let max = rd.policy.max_select_rows;
    let mut covered = 0;
    'part: for (at, &(i, s, local)) in parts.iter().enumerate() {
        rd.check_cancelled()?;
        let deleted = rd.deleted.get(i, s.start);
        if unrestricted && matches!(plan.op, Op::Count | Op::Ask) {
            let n = s
                .triples
                .checked_sub(deleted.map_or(0, |d| d.len() as u64))
                .context("invalid masked count")?;
            if matches!(plan.op, Op::Ask) && n > 0 {
                return Ok(Some(QueryStream::Ask(true)));
            }
            count = count.checked_add(n).context("aggregate overflow")?;
            continue;
        }
        if at >= covered && !matches!(plan.op, Op::Ask) {
            let batch: Vec<_> = parts[at..]
                .iter()
                .take(BATCH)
                .map(|&(i, s, _)| (i, s))
                .collect();
            covered = at + rd.prefetch_batch(&batch)?;
        }
        let view = rd.section(i, s);
        let dict = view.dict()?;
        let column = match plan.op {
            Op::Groups(_) => Some(1),
            Op::Extreme(j, _) => Some(j),
            _ => None,
        };
        let mut ids = [None; 3];
        for (slot, term) in plan.pattern.iter().enumerate() {
            if let Some(t) = term {
                if slot == 1 && local.is_some() {
                    ids[slot] = local;
                    continue;
                }
                let Some(id) = view.lookup(&dict, t.as_bytes())? else {
                    continue 'part;
                };
                ids[slot] = Some(id);
            }
        }
        let range = match column {
            // Equal values can still have different lexical representations.
            // Keep the regular SPO encounter order for object MIN/MAX ties.
            Some(j) if unrestricted && j != 2 => IndexRange::by_column(j),
            _ => IndexRange::new(ids),
        };
        let mut previous = None;
        let mut run = 0u64;
        let mut flush = |id: u32, n: u64| -> Result<()> {
            let pos = id as usize;
            let block = view.dictionary_block(&dict, pos)?;
            let page = dict.block(pos / TERMS, pos % TERMS / dict.frame_terms, &block)?;
            let term: Term = std::str::from_utf8(&page.word(pos % dict.frame_terms)?)?.parse()?;
            match plan.op {
                Op::Groups(_) => *groups.entry(term).or_default() += n,
                Op::Extreme(_, order) => {
                    let value = ExpressionTerm::from(term);
                    if best.is_none() || cmp_terms(Some(&value), best.as_ref()) == order {
                        best = Some(value)
                    }
                }
                _ => unreachable!(),
            }
            Ok(())
        };
        for page in range.pages(&view, &dict, None)? {
            rd.check_cancelled()?;
            let (data, _) = page?;
            // Limit dictionary prefetch to the aggregate column on this leaf.
            if let Some(j) = column
                && !rd.policy.single
                && !rd.has_small(i, s)
            {
                let ids = range
                    .rows(&data)
                    .filter(|r| !deleted.is_some_and(|m| m.contains(r)))
                    .map(|r| r[j]);
                if dict.frames.bytes > 0 {
                    view.gather_frames(&dict, ids)?;
                } else {
                    let needed: BTreeSet<_> = ids.map(|id| id as usize / TERMS).collect();
                    let pins = needed
                        .into_iter()
                        .map(|idx| &dict.pages[idx])
                        .collect::<Vec<_>>();
                    view.gather(&pins, Kind::dictionary(&dict))?;
                }
            }
            for row in range.rows(&data) {
                if deleted.is_some_and(|m| m.contains(&row)) {
                    continue;
                }
                if matches!(plan.op, Op::Ask) {
                    return Ok(Some(QueryStream::Ask(true)));
                }
                if let Some(j) = column {
                    let id = row[j];
                    if let Some(prev) = previous
                        && prev != id
                    {
                        flush(prev, run)?;
                        run = 0;
                    }
                    previous = Some(id);
                    run += 1;
                } else {
                    count += 1
                }
            }
        }
        if let Some(prev) = previous {
            flush(prev, run)?
        }
    }
    let number = move |n| Some(project(&Term::Literal(Literal::from(n))));
    let cell = match plan.op {
        Op::Ask => return Ok(Some(QueryStream::Ask(false))),
        Op::Groups(index) => {
            let rows = groups.into_iter().map(move |(p, n)| {
                let mut row = vec![Some(project(&p)), number(n)];
                row.swap(0, index);
                Ok(row)
            });
            return Ok(Some(QueryStream::select(vars, rows, max)));
        }
        Op::Count => number(count),
        Op::Extreme(..) => best.map(|v| project(&v.into())),
    };
    Ok(Some(QueryStream::select(
        vars,
        std::iter::once(Ok(vec![cell])),
        max,
    )))
}
