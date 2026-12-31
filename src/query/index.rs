//! Shared verified index traversal for RDF values and dictionary-local joins.
use crate::{
    dict::Dict,
    format::{Pin, Row, TERMS},
    pack,
    reader::{Kind, View},
};
use anyhow::{Result, ensure};
use bytes::Bytes;
use std::collections::BTreeSet;

pub(super) struct IndexRange {
    order: usize,
    low: Row,
    high: Row,
}

impl IndexRange {
    pub(super) fn new(mut ids: [Option<u32>; 3]) -> Self {
        let count = ids.iter().flatten().count();
        // With three cyclic permutations every subset is a contiguous prefix.
        let order = (0..3)
            .find(|j| (0..count).all(|k| ids[(j + k) % 3].is_some()))
            .unwrap();
        ids.rotate_left(order);
        Self {
            order,
            low: ids.map(|id| id.unwrap_or(0)),
            high: ids.map(|id| id.unwrap_or(u32::MAX)),
        }
    }

    pub(super) fn by_column(column: usize) -> Self {
        Self {
            order: column,
            low: [0; 3],
            high: [u32::MAX; 3],
        }
    }

    pub(super) fn pages<'a>(
        &'a self,
        view: &'a View<'_>,
        dict: &'a Dict,
        cached: Option<Bytes>,
    ) -> Result<impl Iterator<Item = Result<(Bytes, Option<Pin>)>> + 'a> {
        self.routed_pages(view, dict, cached, [None; 3])
    }
    pub(super) fn routed_pages<'a>(
        &'a self,
        view: &'a View<'_>,
        dict: &'a Dict,
        cached: Option<Bytes>,
        routes: [Option<&'a [crate::reader::Entry]>; 3],
    ) -> Result<impl Iterator<Item = Result<(Bytes, Option<Pin>)>> + 'a> {
        let route = routes[self.order]
            .filter(|_| cached.is_none())
            .map(|entries| {
                view.rd.record(|m| m.entity_page_routes += 1);
                crate::reader::overlap(entries, self.low, self.high)
            });
        let owned = if cached.is_some() || route.is_some() {
            vec![]
        } else {
            view.leaves(self.order, self.low, self.high)?
        };
        let pages = (0..route.unwrap_or(&owned).len()).map(move |i| {
            let leaves = route.unwrap_or(&owned);
            view.rd.check_cancelled()?;
            if i % 32 == 0 {
                let window = &leaves[i..(i + 32).min(leaves.len())];
                view.gather(
                    &window.iter().map(|e| &e.pin).collect::<Vec<_>>(),
                    Kind::Index,
                )?;
            }
            let leaf = &leaves[i];
            let b = view.page(&leaf.pin, Kind::Index)?;
            ensure!(
                b.len() >= 12 && pack::row(&b) == leaf.first,
                "incorrect lower bound"
            );
            let mut prev = None;
            for raw in b.chunks_exact(12) {
                let row = pack::row(raw);
                ensure!(
                    prev.is_none_or(|p| p < row) && row.iter().all(|&x| (x as usize) < dict.n),
                    "invalid leaf"
                );
                prev = Some(row);
            }
            Ok((b, Some(leaf.pin.clone())))
        });
        Ok(cached.map(|b| Ok((b, None))).into_iter().chain(pages))
    }

    pub(super) fn rows<'a>(&self, data: &'a [u8]) -> impl Iterator<Item = Row> + 'a + use<'a> {
        let (rows, _) = data.as_chunks::<12>();
        let start = rows.partition_point(|r| pack::row(r) < self.low);
        let end = rows.partition_point(|r| pack::row(r) <= self.high);
        let order = self.order;
        rows[start..end].iter().map(move |r| {
            let mut row = pack::row(r);
            row.rotate_right(order);
            row
        })
    }

    #[cfg(feature = "lateral")]
    pub(super) fn gather_words(
        &self,
        view: &View<'_>,
        dict: &Dict,
        data: &[u8],
        predicate_id: Option<u32>,
        cycle_budget: Option<&std::cell::Cell<usize>>,
    ) -> Result<()> {
        self.gather_except(view, dict, data, [None, predicate_id, None], cycle_budget)
    }

    pub(super) fn gather_except(
        &self,
        view: &View<'_>,
        dict: &Dict,
        data: &[u8],
        known: [Option<u32>; 3],
        cycle_budget: Option<&std::cell::Cell<usize>>,
    ) -> Result<()> {
        if view.rd.policy.single {
            return Ok(());
        }
        let ids = self
            .rows(data)
            .flatten()
            .filter(|&x| !known.contains(&Some(x)));
        if dict.frames.bytes > 0 {
            return view.gather_frames(dict, ids);
        }
        let pages: BTreeSet<_> = ids.map(|x| x as usize / TERMS).collect();
        // A dense cyclic scan will revisit this same dictionary through
        // other predicates. Fetch small framed dictionaries together, but
        // keep decompression lazy. Never expand an unframed dictionary.
        if let Some(budget) = cycle_budget
            && budget.get() > 0
            && view.rd.policy.max_gap_bytes > 0
            && dict.frame_terms < TERMS
            && pages.len() >= 8
            && pages.len() * 8 >= dict.pages.len()
            && let Some(size) = view.cycle_prefetch_bytes(dict)?
            && size <= budget.get()
        {
            budget.set(budget.get() - size);
            view.rd.record(|m| m.planning.cycle_prefetches += 1);
            return view.gather(&dict.pages.iter().collect::<Vec<_>>(), Kind::Framed);
        }
        let needed: Vec<_> = pages.iter().map(|&j| &dict.pages[j]).collect();
        view.gather(&needed, Kind::dictionary(dict))
    }
}
