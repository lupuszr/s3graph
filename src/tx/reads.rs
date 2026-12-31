//! Shared raw RDF ranges. Each reader still checks its own pins,
//! applies its own masks and keeps its lease until the query finishes.
use super::{Backend, DATA, Database};
use crate::reader::{PrefetchPool, Reader};
use crate::store::ReadRange;
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use lru::LruCache;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

/// Independent read optimizations for one database and its clones.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadOptions {
    /// Raw immutable range bytes plus an allowance per entry. Zero disables retention.
    pub rdf_cache_bytes: usize,
    /// Join concurrent requests for identical physical ranges, even without retention.
    pub singleflight: bool,
    /// Use a single lazily created prefetch pool across snapshots.
    pub shared_pool: bool,
    /// Skip per-row and per-page diagnostics. Budgets and planner state remain active.
    pub skip_diagnostics: bool,
}

impl Database {
    /// Configure the query workspace before cloning the database.
    pub fn with_memory_options(mut self, options: super::MemoryOptions) -> Result<Self> {
        crate::tx::Backend::configure(&mut self.0)?.rdf.memory =
            Arc::new(crate::memory::Memory::new(options));
        Ok(self)
    }
    /// Metadata counts, decoded hits, spills, spilled rows, live and peak managed bytes.
    pub fn memory_metrics(&self) -> [u64; 6] {
        use std::sync::atomic::Ordering::Relaxed;
        let c = &self.0.rdf.memory.counters;
        [
            c.counts.load(Relaxed),
            c.hits.load(Relaxed),
            c.spills.load(Relaxed),
            c.spill_rows.load(Relaxed),
            c.used.load(Relaxed) as u64,
            c.peak.load(Relaxed) as u64,
        ]
    }

    /// Configure before cloning the handle or opening snapshots.
    pub fn with_read_options(mut self, options: ReadOptions) -> Result<Self> {
        let backend = crate::tx::Backend::configure(&mut self.0)?;
        let mut reads = Reads::new(options);
        reads.memory = backend.rdf.memory.clone();
        backend.rdf = reads;
        Ok(self)
    }

    /// True once a multi-object prefetch has initialized the shared workers.
    pub fn shared_prefetch_ready(&self) -> bool {
        self.0
            .rdf
            .pool
            .as_ref()
            .and_then(|pool| pool.get())
            .is_some_and(Result::is_ok)
    }

    /// Accounted LRU occupancy, excluding working buffers still held by queries.
    pub fn rdf_cache_bytes(&self) -> usize {
        self.0.rdf.state.lock().unwrap().used
    }
}

// Store the exact suffix, including case, even for imported object names.
// The declared object size must match too. Never key by snapshot-local ordinal.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct Key {
    id: [u8; 32],
    offset: u64,
    len: usize,
    total: u64,
}

type Flight = OnceLock<Result<ReadRange, String>>;
struct State {
    entries: LruCache<Key, ReadRange>,
    used: usize,
    pending: HashMap<Key, Arc<Flight>>,
}
fn charge(len: usize) -> usize {
    len + size_of::<(Key, ReadRange)>() + 64 + ReadRange::allowance(len)
}

impl State {
    // A previous scan may have read a whole filter run. Bound the work
    // under the shared lock regardless of the number of cached ranges.
    fn covering(&mut self, key: Key) -> Option<ReadRange> {
        let (parent, start) = self.entries.iter().take(16).find_map(|(&parent, _)| {
            if parent.id != key.id || parent.total != key.total || parent.len <= key.len {
                return None;
            }
            let start = usize::try_from(key.offset.checked_sub(parent.offset)?).ok()?;
            (start <= parent.len - key.len).then_some((parent, start))
        })?;
        Some(self.entries.get(&parent)?.subrange(start..start + key.len))
    }

    fn insert(&mut self, key: Key, data: &ReadRange, limit: usize) {
        // Always retain the complete transport response before any slicing.
        let cost = charge(data.len());
        if cost > limit || self.entries.contains(&key) {
            return;
        }
        while self.used > limit - cost {
            let (_, old) = self.entries.pop_lru().unwrap();
            self.used -= charge(old.len());
        }
        self.entries.put(key, data.clone());
        self.used += cost;
    }
}

pub(super) struct Reads {
    pub memory: Arc<crate::memory::Memory>,
    options: ReadOptions,
    pool: Option<Arc<PrefetchPool>>,
    state: Mutex<State>,
}

impl Reads {
    pub fn new(options: ReadOptions) -> Self {
        Self {
            options,
            memory: Arc::new(crate::memory::Memory::new(Default::default())),
            pool: options.shared_pool.then(Arc::default),
            state: Mutex::new(State {
                entries: LruCache::unbounded(),
                used: 0,
                pending: HashMap::new(),
            }),
        }
    }

    pub fn configure(&self, reader: &mut Reader) {
        reader.shared_pool = self.pool.clone();
        reader.set_memory(self.memory.clone());
        reader.diagnostics = !self.options.skip_diagnostics;
    }

    fn read(&self, key: Key, load: impl FnOnce() -> Result<Bytes>) -> Result<(ReadRange, Source)> {
        let limit = self.options.rdf_cache_bytes;
        let mut state = self.state.lock().unwrap();
        if limit > 0
            && let Some(data) = state.entries.get(&key)
        {
            return Ok((data.clone(), Source::Cached));
        }
        let fetch = || {
            let data = load()?;
            ensure!(data.len() == key.len, "short RDF read");
            Ok(if charge(key.len) <= limit {
                ReadRange::retained(data)
            } else {
                data.into()
            })
        };
        if !self.options.singleflight {
            drop(state);
            let data = fetch()?;
            self.state.lock().unwrap().insert(key, &data, limit);
            return Ok((data, Source::Loaded));
        }
        let flight = state.pending.entry(key).or_default().clone();
        drop(state);
        // Only requests for this key wait. The initializer performs synchronous
        // I/O on its own thread and never needs a task on the same Rayon pool.
        let mut source = Source::Joined;
        let result = flight.get_or_init(|| {
            source = Source::Loaded;
            let result = fetch().map_err(|e: anyhow::Error| format!("{e:#}"));
            let mut state = self.state.lock().unwrap();
            if let Ok(data) = &result {
                state.insert(key, data, limit);
            }
            state.pending.remove(&key);
            result
        });
        match result {
            Ok(data) => Ok((data.clone(), source)),
            Err(error) => anyhow::bail!("{error}"),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Source {
    Loaded,
    Cached,
    Joined,
}

impl Backend {
    pub(super) fn cached_subrange(
        &self,
        name: &str,
        offset: u64,
        len: usize,
        total: u64,
    ) -> Option<ReadRange> {
        if self.rdf.options.rdf_cache_bytes == 0 {
            return None;
        }
        let id = name.strip_prefix(DATA)?.as_bytes().try_into().ok()?;
        let data = self.rdf.state.lock().unwrap().covering(Key {
            id,
            offset,
            len,
            total,
        })?;
        self.count(|s| s.rdf_cache_hits += 1);
        Some(data)
    }

    pub fn rdf_range(&self, name: &str, offset: u64, len: usize, total: u64) -> Result<ReadRange> {
        let fetch = || self.range(name, offset, len, total);
        if self.rdf.options.rdf_cache_bytes == 0 && !self.rdf.options.singleflight {
            return fetch().map(ReadRange::from);
        }
        crate::store::validate(offset, len, total)?;
        let id = name
            .strip_prefix(DATA)
            .context("invalid RDF key")?
            .as_bytes()
            .try_into()?;
        let (data, source) = self.rdf.read(
            Key {
                id,
                offset,
                len,
                total,
            },
            fetch,
        )?;
        match source {
            Source::Loaded => (),
            Source::Cached => self.count(|s| s.rdf_cache_hits += 1),
            Source::Joined => self.count(|s| s.rdf_coalesced += 1),
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::Answer;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    const A: Key = Key {
        id: [b'a'; 32],
        offset: 0,
        len: 4,
        total: 16,
    };

    #[test]
    fn subrange_keeps_the_original_immutable_identity_and_byte_charge() -> Result<()> {
        let reads = Reads::new(ReadOptions {
            rdf_cache_bytes: charge(A.len),
            ..Default::default()
        });
        let parent = Key { offset: 3, ..A };
        let (full, _) = reads.read(parent, || Ok(Bytes::from_static(b"abcd")))?;
        let sub = Key {
            offset: 5,
            len: 2,
            ..A
        };
        let mut state = reads.state.lock().unwrap();
        let slice = state.covering(sub).unwrap();
        assert_eq!(slice.as_ptr(), full[2..].as_ptr());
        assert_eq!(state.used, charge(A.len));
        assert!(state.covering(Key { offset: 2, ..sub }).is_none());
        assert!(state.covering(Key { offset: 6, ..sub }).is_none());
        assert!(
            state
                .covering(Key {
                    id: [b'b'; 32],
                    ..sub
                })
                .is_none()
        );
        assert!(state.covering(Key { total: 15, ..sub }).is_none());
        Ok(())
    }

    #[test]
    fn exact_ranges_share_storage_and_evict_by_bytes() -> Result<()> {
        let bytes = Bytes::from(vec![1; 4]);
        let cache = Reads::new(ReadOptions {
            rdf_cache_bytes: 2 * charge(4),
            ..Default::default()
        });
        let b = Key { offset: 4, ..A };
        let read = |key| cache.read(key, || Ok(bytes.clone()));
        assert_eq!(read(A)?.1, Source::Loaded);
        assert_eq!(read(b)?.1, Source::Loaded);
        let hit = cache.read(A, || unreachable!())?;
        assert_eq!(hit.0.as_ptr(), bytes.as_ptr());
        assert_eq!(hit.1, Source::Cached);
        assert_eq!(read(Key { total: 17, ..A })?.1, Source::Loaded);
        assert_eq!(read(A)?.1, Source::Cached);
        assert_eq!(read(b)?.1, Source::Loaded);
        assert_eq!(
            read(Key {
                id: [b'b'; 32],
                ..A
            })?
            .1,
            Source::Loaded
        );
        let large = Key {
            len: 512,
            total: 512,
            ..A
        };
        for _ in 0..2 {
            assert_eq!(
                cache.read(large, || Ok(vec![2; 512].into()))?.1,
                Source::Loaded
            );
        }
        assert_eq!(cache.state.lock().unwrap().used, 2 * charge(4));
        assert_eq!(&hit.0[..], &[1; 4]);
        Ok(())
    }

    #[test]
    fn concurrent_misses_share_success_and_failure_without_retention() -> Result<()> {
        let reads = Reads::new(ReadOptions {
            singleflight: true,
            ..Default::default()
        });
        for fail in [false, true] {
            let n = 8;
            let start = Barrier::new(n);
            let calls = AtomicUsize::new(0);
            let bytes = Bytes::from(vec![1; 4]);
            std::thread::scope(|scope| {
                let tasks: Vec<_> = (0..n)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            reads.read(A, || {
                                calls.fetch_add(1, Ordering::Relaxed);
                                // Hold the response until every client has joined this key.
                                let t = Instant::now();
                                while Arc::strong_count(&reads.state.lock().unwrap().pending[&A])
                                    <= n
                                {
                                    assert!(t.elapsed() < Duration::from_secs(5));
                                    std::thread::yield_now();
                                }
                                ensure!(!fail, "connection closed");
                                Ok(bytes.clone())
                            })
                        })
                    })
                    .collect();
                for task in tasks {
                    let result = task.join().unwrap();
                    if fail {
                        assert!(
                            result
                                .unwrap_err()
                                .to_string()
                                .contains("connection closed")
                        );
                    } else {
                        assert_eq!(result.unwrap().0.as_ptr(), bytes.as_ptr());
                    }
                }
            });
            assert_eq!(calls.into_inner(), 1);
            assert!(reads.state.lock().unwrap().pending.is_empty());
        }
        assert!(reads.read(A, || Ok(Bytes::new())).is_err());
        assert_eq!(reads.read(A, || Ok(vec![4; 4].into()))?.1, Source::Loaded);
        Ok(())
    }

    #[test]
    fn another_range_can_load_during_a_flight() -> Result<()> {
        let reads = Reads::new(all());
        let value = reads.read(A, || {
            let other = reads.read(Key { offset: 4, ..A }, || Ok(vec![2; 4].into()))?;
            assert_eq!(other.1, Source::Loaded);
            Ok(vec![1; 4].into())
        })?;
        assert_eq!(value.1, Source::Loaded);
        Ok(())
    }

    #[test]
    fn eviction_never_carries_verification_into_a_new_download() -> Result<()> {
        let reads = Reads::new(ReadOptions {
            rdf_cache_bytes: charge(A.len),
            ..Default::default()
        });
        let pin = crate::format::Pin::new(0, b"good", 4)?;
        let (held, _) = reads.read(A, || Ok(Bytes::from_static(b"good")))?;
        held.verified_slice(0, &pin)?;
        let (shared, source) = reads.read(A, || unreachable!())?;
        assert_eq!(source, Source::Cached);
        shared.verified_slice(0, &pin)?;
        assert_eq!(reads.state.lock().unwrap().used, charge(A.len));
        reads.read(Key { offset: 4, ..A }, || Ok(Bytes::from_static(b"also")))?;
        let (new, source) = reads.read(A, || Ok(Bytes::from_static(b"oops")))?;
        assert_eq!(source, Source::Loaded);
        assert!(new.verified_slice(0, &pin).is_err());
        assert_eq!(&held.verified_slice(0, &pin)?[..], b"good");
        Ok(())
    }

    #[test]
    fn cached_bytes_still_require_a_valid_page_digest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?.with_read_options(all())?;
        db.update("one", "INSERT DATA { <urn:s> <urn:p> 1 }")?;
        let q = "SELECT * WHERE { ?s ?p ?o }";
        db.snapshot(None)?.query(q)?;
        {
            let mut state = db.0.rdf.state.lock().unwrap();
            assert!(!state.entries.is_empty());
            for (_, data) in state.entries.iter_mut() {
                *data = Bytes::from(vec![0; data.len()]).into();
            }
        }
        db.take_io();
        let error = db.snapshot(None)?.query(q).unwrap_err();
        assert!(
            format!("{error:#}").contains("digest mismatch"),
            "{error:#}"
        );
        assert!(db.io().rdf_cache_hits > 0);
        Ok(())
    }

    fn all() -> ReadOptions {
        ReadOptions {
            rdf_cache_bytes: 1 << 20,
            singleflight: true,
            shared_pool: true,
            skip_diagnostics: true,
        }
    }

    #[test]
    fn masks_and_leases_stay_snapshot_local_after_warmup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?.with_read_options(all())?;
        db.update("one","INSERT DATA { GRAPH <urn:a> { <urn:s> <urn:p> 1,2 } GRAPH <urn:b> { <urn:s> <urn:p> 3 } }")?;
        let q = "SELECT ?o WHERE { GRAPH <urn:a> { <urn:s> <urn:p> ?o } } ORDER BY ?o";
        let old = db.prepare_query(None, q, false)?;
        let expected = old.execute()?;
        assert!(matches!(&expected,Answer::Select{rows,..} if rows.len()==2));
        db.take_io();
        assert_eq!(
            db.clone().prepare_query(None, q, false)?.execute()?,
            expected
        );
        let io = db.take_io();
        assert_eq!(io.data_reads, 0);
        assert!(io.rdf_cache_hits > 0 && io.reads > 0);
        // A different handle can publish while a read is pinned.
        Database::local(dir.path())?.update(
            "mask",
            "DELETE DATA { GRAPH <urn:a> { <urn:s> <urn:p> 1 } }",
        )?;
        let current = db.prepare_query(None, q, false)?;
        assert_eq!(current.version, 2);
        assert!(matches!(current.execute()?,Answer::Select{rows,..} if rows.len()==1));
        assert!(db.take_io().rdf_cache_hits > 0);
        assert_eq!(old.execute()?, expected);
        assert!(db.gc(1).is_err());
        drop((old, current));
        db.restore("restore", 1)?;
        assert_eq!(db.snapshot(None)?.query(q)?, expected);
        db.gc(1)?;
        assert!(db.prepare_query(Some(1), q, false).is_err());
        assert_eq!(db.prepare_query(None, q, false)?.execute()?, expected);
        Ok(())
    }

    #[test]
    fn prefetch_pool_is_shared_and_lean_readers_still_enforce_budgets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?.with_read_options(all())?;
        for i in 0..3 {
            db.update(
                &format!("i{i}"),
                &format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} }}"),
            )?;
        }
        let q = "SELECT * WHERE { ?s ?p ?o } ORDER BY ?s";
        let snapshot = db.snapshot(None)?;
        let other = db.clone().snapshot(None)?;
        assert!(Arc::ptr_eq(
            snapshot.reader.shared_pool.as_ref().unwrap(),
            other.reader.shared_pool.as_ref().unwrap()
        ));
        assert!(!db.shared_prefetch_ready());
        let expected = Database::local(dir.path())?.snapshot(None)?.query(q)?;
        assert_eq!(snapshot.query(q)?, expected);
        assert!(db.shared_prefetch_ready());
        let m = snapshot.reader.metrics();
        assert!(m.reads > 0 && m.decoded > 0);
        assert_eq!(
            (m.calls, m.yielded, m.touched, m.segments_touched),
            (0, 0, 0, 0)
        );
        other.reader.stats.borrow_mut().reads = 32768;
        assert!(other.query(q).is_err());
        let other = db.snapshot(None)?;
        other.reader.stats.borrow_mut().decoded = 512 << 20;
        assert!(other.query(q).is_err());
        Ok(())
    }
}
