//! Conservative rewrites of the parsed update algebra for graph publication.
use super::*;
use spargebra::{
    GraphUpdateOperation as Op, SparqlParser, Update,
    algebra::{GraphPattern, GraphTarget},
    term::{GraphName, GraphNamePattern, NamedNodePattern, TermPattern},
};

/// Only match a full identity copy. Repeated variables, filters,
/// templates with reordered terms and partial moves use the evaluator.
fn move_endpoints(ops: &[Op]) -> Option<(&oxrdf::NamedNode, &oxrdf::NamedNode)> {
    let [
        Op::Drop {
            graph: GraphTarget::NamedNode(to),
            silent: true,
        },
        Op::DeleteInsert {
            delete,
            insert,
            using: None,
            pattern,
        },
        Op::Drop {
            graph: GraphTarget::NamedNode(from),
            ..
        },
    ] = ops
    else {
        return None;
    };
    if from == to || !delete.is_empty() {
        return None;
    }
    let GraphPattern::Graph {
        name: NamedNodePattern::NamedNode(source),
        inner,
    } = pattern.as_ref()
    else {
        return None;
    };
    let GraphPattern::Bgp { patterns } = inner.as_ref() else {
        return None;
    };
    let ([p], [out]) = (patterns.as_slice(), insert.as_slice()) else {
        return None;
    };
    let (TermPattern::Variable(s), NamedNodePattern::Variable(pred), TermPattern::Variable(o)) =
        (&p.subject, &p.predicate, &p.object)
    else {
        return None;
    };
    if s == o
        || s == pred
        || pred == o
        || source != from
        || !matches!(&out.graph_name, GraphNamePattern::NamedNode(g) if g == to)
        || p.subject != out.subject
        || p.predicate != out.predicate
        || p.object != out.object
    {
        return None;
    }
    Some((from, to))
}

/// A source unconditionally reset and populated by this request can
/// be redirected before writing any RDF or binding a dictionary.
fn redirect(ops: &mut Vec<Op>) -> bool {
    let [
        Op::Drop {
            graph: GraphTarget::NamedNode(temp),
            silent: true,
        },
        Op::InsertData { data },
        tail @ ..,
    ] = ops.as_mut_slice()
    else {
        return false;
    };
    let Some((from, to)) = move_endpoints(tail) else {
        return false;
    };
    if temp != from
        || data.is_empty()
        || !data
            .iter()
            .all(|q| matches!(&q.graph_name, GraphName::NamedNode(g) if g==temp))
    {
        return false;
    }
    for q in data {
        q.graph_name = GraphName::NamedNode(to.clone());
    }
    ops.truncate(3);
    ops.swap(1, 2);
    true
}

/// Move verified segment references. A tail-scoped location that cannot
/// be transferred to another branch is handled by the standard evaluator.
pub(super) fn relink(tx: &mut Transaction, ops: &[Op]) -> Result<Option<String>> {
    use super::super::manifest::Origin;
    let Some((from, to)) = move_endpoints(ops) else {
        return Ok(None);
    };
    let Some(id) = tx.work.graphs.iter().position(|g| g == from.as_str()) else {
        return Ok(None);
    };
    let mut count = 0u64;
    let mut buffers = BTreeMap::new();
    for p in tx
        .work
        .parts
        .iter()
        .filter(|p| p.segment.graph_id == Some(id as u32))
    {
        count += p.segment.sections[0]
            .triples
            .checked_sub(p.deleted.len() as u64)
            .context("invalid mask")?;
        match tx.lease.backend.resolve(&p.blob.name)? {
            Source::Standalone => (),
            Source::Inline(data) => {
                ensure!(
                    data.len() as u64 == p.blob.bytes
                        && super::super::backend::sha(&data) == p.blob.digest,
                    "invalid moved RDF"
                );
                buffers.insert(p.blob.name.clone(), data);
            }
            Source::Packed(_) => return Ok(None),
        }
    }
    if count == 0 || count > super::super::update::MAX_CHANGES as u64 {
        return Ok(None);
    }
    tx.work.buffered.extend(buffers);
    tx.work.clear(
        GraphTarget::NamedNode(to.clone()),
        true,
        true,
        &mut tx.pending,
    )?;
    tx.pending.clear(from.as_str());
    let id = tx
        .work
        .graphs
        .iter()
        .position(|g| g == from.as_str())
        .context("lost MOVE source")?;
    tx.work.graphs[id] = to.as_str().to_owned();
    let physical: Arc<str> = from.as_str().into();
    let occurrence = rand::random();
    for p in tx
        .work
        .parts
        .iter_mut()
        .filter(|p| p.segment.graph_id == Some(id as u32))
    {
        let graph = p
            .origin
            .as_ref()
            .map_or_else(|| physical.clone(), |o| o.graph.clone());
        p.origin = Some(Arc::new(Origin { graph, occurrence }));
        p.dirty = true;
    }
    Ok(Some(to.as_str().to_owned()))
}

/// An overlay can stay external if no operation reads or masks its rows.
/// A silent DROP before first use also consumes all prior occurrences.
fn independent(ops: &[Op]) -> Option<std::collections::BTreeSet<Graph>> {
    let mut resets = std::collections::BTreeSet::new();
    for op in ops {
        let reset = |n: &oxrdf::NamedNode| resets.contains(&graph(n.as_str()));
        match op {
            Op::InsertData { .. } => (),
            Op::Drop {
                silent: true,
                graph: GraphTarget::NamedNode(name),
            } => {
                resets.insert(graph(name.as_str()));
            }
            Op::Drop {
                graph: GraphTarget::NamedNode(name),
                ..
            } if reset(name) => (),
            Op::DeleteInsert {
                pattern,
                using: None,
                delete,
                insert,
            } if delete.is_empty() => {
                let GraphPattern::Graph {
                    name: NamedNodePattern::NamedNode(n),
                    inner,
                } = pattern.as_ref()
                else {
                    return None;
                };
                if !reset(n)
                    || !matches!(inner.as_ref(), GraphPattern::Bgp { .. })
                    || !insert
                        .iter()
                        .all(|q| matches!(&q.graph_name,GraphNamePattern::NamedNode(n) if reset(n)))
                {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(resets)
}

impl GraphDatabase {
    pub(super) fn plan_wide(
        &self,
        cut: &mut Cut,
        r: GroupUpdate<'_>,
        scope: Option<&Selection>,
    ) -> Result<(Option<Cut>, Option<Update>)> {
        let mut rewritten = None;
        let resets = match r {
            GroupUpdate::Sparql { text, .. } if self.direct_move || self.defer_fold => {
                let mut update = SparqlParser::new().parse_update(text)?;
                let direct = self.direct_move
                    && (redirect(&mut update.operations)
                        || move_endpoints(&update.operations).is_some());
                let reset = independent(&update.operations);
                if direct {
                    rewritten = Some(update);
                }
                reset
            }
            GroupUpdate::NQuads { .. } | GroupUpdate::Upload { .. } => Some(Default::default()),
            _ => None,
        };
        if self.defer_fold
            && self.independent_deletes()
            && let Some(resets) = resets
        {
            for (k, live) in &mut cut.inserts {
                if *live && resets.contains(&k.0) {
                    *live = false;
                    cut.shared.remove(k);
                }
            }
            // Evaluate against the persistent branches alone. Untouched
            // inserts and their masks remain visible in the published cut.
            let mut input = cut.clone();
            input.inserts.clear();
            input.shared.clear();
            return Ok((Some(input), rewritten));
        }
        self.fold(cut, scope)?;
        Ok((None, rewritten))
    }
}
