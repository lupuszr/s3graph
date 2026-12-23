//! Conservative SELECT rewrite. A failed proof always leaves the join intact.
use crate::{
    predicates::Match,
    reader::{BATCH, Reader, SMALL},
    routing::Scope,
};
use anyhow::Result;
use spargebra::{Query, algebra::GraphPattern as G, term::NamedNodePattern};

pub(crate) fn prune(rd: &Reader, q: &mut Query, selected: Option<&[u32]>) -> Result<()> {
    let Query::Select { pattern, .. } = q else {
        return Ok(());
    };
    Planner {
        rd,
        selected,
        remaining: 256,
        prefetch: BATCH,
    }
    .walk(pattern, None)
}

struct Planner<'a> {
    rd: &'a Reader,
    selected: Option<&'a [u32]>,
    remaining: usize,
    prefetch: usize,
}
impl Planner<'_> {
    fn walk(&mut self, p: &mut G, graph: Option<&NamedNodePattern>) -> Result<()> {
        match p {
            G::Graph { name, inner } => self.walk(inner, Some(name))?,
            G::Project { inner, .. }
            | G::Distinct { inner }
            | G::Reduced { inner }
            | G::Slice { inner, .. }
            | G::OrderBy { inner, .. }
            | G::Filter { inner, .. }
            | G::Extend { inner, .. }
            | G::Group { inner, .. } => self.walk(inner, graph)?,
            G::Join { left, right } | G::Union { left, right } => {
                self.walk(left, graph)?;
                self.walk(right, graph)?;
            }
            G::LeftJoin {
                left,
                right,
                expression,
            } => {
                self.walk(left, graph)?;
                // L LEFT JOIN empty = L. Keep the original projection and
                // variable references. Never simplify a complex RHS or SERVICE.
                if expression.is_none()
                    && let G::Bgp { patterns } = right.as_ref()
                    && let [one] = patterns.as_slice()
                    && let NamedNodePattern::NamedNode(pred) = &one.predicate
                    && self.absent(graph, &pred.to_string())?
                {
                    *p = std::mem::take(left.as_mut());
                    self.rd.stats.borrow_mut().optionals_removed += 1;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn candidates(
        &self,
        graph: Option<&NamedNodePattern>,
    ) -> Box<dyn Iterator<Item = (usize, usize)> + '_> {
        let rd = self.rd;
        let scope = match graph {
            None if rd.policy.union => Scope::All,
            None => Scope::One(None),
            Some(NamedNodePattern::NamedNode(n)) => {
                let Some(id) = rd.graph_id(n.as_str()) else {
                    return Box::new(std::iter::empty());
                };
                Scope::One(Some(id))
            }
            Some(NamedNodePattern::Variable(_)) => {
                if let Some(ids) = self.selected {
                    if rd.routes.is_some() {
                        return Box::new(
                            ids.iter()
                                .flat_map(move |&id| rd.segments_for(Scope::One(Some(id)), true)),
                        );
                    }
                    return Box::new(rd.segments_for(Scope::Named, true).filter(move |&(i, _)| {
                        rd.catalog.segments[i]
                            .graph_id
                            .is_some_and(|id| ids.binary_search(&id).is_ok())
                    }));
                }
                Scope::Named
            }
        };
        Box::new(rd.segments_for(scope, true))
    }

    fn absent(&mut self, graph: Option<&NamedNodePattern>, term: &str) -> Result<bool> {
        let rd = self.rd;
        let postings = rd
            .catalog
            .predicate_index
            .as_ref()
            .and_then(|i| i.lookup(term));
        let mut unknown = Vec::new();
        for (i, first) in self.candidates(graph) {
            let seg = &rd.catalog.segments[i];
            for (j, sec) in seg.sections.iter().enumerate() {
                if !sec.predicates.is_empty() {
                    if sec.predicates.iter().any(|p| p == term) {
                        return Ok(false);
                    }
                    continue;
                }
                match postings.as_ref().map(|p| p.section(first + j)) {
                    Some(Match::Absent) => continue,
                    Some(Match::Local(_) | Match::Lookup) => return Ok(false),
                    Some(Match::Maybe) | None => {}
                }
                // A missing frequent entry or positive Bloom bit proves nothing.
                // Only probe bounded small sections in an explicit graph scope.
                if rd.policy.single
                    || unknown.len() == BATCH
                    || unknown.len() >= self.remaining
                    || sec.root.end()? - sec.start > SMALL
                    || !(matches!(graph, Some(NamedNodePattern::NamedNode(_)))
                        || self.selected.is_some())
                {
                    return Ok(false);
                }
                unknown.push((i, sec));
            }
        }
        if unknown.is_empty() {
            return Ok(true);
        }
        let missing = unknown.iter().filter(|(i, s)| !rd.has_small(*i, s)).count();
        if missing > self.prefetch {
            return Ok(false);
        }
        self.prefetch -= missing;
        rd.prefetch(&unknown)?;
        for (i, s) in unknown {
            if !rd.has_small(i, s) {
                return Ok(false);
            }
            let view = rd.section(i, s);
            let dict = view.dict()?;
            if let Some(j) = dict.candidate(term.as_bytes())
                && dict.pages[j].2 > 1 << 20
            {
                return Ok(false);
            }
            self.remaining -= 1;
            rd.stats.borrow_mut().planning_lookups += 1;
            if view.lookup(&dict, term.as_bytes())?.is_some() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
