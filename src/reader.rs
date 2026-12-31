//! Verified ranges, coalescing, bounded decoded-page and small-section cache.
pub(crate) mod adaptive;
mod dictionary;
mod entities;
pub(crate) mod roots;
pub use entities::EntityIndex;
mod interleaved;
pub mod persistent;
use crate::{
    catalog::{CatalogView, SectionRef},
    dict::Dict,
    format::*,
    pack,
    store::{ReadRange, Store},
    writer::Anchor,
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
pub use dictionary::DictionaryFilter;
pub use interleaved::{Interleaved, SectionFilters};
use lru::LruCache;
use rayon::prelude::*;
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    num::NonZeroUsize,
    rc::Rc,
    time::Instant,
};
/// Byte budget for cached page buffers, excluding the root cache.
pub const DEFAULT_CACHE_MIB: usize = 64;
pub const CACHE: usize = DEFAULT_CACHE_MIB << 20;
pub(crate) const SMALL: u64 = 64 << 10;
pub const BATCH: usize = 16;
pub const DEFAULT_GAP: u64 = 4096;
pub const DEFAULT_RANGE: u64 = 1 << 20;
pub const PREFETCH_BYTES: u64 = 16 << 20;

/// One physical decision, made after receiving a batch of bindings.
#[derive(Clone, Debug, Serialize)]
pub struct JoinDecision {
    pub step: usize,
    pub strategy: &'static str,
    pub left_rows: usize,
    pub scan_rows: u64,
    pub lateral_cost: f64,
    pub hash_cost: f64,
}

#[derive(Default, Clone, Debug, Serialize)]
pub struct Metrics {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector: Option<crate::planner::VectorMetrics>,
    #[serde(flatten)]
    pub planning: crate::planner::Planning,
    pub reads: u64,
    pub gets: u64,
    pub bytes: u64,
    pub gap_bytes: u64,
    pub hits: u64,
    pub decoded: u64,
    pub dictionary_decoded: u64,
    pub dictionary_frames: u64,
    pub predicate_skips: u64,
    pub predicate_lookups: u64,
    pub relation_skips: u64,
    pub relation_hits: u64,
    pub relation_inventories: u64,
    pub predicate_id_hits: u64,
    pub copied: u64,
    pub prefix_lookups: u64,
    pub roots_parsed: u64,
    pub calls: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub joins: Vec<JoinDecision>,
    pub joins_truncated: bool,
    pub segment_checks: u64,
    pub ibf_builds: u64,
    pub ibf_bytes: usize,
    pub ibf_build_decoded: u64,
    pub ibf_page_reads: u64,
    pub ibf_page_bytes: u64,
    pub ibf_page_hits: u64,
    pub ibf_batches: u64,
    pub ibf_bypasses: u64,
    pub indexed_aggregates: u64,
    pub cost_joins: u64,
    pub cost_switches: u64,
    pub io_semijoins: u64,
    pub io_probes: u64,
    pub io_budget_choices: u64,
    pub io_keys: u64,
    pub io_skipped_pages: u64,
    pub io_dictionary_pages: u64,
    /// Predictions, summed across priced operators. Not physical GET counters.
    pub io_estimated_routing_reads: u64,
    pub io_estimated_rdf_reads: u64,
    pub io_estimated_prefix_reads: u64,
    pub io_rdf_switches: u64,
    pub io_wide_switches: u64,
    pub memo_hits: u64,
    pub correlated_joins: u64,
    pub reduced_joins: u64,
    pub ibf_probes: u64,
    pub ibf_candidates: u64,
    pub expansion_batches: u64,
    pub lazy_exits: u64,
    pub entity_probes: u64,
    pub entity_id_hits: u64,
    pub entity_page_routes: u64,
    pub subject_hits: u64,
    pub subject_misses: u64,
    pub subject_ranges: u64,
    pub optionals_removed: u64,
    /// OPTIONAL graph scans rewritten to use the incoming graph binding.
    pub graph_lateral_joins: u64,
    /// Strict successor joins planned with one sorted input.
    pub successor_joins: u64,
    /// Recognized shapes that required the original evaluator at runtime.
    pub successor_fallbacks: u64,
    pub planning_lookups: u64,
    pub dedup_checks: u64,
    pub term_hits: u64,
    pub term_misses: u64,
    pub term_cache_bytes: usize,
    pub yielded: u64,
    pub cache_bytes: usize,
    pub cache_limit_bytes: usize,
    pub touched: usize,
    pub segments_touched: usize,
    #[serde(skip)]
    objects: HashSet<usize>,
    #[serde(skip)]
    segments: HashSet<usize>,
}
#[derive(Copy, Clone)]
pub struct Policy {
    /// Suppress duplicates only within overlapping output graphs.
    pub graph_dedup: bool,
    /// Reuse parsed RDF values across section dictionaries.
    pub share_terms: bool,
    /// Build the graph-to-segment directory when the reader opens.
    pub graph_index: bool,
    /// Enable adaptive fallback, bound-graph OPTIONAL and successor planning.
    /// Select Planner::Stock to bypass both Hypergraph and Adaptive.
    pub adaptive_joins: bool,
    /// Optional caller ceiling. The default (usize::MAX) leaves SELECT unbounded.
    /// Exceeding a finite ceiling is an error, unlike a SPARQL LIMIT.
    pub max_select_rows: usize,
    pub subject_cache: bool,
    pub prune_optional: bool,
    pub single: bool,
    pub copy: bool,
    pub full: bool,
    pub union: bool,
    pub max_gap_bytes: u64,
    pub max_range_bytes: u64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            graph_dedup: true,
            share_terms: true,
            graph_index: true,
            adaptive_joins: cfg!(feature = "lateral"),
            max_select_rows: usize::MAX,
            subject_cache: true,
            prune_optional: true,
            single: false,
            copy: false,
            full: false,
            union: false,
            max_gap_bytes: DEFAULT_GAP,
            max_range_bytes: DEFAULT_RANGE,
        }
    }
}
impl Policy {
    fn merge(&self, start: u64, end: u64, next: u64, next_end: u64) -> bool {
        next >= end
            && next - end <= self.max_gap_bytes
            && next_end - start <= self.max_range_bytes.min(PREFETCH_BYTES)
    }
}

type Key = (usize, u64, u32);
struct Cached {
    data: ReadRange,
    // Shared slices retain the entire range, including skipped bytes.
    owner: Option<Rc<usize>>,
}
impl Cached {
    fn released(self) -> usize {
        match self.owner {
            Some(owner) => Rc::into_inner(owner).unwrap_or(0),
            None => self.data.len(),
        }
    }
}
struct Cache {
    charge: Option<crate::memory::Reservation>,
    items: LruCache<Key, Cached>,
    limit: usize,
    bytes: usize,
}
impl Cache {
    fn get(&mut self, key: Key) -> Option<Bytes> {
        self.items.get(&key).map(|v| Bytes::clone(&v.data))
    }
    fn get_range(&mut self, key: Key) -> Option<ReadRange> {
        self.items.get(&key).map(|v| v.data.clone())
    }
    fn put(&mut self, k: Key, data: Bytes) {
        self.put_range(k, data.into());
    }
    fn put_range(&mut self, k: Key, data: ReadRange) {
        self.bytes += data.len();
        self.insert(k, Cached { data, owner: None });
        self.trim();
    }
    fn put_shared(&mut self, size: usize, slices: Vec<(Key, impl Into<ReadRange>)>) {
        if slices.is_empty() {
            return;
        }
        self.bytes += size;
        let owner = Rc::new(size);
        for (k, data) in slices {
            self.insert(
                k,
                Cached {
                    data: data.into(),
                    owner: Some(owner.clone()),
                },
            );
        }
        drop(owner);
        self.trim();
    }
    fn insert(&mut self, k: Key, entry: Cached) {
        if let Some(old) = self.items.put(k, entry) {
            self.bytes -= old.released();
        }
    }
    fn trim(&mut self) {
        while self.bytes > self.limit
            || self.items.len() > 65536
            || self
                .charge
                .as_mut()
                .is_some_and(|r| !r.resize(self.bytes + 128 * self.items.len()))
        {
            let (_, old) = self.items.pop_lru().expect("a charged cache has entries");
            self.bytes -= old.released()
        }
    }
}

struct Prefetch {
    range: ObjectRange,
    slices: Vec<(Key, std::ops::Range<usize>)>,
}
// Multiple subjects in a batch can belong to the same section. Use a
// fingerprint to avoid allocating on lookup, then compare the entire key.
// Collisions only evict a descriptor. No descriptor owns a page buffer.
type SubjectKey = (usize, u64, u64);
fn subject_key(segment: usize, start: u64, term: &str) -> SubjectKey {
    let mut h = DefaultHasher::new();
    term.hash(&mut h);
    (segment, start, h.finish())
}
struct SubjectRange {
    term: String,
    id: u32,
    page: Pin,
    bytes: std::ops::Range<usize>,
}
pub(crate) type PrefetchPool =
    std::sync::OnceLock<Result<rayon::ThreadPool, rayon::ThreadPoolBuildError>>;
type CountLookup = Box<dyn Fn(&str) -> Result<u64>>;
/// Per-query cumulative I/O work. This does not allocate memory or resize the cache.
#[derive(Clone, Copy)]
pub struct ReadLimits {
    pub reads: u64,
    pub bytes: u64,
    pub decoded: u64,
    pub seconds: u64,
}
impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            reads: 32768,
            bytes: 128 << 20,
            decoded: 512 << 20,
            seconds: 180,
        }
    }
}
/// A new reader enables all available strategies. These flags never change
/// the RDF snapshot. Join planning requires the `lateral` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOptimizations {
    pub partition_probes: bool,
    pub index_aggregates: bool,
    pub cost_joins: bool,
    /// Check the physical cost of an anchored dependent join after its input is known.
    pub io_joins: bool,
}

impl Default for ReadOptimizations {
    fn default() -> Self {
        Self::ALL
    }
}

impl ReadOptimizations {
    /// The previous reader settings, keeping the planner and IBF policy intact.
    pub const NONE: Self = Self {
        partition_probes: false,
        index_aggregates: false,
        cost_joins: false,
        io_joins: false,
    };

    pub const ALL: Self = Self {
        partition_probes: true,
        index_aggregates: true,
        cost_joins: true,
        io_joins: true,
    };
}

pub struct Reader {
    pub(crate) optimizations: ReadOptimizations,
    auto_ibf: adaptive::Adaptive,
    disk_ibf: std::cell::OnceCell<persistent::Routing>,
    filters: std::collections::HashMap<[u8; 32], std::sync::Arc<DictionaryFilter>>,
    pub(crate) interleaved: Option<std::sync::Arc<Interleaved>>,
    pub(crate) entity_index: Option<std::sync::Arc<EntityIndex>>,
    pub(crate) lazy_expansion: bool,
    pub(crate) batch_expansion: bool,
    pub(crate) direct_first: bool,
    pub(crate) expansion_reads: Option<u64>,
    pub(crate) probe_gate: std::cell::Cell<Option<crate::zipper::probes::ProbeGate>>,
    pub(crate) traversal: std::cell::Cell<Option<crate::zipper::Gate>>,
    limits: ReadLimits,
    pub(crate) vector_planning: crate::planner::VectorPlanning,
    pub(crate) projections: Option<crate::tx::projection::Registry>,
    pub(crate) count_lookup: Option<CountLookup>,
    pub(crate) memory: std::sync::Arc<crate::memory::Memory>,
    pub(crate) planner: crate::planner::Planner,
    pub catalog: CatalogView,
    // Sparse section-local SPO keys, empty for a plain immutable snapshot.
    pub(crate) dictionary_graphs: std::collections::BTreeMap<usize, std::sync::Arc<str>>,
    pub(crate) deleted: crate::tx::Masks,
    pub(crate) routes: Option<std::sync::Arc<crate::routing::GraphIndex>>,
    pub source: Box<dyn Store>,
    pub policy: Policy,
    pub(crate) cancellation: Option<crate::spareval::CancellationToken>,
    pub stats: RefCell<Metrics>,
    pub(crate) terms: RefCell<crate::query::TermCache>,
    cache: RefCell<Cache>,
    subjects: RefCell<LruCache<SubjectKey, SubjectRange>>,
    roots: RefCell<LruCache<(usize, u64), Rc<Dict>>>,
    pub(crate) shared_roots: Option<std::sync::Arc<roots::SharedRoots>>,
    pool: PrefetchPool,
    pub(crate) shared_pool: Option<std::sync::Arc<PrefetchPool>>,
    pub(crate) diagnostics: bool,
    start: Instant,
}
#[derive(Clone, Copy)]
pub enum Kind {
    Index,
    Dictionary(bool),
    Framed,
    Directory,
}
fn key(i: usize, p: &Pin) -> Key {
    (i, p.0, p.1)
}
impl Reader {
    pub fn open(source: Box<dyn Store>, anchor: &Anchor, policy: Policy) -> Result<Self> {
        ensure!(
            anchor.bytes <= MAX_CATALOG_BYTES as u64,
            "catalog too large"
        );
        crate::store::validate(0, anchor.bytes.try_into()?, anchor.bytes)?;
        let b = source.get("catalog.z", 0, anchor.bytes.try_into()?, anchor.bytes)?;
        let len = b.len();
        let rd = Self::new(CatalogView::open(b, anchor)?, source, policy)?;
        rd.account(None, len)?;
        Ok(rd)
    }
    pub(crate) fn new(
        catalog: impl Into<CatalogView>,
        source: Box<dyn Store>,
        policy: Policy,
    ) -> Result<Self> {
        let catalog = catalog.into();
        Ok(Self {
            filters: Default::default(),
            interleaved: None,
            optimizations: ReadOptimizations::default(),
            auto_ibf: Default::default(),
            disk_ibf: Default::default(),
            entity_index: None,
            lazy_expansion: false,
            batch_expansion: false,
            direct_first: false,
            expansion_reads: None,
            probe_gate: Default::default(),
            traversal: Default::default(),
            limits: Default::default(),
            vector_planning: Default::default(),
            projections: None,
            count_lookup: None,
            // Standalone readers have no other snapshot to share decoded pages with.
            // Database readers install their shared cache in set_memory.
            memory: std::sync::Arc::new(crate::memory::Memory::new(crate::memory::MemoryOptions {
                decoded_bytes: 0,
                ..Default::default()
            })),
            planner: Default::default(),
            dictionary_graphs: Default::default(),
            deleted: Default::default(),
            routes: policy.graph_index.then(|| catalog.graph_index()),
            catalog,
            source,
            policy,
            cancellation: None,
            stats: RefCell::default(),
            terms: RefCell::default(),
            cache: RefCell::new(Cache {
                charge: None,
                items: LruCache::unbounded(),
                limit: CACHE,
                bytes: 0,
            }),
            subjects: RefCell::new(LruCache::new(NonZeroUsize::new(128).unwrap())),
            shared_roots: None,
            roots: RefCell::new(LruCache::new(NonZeroUsize::new(8).unwrap())),
            pool: Default::default(),
            shared_pool: None,
            diagnostics: true,
            start: Instant::now(),
        })
    }
    pub(crate) fn set_memory(&mut self, memory: std::sync::Arc<crate::memory::Memory>) {
        if memory.options.workspace_bytes > 0 {
            let cache = self.cache.get_mut();
            cache.charge = Some(memory.reservation());
            cache.limit = cache
                .limit
                .min((memory.options.workspace_bytes / 32).max(1));
        }
        self.memory = memory;
    }

    /// Set a per-reader budget for retained buffers. Shrinking evicts
    /// immediately. Raising the ceiling does not reserve any memory.
    pub fn set_cache_mib(&mut self, mib: usize) -> Result<()> {
        let limit = mib.checked_mul(1 << 20).context("cache size overflow")?;
        ensure!(limit > 0, "cache size must be positive");
        let cache = self.cache.get_mut();
        cache.limit = limit;
        cache.trim();
        Ok(())
    }
    /// Replace the enabled strategies. Physical join selection requires cost planning.
    pub fn set_optimizations(&mut self, options: ReadOptimizations) {
        self.optimizations = options;
        self.optimizations.cost_joins |= options.io_joins;
    }

    pub(crate) fn remaining_io(&self) -> (u64, u64) {
        let used = self.stats.borrow();
        (
            self.limits.reads.saturating_sub(used.reads),
            self.limits.bytes.saturating_sub(used.bytes),
        )
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn cold_pin(&self, i: usize, pin: &Pin) -> bool {
        !self.cache.borrow().items.contains(&key(i, pin))
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn cold_root(&self, i: usize, s: SectionRef<'_>) -> bool {
        !self.roots.borrow().contains(&(i, s.start)) && self.cold_pin(i, &s.root())
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn cached_dictionary(&self, i: usize, section: SectionRef<'_>) -> Option<Rc<Dict>> {
        self.roots.borrow().peek(&(i, section.start)).cloned()
    }

    pub fn set_read_limits(&mut self, limits: ReadLimits) {
        self.limits = limits;
    }
    pub fn replay(&mut self) {
        self.start = Instant::now();
        self.stats.replace(Metrics::default());
        if let Some(r) = &self.projections {
            r.reset_metrics();
        }
    }
    #[cfg(feature = "lateral")]
    pub(crate) fn cache_limit(&self) -> usize {
        self.cache.borrow().limit
    }
    /// Collect optional execution details without changing planner inputs or budgets.
    #[inline]
    pub(crate) fn record(&self, f: impl FnOnce(&mut Metrics)) {
        if self.diagnostics {
            f(&mut self.stats.borrow_mut());
        }
    }
    // Traversal probes need scalar deltas only. Avoid cloning diagnostic sets.
    pub(crate) fn traversal_io(&self) -> [u64; 4] {
        let m = self.stats.borrow();
        [m.reads, m.gets, m.bytes, m.decoded]
    }
    pub fn metrics(&self) -> Metrics {
        let mut m = self.stats.borrow().clone();
        m.vector = self.projections.as_ref().and_then(|r| r.metrics());
        m.touched = m.objects.len();
        m.segments_touched = m.segments.len();
        let cache = self.cache.borrow();
        m.cache_bytes = cache.bytes;
        m.cache_limit_bytes = cache.limit;
        m.term_cache_bytes = self.terms.borrow().bytes();
        m
    }
    fn account(&self, i: Option<usize>, n: usize) -> Result<()> {
        let mut s = self.stats.borrow_mut();
        ensure!(
            s.reads < self.limits.reads
                && s.bytes + n as u64 <= self.limits.bytes
                && self.start.elapsed().as_secs() < self.limits.seconds,
            "query I/O budget exhausted"
        );
        if let Some(gate) = self.traversal.get() {
            gate.check(self, s.reads, s.bytes, n as u64)?;
        }
        if let Some(gate) = self.probe_gate.get() {
            gate.check(self, s.reads)?;
        }
        s.bytes += n as u64;
        s.reads += 1;
        s.gets += u64::from(self.source.remote());
        if self.diagnostics
            && let Some(i) = i
        {
            s.objects.insert(i);
        }
        Ok(())
    }
    fn fetch(source: &dyn Store, range: ObjectRange) -> Result<ReadRange> {
        let n = (range.end - range.start).try_into()?;
        let data = source.get_range(&object(range.id), range.start, n, range.total)?;
        ensure!(data.len() == n, "short object read");
        Ok(data)
    }
    fn read_segment(&self, i: usize, start: u64, len: u64) -> Result<ReadRange> {
        let range = self.catalog.range(i, start, len)?;
        self.account(Some(range.id), len.try_into()?)?;
        self.record(|m| {
            m.segments.insert(i);
        });
        Self::fetch(&*self.source, range)
    }
    /// Plan at most BATCH physical reads at a time. Catalog order is
    /// physical order, so adjacent segments can share one response.
    pub(crate) fn prefetch_batch(&self, batch: &[(usize, SectionRef<'_>)]) -> Result<usize> {
        self.prefetch_for_scan(batch, false)
    }
    pub(crate) fn prefetch_for_scan(
        &self,
        batch: &[(usize, SectionRef<'_>)],
        learning: bool,
    ) -> Result<usize> {
        let cutoff = if learning {
            self.policy.max_range_bytes.min(DEFAULT_RANGE)
        } else {
            SMALL
        };
        if self.policy.single {
            return Ok(batch.len());
        }
        // Avoid charging an entire prefetch window that the navigation
        // allowance would reject before any request is dispatched.
        let max_jobs = self.probe_gate.get().map_or(BATCH, |gate| {
            gate.remaining(self.stats.borrow().reads)
                .clamp(1, BATCH as u64) as usize
        });
        let mut jobs: Vec<Prefetch> = Vec::new();
        let mut bytes = 0;
        let mut used = 0;
        for &(i, s) in batch {
            let len = s
                .root()
                .end()?
                .checked_sub(s.start)
                .context("section bounds")?;
            let key = (i, s.start, 0);
            if len <= cutoff && !self.cache.borrow().items.contains(&key) {
                let next = self.catalog.range(i, s.start, len)?;
                if let Some(job) = jobs.last_mut()
                    && job.range.id == next.id
                    && self
                        .policy
                        .merge(job.range.start, job.range.end, next.start, next.end)
                {
                    let extra = next.end - job.range.end;
                    if bytes + extra > PREFETCH_BYTES {
                        break;
                    }
                    bytes += extra;
                    self.record(|m| m.gap_bytes += next.start - job.range.end);
                    let start = (next.start - job.range.start) as usize;
                    job.slices.push((key, start..start + len as usize));
                    job.range.end = next.end;
                } else {
                    if jobs.len() == max_jobs || bytes + len > PREFETCH_BYTES {
                        break;
                    }
                    bytes += len;
                    jobs.push(Prefetch {
                        range: next,
                        slices: vec![(key, 0..len as usize)],
                    });
                }
            }
            used += 1;
        }
        for job in &jobs {
            self.account(
                Some(job.range.id),
                (job.range.end - job.range.start) as usize,
            )?;
            self.record(|m| m.segments.extend(job.slices.iter().map(|(k, _)| k.0)));
        }
        // RefCell state remains on the caller thread. Workers only touch the store.
        let src = &*self.source;
        let read = |job: &Prefetch| Self::fetch(src, job.range);
        let data = if jobs.len() <= 1 {
            jobs.iter().map(read).collect::<Result<Vec<_>>>()?
        } else {
            // Membership scans and compaction are sequential. Only allocate
            // prefetch workers when there are multiple physical reads.
            self.shared_pool
                .as_deref()
                .unwrap_or(&self.pool)
                .get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(BATCH).build())
                .as_ref()
                .map_err(|e| anyhow::anyhow!("prefetch pool: {e}"))?
                .install(|| jobs.par_iter().map(read).collect::<Result<Vec<_>>>())?
        };
        for (job, b) in jobs.into_iter().zip(data) {
            let mut cache = self.cache.borrow_mut();
            if job.slices.len() == 1 {
                cache.put_range(job.slices[0].0, b);
            } else {
                cache.put_shared(
                    b.len(),
                    job.slices
                        .into_iter()
                        .map(|(k, r)| (k, b.subrange(r)))
                        .collect(),
                );
            }
        }
        Ok(used)
    }
    pub(crate) fn has_small(&self, i: usize, s: SectionRef<'_>) -> bool {
        self.cache.borrow().items.contains(&(i, s.start, 0))
    }
    pub fn prefetch(&self, mut batch: &[(usize, SectionRef<'_>)]) -> Result<()> {
        while !batch.is_empty() {
            batch = &batch[self.prefetch_batch(batch)?..];
        }
        Ok(())
    }
    /// A history comparison visits every term and the complete SPO index.
    /// Keep a single bounded range alive for that pass, including packed
    /// sections too large for the selective query prefetch threshold.
    pub(crate) fn scan_section<'a>(&'a self, i: usize, s: SectionRef<'a>) -> Result<View<'a>> {
        let mut view = self.section(i, s);
        let len = s
            .root()
            .end()?
            .checked_sub(s.start)
            .context("section bounds")?;
        if view.small.is_none() && len <= DEFAULT_RANGE {
            view.small = Some(self.read_segment(i, s.start, len)?);
        }
        Ok(view)
    }
    pub fn section<'a>(&'a self, i: usize, s: impl Into<SectionRef<'a>>) -> View<'a> {
        let s = s.into();
        let small = self.cache.borrow_mut().get_range((i, s.start, 0));
        View {
            rd: self,
            graph_override: None,
            i,
            s,
            small,
            large: RefCell::new(None),
            validated_frames: RefCell::default(),
        }
    }
}
pub struct View<'a> {
    pub rd: &'a Reader,
    pub i: usize,
    pub s: SectionRef<'a>,
    graph_override: Option<&'a str>,
    small: Option<ReadRange>,
    validated_frames: RefCell<HashSet<usize>>,
    // Keep one transient page if it exceeds the configured LRU budget.
    large: RefCell<Option<(Key, Bytes)>>,
}
fn decompress(b: &[u8], n: usize) -> Result<Bytes> {
    let mut decoder = zstd::bulk::Decompressor::new()?;
    let window_log = n.next_power_of_two().ilog2().max(10);
    decoder.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(window_log))?;
    let out = decoder.decompress(b, n)?;
    ensure!(out.len() == n);
    Ok(Bytes::from(out))
}
impl Kind {
    fn stored(self, pin: &Pin) -> bool {
        matches!(self, Self::Framed) || (pin.1 == pin.2 && !matches!(self, Self::Dictionary(true)))
    }
    pub fn dictionary(d: &Dict) -> Self {
        if d.frame_terms == TERMS {
            Self::Dictionary(d.flags & ZSTD != 0)
        } else {
            Self::Framed
        }
    }
}
impl View<'_> {
    pub(crate) fn subject_range(&self, term: &str) -> Result<Option<(u32, Bytes)>> {
        let mut subjects = self.rd.subjects.borrow_mut();
        let Some(hit) = subjects
            .get(&subject_key(self.i, self.s.start, term))
            .filter(|v| v.term == term)
        else {
            return Ok(None);
        };
        let p = &hit.page;
        let page = if self.small.is_some() && p.1 == p.2 {
            // Raw leaf inside a verified small object. Slice without copying.
            self.page(p, Kind::Index)?
        } else if let Some(data) = self.rd.cache.borrow_mut().get(key(self.i, p)) {
            data
        } else {
            return Ok(None);
        };
        Ok(Some((hit.id, page.slice(hit.bytes.clone()))))
    }
    pub(crate) fn remember_subject(&self, term: &str, id: u32, pin: &Pin, data: &[u8]) {
        let (rows, _) = data.as_chunks::<12>();
        let start = rows.partition_point(|r| pack::row(r)[0] < id);
        let end = rows.partition_point(|r| pack::row(r)[0] <= id);
        // This leaf must prove the entire range. Never treat a fragment at
        // the edge of a multi-page section as a complete set of properties.
        if start == end
            || (rows.len() as u64 != self.s.triples && (start == 0 || end == rows.len()))
        {
            return;
        }
        self.rd.subjects.borrow_mut().put(
            subject_key(self.i, self.s.start, term),
            SubjectRange {
                term: term.to_owned(),
                id,
                page: pin.clone(),
                bytes: start * 12..end * 12,
            },
        );
        self.rd.record(|m| m.subject_ranges += 1);
    }
    pub fn graph(&self) -> &str {
        if let Some(graph) = self.graph_override {
            return graph;
        }
        self.rd
            .catalog
            .segment_graph(self.i)
            .map_or("", |g| self.rd.catalog.graph_name(g as usize))
    }
    fn decode(&self, b: Bytes, p: &Pin, kind: Kind) -> Result<Bytes> {
        if matches!(kind, Kind::Framed) {
            return Ok(b);
        }
        let n = p.2 as usize;
        let mut stats = self.rd.stats.borrow_mut();
        stats.decoded += n as u64;
        if self.rd.diagnostics && matches!(kind, Kind::Dictionary(_)) {
            stats.dictionary_decoded += n as u64;
        }
        ensure!(
            stats.decoded <= self.rd.limits.decoded,
            "decoded byte budget exceeded"
        );
        let out = match kind {
            Kind::Dictionary(true) => {
                ensure!(
                    crate::frames::decoded_len(&b)? == n
                        && zstd::zstd_safe::find_frame_compressed_size(&b).ok() == Some(b.len()),
                    "invalid dictionary frame"
                );
                if self.rd.diagnostics {
                    stats.dictionary_frames += 1;
                }
                self.rd.memory.decoded(
                    crate::memory::PageKey {
                        digest: p.3,
                        decoded: p.2,
                        codec: 3,
                        start: 0,
                        end: p.1,
                    },
                    n,
                    || decompress(&b, n),
                )?
            }
            Kind::Index if p.1 != p.2 => {
                let codec = self.rd.catalog.codec();
                self.rd.memory.decoded(
                    crate::memory::PageKey {
                        digest: p.3,
                        decoded: p.2,
                        codec: codec as u8,
                        start: 0,
                        end: p.1,
                    },
                    n,
                    || Ok(Bytes::from(pack::decode(&b, n, codec)?)),
                )?
            }
            _ => b,
        };
        ensure!(out.len() == n);
        Ok(out)
    }
    fn verified_slice(&self, data: &ReadRange, off: u64, p: &Pin) -> Result<Bytes> {
        let start = usize::try_from(p.0.checked_sub(off).context("negative subrange")?)?;
        let b = data.verified_slice(start, p)?;
        Ok(self.copy_if_requested(b))
    }
    fn copy_if_requested(&self, b: Bytes) -> Bytes {
        if self.rd.policy.copy {
            self.rd.record(|m| m.copied += b.len() as u64);
            Bytes::copy_from_slice(&b)
        } else {
            b
        }
    }
    pub fn page(&self, p: &Pin, kind: Kind) -> Result<Bytes> {
        p.check(self.s.start, self.s.root().end()?)?;
        let k = key(self.i, p);
        let large = p.2.max(p.1) as usize > self.rd.cache.borrow().limit;
        let cached = if large {
            self.large
                .borrow()
                .as_ref()
                .filter(|(key, _)| *key == k)
                .map(|(_, b)| b.clone())
        } else {
            self.rd.cache.borrow_mut().get(k)
        };
        if let Some(b) = cached {
            self.rd.record(|m| m.hits += 1);
            return Ok(self.copy_if_requested(b));
        }
        let raw = if let Some(b) = &self.small {
            self.verified_slice(b, self.s.start, p)?
        } else if matches!(kind, Kind::Dictionary(true))
            && let Some((tail, start)) = self.dictionary_tail(p)
        {
            self.verified_slice(&tail, start, p)?
        } else {
            let b = self.rd.read_segment(self.i, p.0, p.1.into())?;
            self.verified_slice(&b, p.0, p)?
        };
        let b = self.decode(raw, p, kind)?;
        // Small uncompressed views are already backed by a charged buffer.
        if large {
            self.large.replace(Some((k, b.clone())));
        } else if self.small.is_none() || !kind.stored(p) {
            self.rd.cache.borrow_mut().put(k, b.clone())
        }
        Ok(b)
    }
    /// Coalesce nearby uncached pages while verifying each pin separately.
    pub fn gather(&self, refs: &[&Pin], kind: Kind) -> Result<()> {
        if self.small.is_some() || self.rd.policy.single {
            return Ok(());
        }
        for p in refs {
            p.check(self.s.start, self.s.root().end()?)?;
        }
        let limit = self.rd.cache.borrow().limit;
        let mut j = 0;
        while j < refs.len() {
            let first = refs[j];
            j += 1;
            let mut decoded = first.2 as usize;
            if decoded > limit || self.rd.cache.borrow().items.contains(&key(self.i, first)) {
                continue;
            }
            let start = j - 1;
            while j < refs.len()
                && decoded + refs[j].2 as usize <= limit
                && self
                    .rd
                    .policy
                    .merge(first.0, refs[j - 1].end()?, refs[j].0, refs[j].end()?)
                && !self.rd.cache.borrow().items.contains(&key(self.i, refs[j]))
            {
                decoded += refs[j].2 as usize;
                j += 1
            }
            if j - start == 1 {
                continue;
            }
            let len = (refs[j - 1].end()? - first.0) as usize;
            let b = self.rd.read_segment(self.i, first.0, len as u64)?;
            let mut shared = vec![];
            let mut used = 0;
            for &p in &refs[start..j] {
                used += p.1 as usize;
                let data = self.decode(self.verified_slice(&b, first.0, p)?, p, kind)?;
                let k = key(self.i, p);
                if kind.stored(p) && !self.rd.policy.copy {
                    shared.push((k, data));
                } else {
                    self.rd.cache.borrow_mut().put(k, data);
                }
            }
            self.rd.record(|m| m.gap_bytes += (len - used) as u64);
            self.rd.cache.borrow_mut().put_shared(len, shared);
        }
        Ok(())
    }
    pub(crate) fn cycle_prefetch_bytes(&self, d: &Dict) -> Result<Option<usize>> {
        if self.small.is_some() {
            return Ok(None);
        }
        let Some(first) = d.pages.first() else {
            return Ok(None);
        };
        let Some(last) = d.pages.last() else {
            return Ok(None);
        };
        let size = last
            .end()?
            .checked_sub(first.0)
            .context("invalid page extent")?;
        if size > self.rd.policy.max_range_bytes.min(PREFETCH_BYTES)
            || self.rd.cache.borrow().items.contains(&key(self.i, first))
        {
            return Ok(None);
        }
        Ok(Some(size as usize))
    }
    // A zero-length key at the dictionary root is distinct from both the
    // section start and the synthetic frame keys inside the offset table.
    fn dictionary_tail(&self, pin: &Pin) -> Option<(ReadRange, u64)> {
        let end = self.s.root().0;
        if end.checked_sub(pin.0)? > DEFAULT_GAP || pin.end().ok()? > end {
            return None;
        }
        let tail = self.rd.cache.borrow_mut().get_range((self.i, end, 0))?;
        let start = end.checked_sub(tail.len() as u64)?;
        (pin.0 >= start).then_some((tail, start))
    }

    fn dictionary_root(&self, p: &Pin, lo: u64) -> Result<Bytes> {
        let policy = self.rd.policy;
        let n = u64::from(p.1);
        // Large dictionaries can end in several tiny, contiguous IRI
        // frames. Read no more than 1/8 extra and keep that tail untrusted
        // until a specific frame pin is verified against this response.
        let extra = DEFAULT_GAP
            .min(policy.max_gap_bytes)
            .min(n / 8)
            .min(policy.max_range_bytes.saturating_sub(n));
        if extra == 0
            || policy.single
            || policy.copy
            || self.small.is_some()
            || p.0.saturating_sub(lo) <= DEFAULT_RANGE
            || self.rd.limits.bytes < ReadLimits::default().bytes
            || n + extra > self.rd.remaining_io().1
            || n + extra > self.rd.cache.borrow().limit as u64
            || self.rd.cache.borrow().items.contains(&key(self.i, p))
        {
            return self.page(p, Kind::Directory);
        }
        p.check_metadata(lo, self.s.root().end()?)?;
        let start = p.0 - extra;
        let range = self.rd.read_segment(self.i, start, n + extra)?;
        let root = self.decode(self.verified_slice(&range, start, p)?, p, Kind::Directory)?;
        self.rd.record(|m| m.gap_bytes += extra);
        self.rd.cache.borrow_mut().put_shared(
            range.len(),
            vec![
                ((self.i, p.0, 0), range.subrange(0..extra as usize)),
                (key(self.i, p), root.clone().into()),
            ],
        );
        Ok(root)
    }

    pub fn dict(&self) -> Result<Rc<Dict>> {
        let k = (self.i, self.s.start);
        if let Some(d) = self.rd.roots.borrow_mut().get(&k) {
            return Ok(d.clone());
        }
        let p = &self.s.root();
        let lo = self.s.index(2).end()?;
        let page = self.dictionary_root(p, lo)?;
        // Only the dictionary root and its cache use the original IRI.
        // SPARQL always observes the current logical graph.
        let graph = self
            .rd
            .dictionary_graphs
            .get(&self.i)
            .map_or_else(|| self.graph(), |g| g.as_ref());
        let shared = self.rd.shared_roots.as_ref();
        let mut d = if let Some(data) = shared.and_then(|cache| cache.get(p, graph, lo, page.len()))
        {
            Dict::shared(data)
        } else {
            let d = Dict::parse(&page, graph, lo, p.0)?;
            self.rd.record(|m| m.roots_parsed += 1);
            if let Some(cache) = shared {
                cache.insert(p, graph, lo, page.len(), &d.data);
            }
            d
        };
        d.diagnostics = self.rd.diagnostics;
        let d = Rc::new(d);
        self.rd.roots.borrow_mut().put(k, d.clone());
        Ok(d)
    }
    /// Return only the decoded frame containing the local ID. The zero-length
    /// cache keys are inside the offset table, distinct from section starts.
    pub fn dictionary_block(&self, d: &Dict, id: usize) -> Result<Bytes> {
        ensure!(id < d.n);
        let i = id / TERMS;
        let p = &d.pages[i];
        if d.frame_terms == TERMS {
            return self.page(p, Kind::dictionary(d));
        }
        let count = TERMS.min(d.n - i * TERMS);
        let frame = id % TERMS / d.frame_terms;
        // Use the same verified read, decompression limits and shared cache
        // as a single-frame page. Prefer a resident or prefetched full page.
        let indexed = d.frames.page(i).map(|group| &group[frame].pin);
        if let Some(pin) = indexed {
            let whole = key(self.i, p);
            if self.small.is_none()
                && !self.rd.cache.borrow().items.contains(&whole)
                && self
                    .large
                    .borrow()
                    .as_ref()
                    .is_none_or(|(k, _)| *k != whole)
            {
                return self.page(pin, Kind::Dictionary(true));
            }
        }
        let offset =
            p.0.checked_add(1 + frame as u64)
                .context("frame key overflow")?;
        let k = indexed.map_or((self.i, offset, 0), |pin| key(self.i, pin));
        if let Some(data) = self.rd.cache.borrow_mut().get(k) {
            self.rd.record(|m| m.hits += 1);
            return Ok(self.copy_if_requested(data));
        }
        // Small sections already retain immutable compressed bytes. Verify
        // the whole page only once during this scan, including unused frames.
        let checked = self.validated_frames.borrow().contains(&i);
        let stored = if checked && let Some(small) = &self.small {
            let start =
                usize::try_from(p.0.checked_sub(self.s.start).context("negative subrange")?)?;
            let end = start.checked_add(p.1 as usize).context("range overflow")?;
            ensure!(end <= small.len());
            self.copy_if_requested(small.slice(start..end))
        } else {
            self.page(p, Kind::Framed)?
        };
        if !checked {
            crate::frames::validate(&stored, count, d.flags, p.2)?;
            self.validated_frames.borrow_mut().insert(i);
        }
        let range = crate::frames::range(&stored, count.div_ceil(d.frame_terms), frame)?;
        let data = &stored[range.clone()];
        let n = crate::frames::decoded_len(data)?;
        if let Some(pin) = indexed {
            ensure!(
                pin.0 == p.0 + range.start as u64
                    && pin.1 as usize == range.len()
                    && pin.2 as usize == n,
                "frame directory disagrees with page"
            );
        }
        let mut stats = self.rd.stats.borrow_mut();
        if self.rd.diagnostics {
            stats.dictionary_frames += 1;
            stats.dictionary_decoded += n as u64;
        }
        stats.decoded += n as u64;
        ensure!(
            stats.decoded <= self.rd.limits.decoded,
            "decoded byte budget exceeded"
        );
        let data = self.rd.memory.decoded(
            crate::memory::PageKey {
                digest: p.3,
                decoded: n.try_into()?,
                codec: 4,
                start: range.start.try_into()?,
                end: range.end.try_into()?,
            },
            n,
            || decompress(data, n),
        )?;
        self.rd.cache.borrow_mut().put(k, data.clone());
        Ok(data)
    }
    pub fn lookup(&self, d: &Dict, key: &[u8]) -> Result<Option<u32>> {
        let Some(i) = d.candidate(key) else {
            return Ok(None);
        };
        let base = i * TERMS;
        let mut lo = 0;
        let mut hi = TERMS.min(d.n - base).div_ceil(d.frame_terms);
        // The root can identify a frame without decoding its neighbors.
        if let Some(frame) = d.frames.candidate(i, key) {
            lo = frame;
            hi = frame + 1;
        }
        // Older or small pages use their first words as fence keys.
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            let data = self.dictionary_block(d, base + mid * d.frame_terms)?;
            if d.block(i, mid, &data)?.word(0)?.as_ref() <= key {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let start = base + lo * d.frame_terms;
        let data = self.dictionary_block(d, start)?;
        let id = d
            .block(i, lo, &data)?
            .find(key)?
            .map(|j| (start + j) as u32);
        self.rd.record(|m| m.prefix_lookups += d.lookups.replace(0));
        Ok(id)
    }
}
#[derive(Debug)]
pub struct Entry {
    pub first: Row,
    pub pin: Pin,
}
/// Lower-bound routing includes the predecessor, even at a page boundary.
pub fn entries(mut b: &[u8], lo: u64, hi: u64) -> Result<Vec<Entry>> {
    ensure!(!b.is_empty() && b.len().is_multiple_of(60));
    let mut out = Vec::<Entry>::new();
    let mut next = lo;
    while !b.is_empty() {
        let first = pack::row(&take::<12>(&mut b)?);
        let pin = Pin::read(&mut b)?;
        pin.check_metadata(next, hi)?;
        next = pin.end()?;
        ensure!(
            out.last().is_none_or(|e| e.first < first),
            "index keys out of order"
        );
        out.push(Entry { first, pin });
    }
    Ok(out)
}
pub fn overlap(a: &[Entry], lo: Row, hi: Row) -> &[Entry] {
    let left = a.partition_point(|e| e.first <= lo).saturating_sub(1);
    let right = a.partition_point(|e| e.first <= hi);
    &a[left..right]
}
impl View<'_> {
    pub fn leaves(&self, order: usize, lo: Row, hi: Row) -> Result<Vec<Entry>> {
        let p = &self.s.index(order);
        let start = if order == 0 {
            self.s.start
        } else {
            self.s.index(order - 1).end()?
        };
        let groups = entries(&self.page(p, Kind::Directory)?, start, p.0)?;
        ensure!(groups.len() as u64 == self.s.triples.div_ceil((ROWS * FANOUT) as u64));
        let mut leaves = vec![];
        let dirs = overlap(&groups, lo, hi);
        self.gather(
            &dirs.iter().map(|d| &d.pin).collect::<Vec<_>>(),
            Kind::Directory,
        )?;
        for g in dirs {
            let a = entries(&self.page(&g.pin, Kind::Directory)?, start, groups[0].pin.0)?;
            ensure!(a.len() <= FANOUT && a[0].first == g.first);
            let relevant = overlap(&a, lo, hi);
            for e in relevant {
                ensure!(e.pin.2 as usize <= ROWS * 12 && e.pin.2 % 12 == 0 && e.pin.1 <= e.pin.2);
                leaves.push(Entry {
                    first: e.first,
                    pin: e.pin.clone(),
                })
            }
        }
        Ok(leaves)
    }
}
