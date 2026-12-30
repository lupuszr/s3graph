//! Immutable buffers shared by readers, writers and membership probes.
//! HEAD, leases, publication verification and GC bypass this cache.
use super::tree::Page;
use anyhow::{Result, ensure};
use bytes::Bytes;
use lru::LruCache;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

type Key = ([u8; 16], u32);

#[derive(PartialEq)]
enum Source {
    Snapshot,
    ReadBack,
    Page(u8),
}

struct Entry {
    data: Bytes,
    digest: [u8; 32],
    total: u32,
    source: Source,
    backing: Backing,
}
// Only LRU entries count towards the budget. Traversals and active readers
// hold their own Bytes, so Arc::strong_count would charge the wrong lifetime.
#[derive(Clone)]
pub(super) enum Backing {
    Single,
    Merged(Arc<Group>),
}
pub(super) struct Group {
    bytes: usize,
    retained: AtomicUsize,
}
impl Backing {
    pub fn merged(bytes: usize) -> Self {
        Self::Merged(Arc::new(Group {
            bytes,
            retained: AtomicUsize::new(0),
        }))
    }
    // Changes to retained are serialized by the owning database's cache lock.
    fn retain(&self, len: usize) -> usize {
        match self {
            Self::Single => len,
            Self::Merged(g) if g.retained.fetch_add(1, Relaxed) == 0 => g.bytes,
            Self::Merged(_) => 0,
        }
    }
    fn release(&self, len: usize) -> usize {
        match self {
            Self::Single => len,
            Self::Merged(g) if g.retained.fetch_sub(1, Relaxed) == 1 => g.bytes,
            Self::Merged(_) => 0,
        }
    }
}
const ENTRY: usize = std::mem::size_of::<(Key, Entry)>() + 64;
pub(super) struct Shared {
    entries: LruCache<Key, Entry>,
    used: usize,
    budget: usize,
}

impl Shared {
    pub fn new(budget: usize) -> Self {
        Self {
            entries: LruCache::unbounded(),
            used: 0,
            budget,
        }
    }
    pub fn clear(&mut self) {
        while let Some((_, old)) = self.entries.pop_lru() {
            self.release(old);
        }
    }
    fn release(&mut self, old: Entry) {
        self.used -= ENTRY + old.backing.release(old.data.len());
    }
    pub fn pack(
        &mut self,
        id: [u8; 16],
        len: u64,
        digest: [u8; 32],
        writer: bool,
    ) -> Result<Option<Bytes>> {
        let Some(e) = self.entries.get(&(id, 0)) else {
            return Ok(None);
        };
        if e.source != Source::Snapshot && !writer {
            return Ok(None);
        }
        ensure!(
            e.data.len() as u64 == len && e.digest == digest,
            "cached pack reference mismatch"
        );
        Ok(Some(e.data.clone()))
    }
    pub fn containing(&mut self, p: Page, allow_read_back: bool) -> Result<Option<Bytes>> {
        let Some(e) = self.entries.get(&(p.id, 0)) else {
            return Ok(None);
        };
        if !allow_read_back && e.source != Source::Snapshot {
            return Ok(None);
        }
        ensure!(
            e.data.len() == p.total as usize,
            "cached pack size mismatch"
        );
        Ok(Some(e.data.clone()))
    }
    pub fn page(&mut self, p: Page) -> Result<Option<Bytes>> {
        let Some(e) = self.entries.get(&(p.id, p.start)) else {
            return Ok(None);
        };
        ensure!(
            e.total == p.total
                && e.data.len() == p.size as usize
                && e.digest == p.digest
                && e.source == Source::Page(p.level),
            "cached page reference mismatch"
        );
        Ok(Some(e.data.clone()))
    }
    pub fn insert_pack(&mut self, id: [u8; 16], digest: [u8; 32], data: Bytes) {
        let n = data.len();
        self.insert(
            (id, 0),
            digest,
            n as u32,
            Source::Snapshot,
            data,
            Backing::Single,
        );
    }
    /// Verification read-back may seed later writers and membership intersections.
    /// The first snapshot reader must still open the published root itself.
    pub fn insert_read_back(&mut self, id: [u8; 16], digest: [u8; 32], data: Bytes) {
        let n = data.len();
        self.insert(
            (id, 0),
            digest,
            n as u32,
            Source::ReadBack,
            data,
            Backing::Single,
        );
    }
    pub fn insert_page(&mut self, p: Page, data: Bytes, backing: Backing) {
        self.insert(
            (p.id, p.start),
            p.digest,
            p.total,
            Source::Page(p.level),
            data,
            backing,
        );
    }
    fn insert(
        &mut self,
        key: Key,
        digest: [u8; 32],
        total: u32,
        source: Source,
        data: Bytes,
        backing: Backing,
    ) {
        let full = match &backing {
            Backing::Single => data.len(),
            Backing::Merged(g) => g.bytes,
        };
        if full + ENTRY > self.budget {
            return;
        }
        // Reserve first: replacing or evicting the last sibling cannot free
        // the backing while the incoming entry also references it.
        let charge = ENTRY + backing.retain(data.len());
        if let Some(old) = self.entries.pop(&key) {
            self.release(old);
        }
        while self.used > self.budget - charge {
            let (_, old) = self.entries.pop_lru().unwrap();
            self.release(old);
        }
        self.entries.put(
            key,
            Entry {
                data,
                digest,
                total,
                source,
                backing,
            },
        );
        self.used += charge;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn siblings_charge_the_response_once_until_the_last_eviction() -> Result<()> {
        let data = Bytes::from(vec![1; 1024]);
        let owner = Backing::merged(data.len());
        let page = |i: u32| Page {
            id: [2; 16],
            start: 32 + 8 * i,
            size: 8,
            total: 2048,
            digest: [i as u8; 32],
            level: 0,
        };
        let mut cache = Shared::new(data.len() + 2 * ENTRY);
        for i in [0, 1, 1, 2] {
            let start = (8 * i) as usize;
            cache.insert_page(page(i), data.slice(start..start + 8), owner.clone());
        }
        assert!(cache.page(page(0))?.is_none());
        assert_eq!(cache.used, data.len() + 2 * ENTRY);
        assert_eq!(cache.page(page(1))?.unwrap().as_ptr(), data[8..].as_ptr());
        cache.insert_pack([4; 16], [1; 32], Bytes::from(vec![0; 1024]));
        assert!(cache.page(page(1))?.is_none());
        assert!(cache.page(page(2))?.is_none());
        assert_eq!(cache.used, 1024 + ENTRY);
        cache.insert_page(page(3), data.slice(..8), owner.clone());
        cache.clear();
        assert_eq!(cache.used, 0);
        cache.insert_page(page(4), data.slice(..8), owner);
        assert_eq!(cache.used, data.len() + ENTRY);
        Ok(())
    }
    #[test]
    fn hits_require_exact_references_and_eviction_is_byte_bounded() -> Result<()> {
        let p = Page {
            id: [1; 16],
            start: 40,
            size: 8,
            total: 512,
            digest: [3; 32],
            level: 0,
        };
        let mut cache = Shared::new(512);
        let data = Bytes::from_static(b"abcdefgh");
        cache.insert_page(p, data.clone(), Backing::Single);
        assert_eq!(cache.page(p)?.unwrap().as_ptr(), data.as_ptr());
        for wrong in [
            Page {
                digest: [9; 32],
                ..p
            },
            Page { total: 511, ..p },
            Page { size: 7, ..p },
            Page { level: 1, ..p },
        ] {
            assert!(cache.page(wrong).is_err())
        }
        let q = Page { start: 48, ..p };
        assert!(cache.page(q)?.is_none());
        cache.insert_page(q, data.clone(), Backing::merged(320));
        assert!(cache.page(p)?.is_none());
        assert_eq!(cache.page(q)?, Some(data));
        assert!(cache.used <= 512);
        cache.clear();
        cache.insert_pack(p.id, p.digest, Bytes::from(vec![0; 64]));
        for writer in [false, true] {
            assert!(cache.pack(p.id, 63, p.digest, writer).is_err());
            assert!(cache.pack(p.id, 64, [4; 32], writer).is_err());
        }
        let verified = Bytes::from(vec![1; 64]);
        cache.insert_read_back(p.id, p.digest, verified.clone());
        assert!(cache.pack(p.id, 64, p.digest, false)?.is_none());
        assert!(cache.pack(p.id, 64, [4; 32], true).is_err());
        assert_eq!(
            cache.pack(p.id, 64, p.digest, true)?.unwrap().as_ptr(),
            verified.as_ptr()
        );
        Ok(())
    }
}
