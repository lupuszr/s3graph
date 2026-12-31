//! Learn routing from repeated wide endpoint scans. The builder sees only
//! already fetched sections. A missing section must always remain a candidate.
use super::*;
use crate::routing::Scope;
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, OnceCell},
    sync::{Arc, Mutex},
};

const MIN_SECTIONS: usize = 8;
const MAX_SECTIONS: usize = 8192;
const MAX_INPUT: usize = 32 << 20;
const MAX_BITS: usize = 8 << 20;

type Layout = [u8; 32];
type Entry = (Layout, Option<Arc<Interleaved>>);

/// One layout per Database. A new version may reuse it only when the
/// ordered, immutable dictionary and SPO roots are unchanged. Delete
/// masks are intentionally absent and are applied by the exact scan.
#[derive(Default)]
pub(crate) struct Shared {
    state: Mutex<Option<Entry>>,
}

#[derive(Default)]
pub(super) struct Adaptive {
    disabled: bool,
    layout: OnceCell<Option<(Layout, usize)>>,
    bank: OnceCell<Arc<Interleaved>>,
    attempted: Cell<bool>,
}

#[cfg(feature = "lateral")]
impl Adaptive {
    pub(super) fn enabled(&self) -> bool {
        !self.disabled
    }
}
impl Reader {
    /// Disable automatic learning/routing, for instance for a reference run.
    /// An explicitly supplied index takes precedence over automatic routing.
    pub fn set_adaptive_ibf(&mut self, enabled: bool) {
        self.auto_ibf.disabled = !enabled;
    }

    fn ibf_layout(&self) -> Option<(Layout, usize)> {
        *self.auto_ibf.layout.get_or_init(|| {
            let bound = (self.cache.borrow().limit / 2).min(MAX_INPUT);
            let mut size = 0usize;
            let mut n = 0;
            let mut hash = Sha256::new();
            for i in 0..self.catalog.segment_count() {
                let sections = self.catalog.sections(i);
                hash.update(sections.len().to_le_bytes());
                for s in sections {
                    n += 1;
                    let root = s.root();
                    let len = usize::try_from(root.end().ok()?.checked_sub(s.start)?).ok()?;
                    size = size.checked_add(len)?;
                    if n > MAX_SECTIONS || size > bound {
                        return None;
                    }
                    hash.update(root.3);
                    hash.update(s.index(0).3);
                }
            }
            (n >= MIN_SECTIONS).then(|| (hash.finalize().into(), n))
        })
    }

    fn eligible(&self, pat: &[Option<String>; 3]) -> bool {
        !self.auto_ibf.disabled
            && self.memory.options.workspace_bytes == 0
            && !self.policy.single
            && !self.policy.full
            && (pat[0].is_some() || pat[2].is_some())
    }

    pub(super) fn routing_eligible(
        &self,
        pat: &[Option<String>; 3],
        graph: Scope,
        from: Option<&std::collections::BTreeSet<u32>>,
    ) -> bool {
        if !self.eligible(pat) {
            return false;
        }
        // Narrow graph buckets are cheaper than probing the entire bank.
        if matches!(graph, Scope::One(_)) || from.is_some() {
            let mut width = 0;
            let mut inline_only = self.catalog.ibf_directory().is_empty();
            for (i, _) in self.segments_for(graph, true) {
                if from.is_none_or(|ids| {
                    self.catalog
                        .segment_graph(i)
                        .is_some_and(|id| ids.contains(&id))
                }) {
                    let mut sections = self.catalog.sections(i);
                    width += sections.len();
                    if width >= MIN_SECTIONS {
                        return true;
                    }
                    inline_only = inline_only && sections.all(super::persistent::has_inline_filter);
                }
            }
            // Inline filters are already in the catalog. Even two sections
            // can otherwise cost two multi-megabyte dictionary page reads.
            return width > 1 && inline_only;
        }
        true
    }

    pub(super) fn memory_hits(
        &self,
        pat: &[Option<String>; 3],
    ) -> Option<Vec<(usize, usize, usize)>> {
        let state = &self.auto_ibf;
        if state.bank.get().is_none() && !state.attempted.get() {
            let (layout, _) = self.ibf_layout()?;
            if let Ok(shared) = self.memory.ibf.state.try_lock()
                && let Some((key, Some(bank))) = shared.as_ref()
                && *key == layout
            {
                let _ = state.bank.set(bank.clone());
            }
        }
        state.bank.get()?.candidates(pat)
    }

    /// Called after graph and predicate pruning. A first wide scan simply
    /// records demand. Never turn a selective first request into a full scan.
    pub(crate) fn learn_ibf(&self, pat: &[Option<String>; 3], count: usize) -> bool {
        let state = &self.auto_ibf;
        if count < MIN_SECTIONS
            || !self.eligible(pat)
            || self.interleaved.is_some()
            || self.has_disk_ibf()
            || state.bank.get().is_some()
            || state.attempted.get()
        {
            return false;
        }
        let Some((layout, total)) = self.ibf_layout() else {
            return false;
        };
        // Avoid expanding the prefetch window near a query's I/O limit.
        let window = (self.cache.borrow().limit / 2).min(MAX_INPUT) as u64;
        if count * 2 < total || self.limits.bytes.saturating_sub(self.stats.borrow().bytes) < window
        {
            return false;
        }
        let Ok(mut shared) = self.memory.ibf.state.try_lock() else {
            return false;
        };
        match shared.as_ref() {
            Some((key, None)) if *key == layout => {
                state.attempted.set(true);
                true
            }
            Some((key, Some(_))) if *key == layout => false,
            _ => {
                *shared = Some((layout, None));
                false
            }
        }
    }

    pub(crate) fn capture_ibf(
        &self,
        batch: &[(usize, SectionRef<'_>)],
        captured: &mut Vec<(usize, u64, crate::store::ReadRange)>,
    ) {
        // Keep shared slices alive until the scan is exhausted. Decoding
        // earlier hits may evict later slices from the ordinary page cache.
        let mut cache = self.cache.borrow_mut();
        for &(i, s) in batch {
            if let Some(bytes) = cache.get_range((i, s.start, 0)) {
                captured.push((i, s.start, bytes));
            }
        }
    }
    pub(crate) fn finish_ibf(&self, captured: Vec<(usize, u64, crate::store::ReadRange)>) {
        let Some((layout, total)) = self.ibf_layout() else {
            return;
        };
        let Ok(mut shared) = self.memory.ibf.state.try_lock() else {
            return;
        };
        if !matches!(&*shared, Some((key,None)) if *key==layout) {
            return;
        }
        // No I/O under this lock. Concurrent queries can always use the
        // ordinary scan instead of waiting for a build.
        if let Ok(bank) = self.cached_ibf(total, captured) {
            let bank = Arc::new(bank);
            self.record(|m| {
                m.ibf_builds += 1;
                m.ibf_bytes = bank.bytes();
            });
            *shared = Some((layout, Some(bank.clone())));
            let _ = self.auto_ibf.bank.set(bank);
        }
    }

    fn cached_ibf(
        &self,
        total: usize,
        captured: Vec<(usize, u64, crate::store::ReadRange)>,
    ) -> Result<Interleaved> {
        ensure!(captured.len() >= MIN_SECTIONS && captured.len() * 2 >= total);
        let mut ready = captured.into_iter().peekable();
        let catalog = Catalog::new(self.catalog.codec(), false);
        // Isolate transient decoded frames from the query's LRU. The
        // temporary reader cannot access a store even on a missing page.
        let mut scratch = Reader::new(catalog, Box::new(NoIo), Policy::default())?;
        scratch.set_cache_mib(2)?;
        scratch.cancellation = self.cancellation.clone();
        scratch.limits.decoded = self
            .limits
            .decoded
            .saturating_sub(self.stats.borrow().decoded)
            .min(512 << 20);
        let filters = (0..self.catalog.segment_count())
            .flat_map(|i| self.catalog.sections(i).map(move |s| (i, s)))
            .map(|(i, s)| {
                let Some((_, _, data)) =
                    ready.next_if(|(segment, start, _)| (*segment, *start) == (i, s.start))
                else {
                    return Ok(SectionFilters::uncovered(s));
                };
                let mut view = scratch.section(i, s);
                view.small = Some(data);
                view.graph_override = Some(self.dictionary_graphs.get(&i).map_or_else(
                    || {
                        self.catalog
                            .segment_graph(i)
                            .map_or("", |g| self.catalog.graph_name(g as usize))
                    },
                    |g| g.as_ref(),
                ));
                view.section_filters()
            });
        let budget = (self.cache.borrow().limit / 8).min(MAX_BITS);
        let result = Interleaved::build(self, filters, budget);
        self.record(|m| m.ibf_build_decoded += scratch.stats.borrow().decoded);
        result
    }
}

struct NoIo;
impl Store for NoIo {
    fn get(&self, _: &str, _: u64, _: usize, _: u64) -> Result<Bytes> {
        anyhow::bail!("filter requires cached bytes")
    }
}
