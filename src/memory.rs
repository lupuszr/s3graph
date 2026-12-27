//! Reservations shared by readers of the same database, and a bounded decoded
//! page cache. Neither the lease nor any graph-specific state is cached here.
use anyhow::Result;
use bytes::Bytes;
use lru::LruCache;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};

#[derive(Clone, Copy, Debug)]
pub struct MemoryOptions {
    pub indexed_counts: bool,
    pub compact_seen: bool,
    /// Cache verified dictionary frames and unpacked index pages.
    pub decoded_bytes: usize,
    /// Aggregate budget for managed read buffers. Zero keeps the original local limits.
    pub workspace_bytes: usize,
}

impl Default for MemoryOptions {
    fn default() -> Self {
        Self {
            indexed_counts: true,
            compact_seen: true,
            decoded_bytes: 32 << 20,
            workspace_bytes: 0,
        }
    }
}

#[derive(Default)]
pub(crate) struct Counters {
    pub counts: AtomicU64,
    pub hits: AtomicU64,
    pub spills: AtomicU64,
    pub spill_rows: AtomicU64,
    pub used: AtomicUsize,
    pub peak: AtomicUsize,
}

pub(crate) struct Memory {
    pub(crate) ibf: crate::reader::adaptive::Shared,
    pub options: MemoryOptions,
    pub counters: Arc<Counters>,
    pages: Mutex<Pages>,
}
impl Memory {
    pub fn new(options: MemoryOptions) -> Self {
        Self {
            options,
            counters: Arc::default(),
            ibf: Default::default(),
            pages: Mutex::new(Pages {
                entries: LruCache::unbounded(),
                used: 0,
            }),
        }
    }
    pub fn reservation(&self) -> Reservation {
        Reservation {
            bytes: 0,
            limit: self.options.workspace_bytes,
            stats: self.counters.clone(),
        }
    }
    pub fn working(&self) -> Reservation {
        let mut r = self.reservation();
        // Keep room for the pages a disk-backed probe must still be able to read.
        if r.limit > 0 {
            r.limit = (r.limit / 2).max(1);
        }
        r
    }
    pub fn spill(&self) {
        self.counters.spills.fetch_add(1, Relaxed);
    }
    pub fn spilled_row(&self) {
        self.counters.spill_rows.fetch_add(1, Relaxed);
    }
    pub fn decoded(
        &self,
        key: PageKey,
        size: usize,
        decode: impl FnOnce() -> Result<Bytes>,
    ) -> Result<Bytes> {
        let limit = self.options.decoded_bytes;
        let charge = size + size_of::<PageKey>() + 160;
        if charge > limit {
            return decode();
        }
        let cell = {
            let mut pages = self.pages.lock().unwrap();
            if let Some(entry) = pages.entries.get(&key) {
                self.counters.hits.fetch_add(1, Relaxed);
                entry.clone()
            } else {
                while pages.used > limit - charge {
                    pages.used -= pages.entries.pop_lru().unwrap().1.charge;
                }
                let mut reservation = self.reservation();
                if !reservation.resize(charge) {
                    drop(pages);
                    return decode();
                }
                let entry = Arc::new(Page {
                    charge,
                    _reservation: reservation,
                    value: OnceLock::new(),
                });
                pages.used += charge;
                pages.entries.put(key, entry.clone());
                entry
            }
        };
        // Never hold the LRU lock across decoding. Bytes::from_owner lets a
        // local reader keep the reservation alive after eviction, without a copy.
        let result = cell
            .value
            .get_or_init(|| decode().map_err(|e| format!("{e:#}")));
        if let Err(e) = result {
            anyhow::bail!("{e}")
        }
        Ok(Bytes::from_owner(Handle(cell)))
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) struct PageKey {
    pub digest: [u8; 32],
    pub decoded: u32,
    pub codec: u8,
    pub start: u32,
    pub end: u32,
}
struct Pages {
    entries: LruCache<PageKey, Arc<Page>>,
    used: usize,
}
struct Page {
    charge: usize,
    _reservation: Reservation,
    value: OnceLock<Result<Bytes, String>>,
}
struct Handle(Arc<Page>);
impl AsRef<[u8]> for Handle {
    fn as_ref(&self) -> &[u8] {
        self.0.value.get().unwrap().as_ref().unwrap().as_ref()
    }
}

/// Bytes are charged on growth and returned on shrinking, cancellation or EOF.
pub(crate) struct Reservation {
    bytes: usize,
    limit: usize,
    stats: Arc<Counters>,
}
impl Reservation {
    pub fn resize(&mut self, n: usize) -> bool {
        if self.limit == 0 {
            return true;
        }
        if n > self.bytes {
            let extra = n - self.bytes;
            let Ok(prev) = self.stats.used.fetch_update(Relaxed, Relaxed, |used| {
                used.checked_add(extra).filter(|&v| v <= self.limit)
            }) else {
                return false;
            };
            self.stats.peak.fetch_max(prev + extra, Relaxed);
        } else if n < self.bytes {
            self.stats.used.fetch_sub(self.bytes - n, Relaxed);
        }
        self.bytes = n;
        true
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.resize(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(start: u32) -> PageKey {
        PageKey {
            digest: [6; 32],
            codec: 4,
            start,
            end: start + 1,
            decoded: 256,
        }
    }

    #[test]
    fn concurrent_hits_share_bytes_and_keep_evicted_pages_charged() -> Result<()> {
        let memory = Memory::new(MemoryOptions {
            workspace_bytes: 4096,
            decoded_bytes: 600,
            ..Default::default()
        });
        let calls = AtomicUsize::new(0);
        let pages = std::thread::scope(|s| {
            let tasks = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        memory.decoded(key(0), 256, || {
                            calls.fetch_add(1, Relaxed);
                            Ok(Bytes::from(vec![1; 256]))
                        })
                    })
                })
                .collect::<Vec<_>>();
            tasks
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Result<Vec<_>>>()
        })?;
        assert_eq!(calls.load(Relaxed), 1);
        assert!(pages.iter().all(|p| p.as_ptr() == pages[0].as_ptr()));
        let used = memory.counters.used.load(Relaxed);
        assert!(used >= 256);
        let other = memory.decoded(key(1), 256, || Ok(Bytes::from(vec![2; 256])))?;
        assert_eq!(other[0], 2);
        assert_eq!(pages[0][0], 1);
        assert_eq!(memory.counters.used.load(Relaxed), 2 * used);
        drop(pages);
        assert_eq!(memory.counters.used.load(Relaxed), used);
        let mut reserve = memory.reservation();
        assert!(reserve.resize(4096 - used));
        assert!(!reserve.resize(4097 - used));
        assert_eq!(memory.counters.peak.load(Relaxed), 4096);
        Ok(())
    }
}
