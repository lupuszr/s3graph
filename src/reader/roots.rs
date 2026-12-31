//! An LRU for the immutable part of a parsed R226DIC1 root. The caller
//! obtains the authenticated page first, even when the parsed root is hot.
use crate::dict::DictionaryData;
use crate::format::Pin;
use lru::LruCache;
use std::sync::{Arc, Mutex};

struct Entry {
    graph: Box<str>,
    lo: u64,
    hi: u64,
    len: usize,
    data: Arc<DictionaryData>,
    bytes: usize,
}
struct State {
    entries: LruCache<[u8; 32], Entry>,
    used: usize,
    hits: u64,
}

pub(crate) struct SharedRoots {
    limit: usize,
    state: Mutex<State>,
}

impl SharedRoots {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            state: Mutex::new(State {
                entries: LruCache::unbounded(),
                used: 0,
                hits: 0,
            }),
        }
    }
    pub(crate) fn clear(&self) {
        let mut state = self.state.lock().unwrap();
        state.entries.clear();
        state.used = 0;
    }
    pub(crate) fn metrics(&self) -> (usize, u64) {
        let state = self.state.lock().unwrap();
        (state.used, state.hits)
    }
    pub(super) fn get(
        &self,
        pin: &Pin,
        graph: &str,
        lo: u64,
        len: usize,
    ) -> Option<Arc<DictionaryData>> {
        let mut state = self.state.lock().unwrap();
        let entry = state.entries.get(&pin.3)?;
        // All context passed to Dict::parse must still agree.
        if entry.lo != lo || entry.hi != pin.0 || entry.len != len || entry.graph.as_ref() != graph
        {
            return None;
        }
        let data = entry.data.clone();
        state.hits += 1;
        Some(data)
    }
    pub(super) fn insert(
        &self,
        pin: &Pin,
        graph: &str,
        lo: u64,
        len: usize,
        data: &Arc<DictionaryData>,
    ) {
        let bytes = size_of::<Entry>()
            + size_of::<DictionaryData>()
            + 128
            + graph.len()
            + data.frames.allocated()
            + data.pages.capacity() * size_of::<Pin>()
            + (data.prefixes.capacity() + data.keys.capacity()) * size_of::<Vec<u8>>()
            + data
                .prefixes
                .iter()
                .chain(&data.keys)
                .map(Vec::capacity)
                .sum::<usize>();
        if bytes > self.limit {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.entries.contains(&pin.3) {
            return;
        }
        while state.used > self.limit - bytes {
            state.used -= state.entries.pop_lru().unwrap().1.bytes;
        }
        state.entries.put(
            pin.3,
            Entry {
                graph: graph.into(),
                lo,
                hi: pin.0,
                len,
                data: data.clone(),
                bytes,
            },
        );
        state.used += bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict::Dict;

    #[test]
    fn hits_require_matching_bounds_and_keep_lookups_local() {
        let p = Pin(100, 5, 0, [1; 32]);
        let data = Arc::new(DictionaryData {
            flags: 0,
            frame_terms: 64,
            n: 1,
            prefixes: vec![],
            keys: vec![b"<urn:a>".to_vec()],
            pages: vec![p.clone()],
            sparse_at: 1,
            frames: Default::default(),
        });
        let roots = SharedRoots::new(4096);
        roots.insert(&p, "urn:g", 80, 5, &data);
        assert!(roots.get(&p, "urn:h", 80, 5).is_none());
        assert!(roots.get(&p, "urn:g", 81, 5).is_none());
        assert!(roots.get(&p, "urn:g", 80, 6).is_none());
        let shifted = Pin(101, 5, 0, p.3);
        assert!(roots.get(&shifted, "urn:g", 80, 5).is_none());
        let mut d = Dict::shared(roots.get(&p, "urn:g", 80, 5).unwrap());
        assert!(Arc::ptr_eq(&d.data, &data));
        d.lookups.set(7);
        d.keys.clear();
        let other = Dict::shared(roots.get(&p, "urn:g", 80, 5).unwrap());
        assert_eq!(other.lookups.get(), 0);
        assert_eq!(other.keys.len(), 1);
        let size = roots.metrics().0;
        let single = SharedRoots::new(size);
        single.insert(&p, "urn:g", 80, 5, &data);
        single.insert(&Pin(100, 5, 0, [2; 32]), "urn:g", 80, 5, &data);
        assert!(single.get(&p, "urn:g", 80, 5).is_none());
        assert_eq!(single.metrics().0, size);
        single.clear();
        assert_eq!(single.metrics().0, 0);
    }
}
