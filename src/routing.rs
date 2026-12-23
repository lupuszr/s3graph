//! Reader-side graph directory. Ordinals stay in logical catalog order
//! even when a graph is split across objects or several graphs share one.
use crate::{format::Catalog, reader::Reader};

#[derive(Clone, Copy)]
pub(crate) enum Scope {
    All,
    Named,
    One(Option<u32>),
}

pub(crate) struct GraphIndex {
    // Sort IDs, never clone the IRIs. The last bucket is the default graph.
    names: Vec<usize>,
    ends: Vec<usize>,
    segments: Vec<(usize, usize)>, // segment ordinal, first section ordinal
}
impl GraphIndex {
    pub(crate) fn new(cat: &Catalog) -> Self {
        let mut names: Vec<_> = (0..cat.graphs.len()).collect();
        names.sort_unstable_by_key(|&i| &cat.graphs[i]);
        let bucket = |id: Option<u32>| id.map_or(names.len(), |g| g as usize);
        let mut ends = vec![0; names.len() + 1];
        for seg in &cat.segments {
            ends[bucket(seg.graph_id)] += 1;
        }
        // Convert counts to insertion cursors. After scattering, each cursor
        // is the exclusive end of its bucket. No padding or per-graph Vec.
        let mut next = 0;
        for offset in &mut ends {
            let count = *offset;
            *offset = next;
            next += count;
        }
        let mut segments = vec![(0, 0); cat.segments.len()];
        let mut first = 0;
        for (i, seg) in cat.segments.iter().enumerate() {
            let slot = &mut ends[bucket(seg.graph_id)];
            segments[*slot] = (i, first);
            *slot += 1;
            first += seg.sections.len();
        }
        Self {
            names,
            ends,
            segments,
        }
    }
    fn bucket(&self, graph: Option<u32>) -> &[(usize, usize)] {
        let i = graph.map_or(self.names.len(), |id| id as usize);
        let start = if i == 0 { 0 } else { self.ends[i - 1] };
        &self.segments[start..self.ends[i]]
    }
}
impl Reader {
    pub(crate) fn graph_id(&self, name: &str) -> Option<u32> {
        let names = &self.catalog.graphs;
        let i = if let Some(routes) = &self.routes {
            let pos = routes
                .names
                .binary_search_by(|&i| names[i].as_str().cmp(name))
                .ok()?;
            routes.names[pos]
        } else {
            names.iter().position(|g| g == name)?
        };
        Some(i as u32)
    }

    /// For a bound graph the indexed path visits exactly its segments.
    /// Unrestricted scans retain physical order for range merging.
    pub(crate) fn segments_for(
        &self,
        scope: Scope,
        planning: bool,
    ) -> impl Iterator<Item = (usize, usize)> + '_ {
        let direct = match (&self.routes, scope) {
            (Some(routes), Scope::One(g)) => Some(routes.bucket(g)),
            _ => None,
        };
        let segments = &self.catalog.segments;
        let count = direct.map_or(segments.len(), |v| v.len());
        // A scan consumes the whole iterator. Planner proofs can exit early.
        if !planning {
            self.stats.borrow_mut().segment_checks += count as u64;
        }
        let mut first = 0;
        (0..count).filter_map(move |i| {
            if let Some(entries) = direct {
                return Some(entries[i]);
            }
            let seg = &segments[i];
            let start = first;
            first += seg.sections.len();
            let keep = match scope {
                Scope::All => true,
                Scope::Named => seg.graph_id.is_some(),
                Scope::One(id) => seg.graph_id == id,
            };
            keep.then_some((i, start))
        })
    }
}
