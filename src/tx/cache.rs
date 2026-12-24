//! Immutable buffers shared by snapshot readers and membership probes.
//! HEAD, leases, publication verification and GC bypass this cache.
use super::tree::Page;
use anyhow::{Result, ensure};
use bytes::Bytes;
use lru::LruCache;

type Key = ([u8; 16], u32);

#[derive(PartialEq)]
enum Source {
    Snapshot,
    MemberPack,
    Page(u8),
}

struct Entry {
    data: Bytes,
    digest: [u8; 32],
    total: u32,
    source: Source,
    charge: usize,
}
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
        self.entries.clear();
        self.used = 0;
    }
    pub fn pack(&mut self, id: [u8; 16], len: u64, digest: [u8; 32]) -> Result<Option<Bytes>> {
        let Some(e) = self.entries.get(&(id, 0)) else {
            return Ok(None);
        };
        if e.source != Source::Snapshot {
            return Ok(None);
        }
        ensure!(
            e.data.len() as u64 == len && e.digest == digest,
            "cached pack reference mismatch"
        );
        Ok(Some(e.data.clone()))
    }
    pub fn containing(&mut self, p: Page, probe: bool) -> Result<Option<Bytes>> {
        let Some(e) = self.entries.get(&(p.id, 0)) else {
            return Ok(None);
        };
        if !probe && e.source != Source::Snapshot {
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
        self.insert((id, 0), digest, n as u32, Source::Snapshot, data, n);
    }
    /// Verification read-back may seed subsequent membership intersections.
    /// The first snapshot reader must still open the published root itself.
    pub fn insert_members(&mut self, id: [u8; 16], digest: [u8; 32], data: Bytes) {
        let n = data.len();
        self.insert((id, 0), digest, n as u32, Source::MemberPack, data, n);
    }
    pub fn insert_page(&mut self, p: Page, data: Bytes, allocation: usize) {
        self.insert(
            (p.id, p.start),
            p.digest,
            p.total,
            Source::Page(p.level),
            data,
            allocation,
        );
    }
    fn insert(
        &mut self,
        key: Key,
        digest: [u8; 32],
        total: u32,
        source: Source,
        data: Bytes,
        allocation: usize,
    ) {
        // Charge a merged response in full for each retained slice. This
        // conservatively accounts for siblings even as they are evicted.
        let charge = allocation + std::mem::size_of::<(Key, Entry)>() + 64;
        if charge > self.budget {
            return;
        }
        if let Some(old) = self.entries.pop(&key) {
            self.used -= old.charge
        }
        while self.used > self.budget - charge {
            self.used -= self.entries.pop_lru().unwrap().1.charge;
        }
        self.entries.put(
            key,
            Entry {
                data,
                digest,
                total,
                source,
                charge,
            },
        );
        self.used += charge;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        cache.insert_page(p, data.clone(), data.len());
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
        cache.insert_page(q, data.clone(), 320);
        assert!(cache.page(p)?.is_none());
        assert_eq!(cache.page(q)?, Some(data));
        assert!(cache.used <= 512);
        cache.clear();
        cache.insert_pack(p.id, p.digest, Bytes::from(vec![0; 64]));
        assert!(cache.pack(p.id, 63, p.digest).is_err());
        assert!(cache.pack(p.id, 64, [4; 32]).is_err());
        Ok(())
    }
}
