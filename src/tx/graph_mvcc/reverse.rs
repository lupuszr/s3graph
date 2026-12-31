//! Reconstructible graph -> shared receipt index for R226GMS1. Both the
//! physical catalog and visibility rules are identical to unindexed readers.
use super::*;
use delta::{Key, PREFIX};
use std::{collections::BTreeSet, num::NonZeroUsize};

// No payload bytes or RDF terms. Eviction affects only the number of probes.
const OBSERVATIONS: usize = 8192;
const MAX_EDGES: usize = 32768;

#[derive(Default)]
pub(super) struct Reverse {
    known: Mutex<Witnesses>,
    postings: Mutex<Postings>,
}

// A name is a positive witness only. Entries are never used as negative
// answers. Slot, insert and removal names are all create-only, including
// across a restore. The database never sweeps these namespaces.
struct Witnesses {
    serial: u64,
    keys: LruCache<Box<str>, u64>,
}

impl Default for Witnesses {
    fn default() -> Self {
        Self {
            serial: 0,
            keys: LruCache::new(NonZeroUsize::new(OBSERVATIONS).unwrap()),
        }
    }
}

impl Witnesses {
    fn remember(&mut self, key: &str) {
        if self.keys.get(key).is_none() {
            self.serial = self.serial.checked_add(1).expect("key witness overflow");
            self.keys.put(key.into(), self.serial);
        }
    }

    fn known_at(&self, start: u64, key: &str) -> bool {
        self.keys.peek(key).is_some_and(|&s| s <= start)
    }
}

// Only complete, verified receipts enter this map. A published ID never
// changes owners. Cuts independently decide whether an alias is live.
#[derive(Default)]
struct Postings {
    receipts: BTreeSet<Graph>,
    by_owner: BTreeSet<Key>,
}

impl Postings {
    fn add(&mut self, id: Graph, graphs: &[Graph], budget: usize) {
        // Index whole catalogs or none. Uncached receipts are still checked.
        if self.by_owner.len() + graphs.len() <= budget && self.receipts.insert(id) {
            self.by_owner.extend(graphs.iter().map(|&g| Key(g, id)));
        }
    }

    fn select(&self, owner: Graph, ids: &[Graph], cut: &mut Cut) -> Vec<Graph> {
        let range = Key(owner, [0; 32])..=Key(owner, [255; 32]);
        for &Key(_, id) in self.by_owner.range(range) {
            // A concurrent reader can have indexed a newer observation.
            if ids.binary_search(&id).is_ok() {
                cut.alias(owner, id);
            }
        }
        ids.iter()
            .filter(|id| !self.receipts.contains(*id))
            .copied()
            .collect()
    }
}

impl Reverse {
    pub(super) fn remember(&self, name: &str) {
        self.known.lock().unwrap().remember(name);
    }

    pub(super) fn observe(&self, names: &[String]) {
        let mut known = self.known.lock().unwrap();
        for name in names {
            known.remember(name);
        }
    }

    fn probe(&self, db: &Backend, g: Graph) -> Result<(Vec<String>, Vec<String>)> {
        let prefix = |g| format!("{PREFIX}{}", hex::encode(g));
        let (local, shared) = rayon::join(
            || db.observed_keys(&prefix(g)),
            || db.observed_keys(&prefix(SHARED)),
        );
        Ok((local?, shared?))
    }

    fn coherent(&self, db: &Backend, g: Graph) -> Result<(Vec<String>, Vec<String>)> {
        // A parallel pair can straddle an external commit. If every key
        // existed before BOTH probes began, completeness and append-only
        // publication prove that this pair existed at their common start.
        let start = self.known.lock().unwrap().serial;
        let (mut local, mut shared) = self.probe(db, g)?;
        shared.sort_unstable();
        let warm = {
            let known = self.known.lock().unwrap();
            local
                .iter()
                .chain(&shared)
                .all(|k| known.known_at(start, k))
        };
        if !warm {
            // A cold/missed positive needs a stable observation across the
            // boundary between two complete rounds, in either arrival order.
            let (mut a, mut b) = self.probe(db, g)?;
            local.sort_unstable();
            a.sort_unstable();
            b.sort_unstable();
            ensure!(a == local && b == shared, Conflict);
            self.observe(&local);
            self.observe(&shared);
        }
        Ok((local, shared))
    }

    pub(super) fn scoped(
        &self,
        db: &GraphDatabase,
        owner: Graph,
        cut: &mut Cut,
    ) -> Result<Vec<String>> {
        let (local, shared) = self.coherent(&db.db, owner)?;
        let ids = shared
            .iter()
            .map(|name| {
                let Key(g, id) = Key::parse(name)?;
                ensure!(g == SHARED, "bad shared receipt");
                Ok(id)
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            ids.windows(2).all(|w| w[0] < w[1]),
            "duplicate shared receipt"
        );
        let missing = self.postings.lock().unwrap().select(owner, &ids, cut);
        // Only open new catalogs. Keep no lock during I/O and use the
        // returned owners even if the index has reached its cache budget.
        for chunk in missing.chunks(8) {
            let catalogs = chunk
                .par_iter()
                .map(|&id| db.shared_scope(id))
                .collect::<Result<Vec<_>>>()?;
            let mut p = self.postings.lock().unwrap();
            for (&id, owners) in chunk.iter().zip(catalogs) {
                if owners.binary_search(&owner).is_ok() {
                    cut.alias(owner, id);
                }
                p.add(id, &owners, MAX_EDGES);
            }
        }
        Ok(local)
    }
}

impl Cut {
    pub(super) fn alias(&mut self, owner: Graph, id: Graph) {
        let k = Key(owner, id);
        if *self.inserts.entry(k).or_insert(true) {
            self.shared.insert(k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_confirm_a_key_seen_after_the_probes_started() {
        let mut keys = Witnesses {
            serial: 0,
            keys: LruCache::new(NonZeroUsize::new(2).unwrap()),
        };
        keys.remember("old");
        let start = keys.serial;
        keys.remember("concurrent");
        assert!(keys.known_at(start, "old"));
        assert!(!keys.known_at(start, "concurrent"));
        keys.remember("third");
        assert!(!keys.known_at(start, "old"));
        keys.remember("old");
        assert!(!keys.known_at(start, "old"));
    }

    #[test]
    fn only_complete_postings_in_the_observed_generation_are_visible() {
        let mut p = Postings::default();
        let a = graph("urn:a");
        let b = graph("urn:b");
        let c = graph("urn:c");
        let ids = [[1; 32], [2; 32], [3; 32]];
        p.add(ids[0], &[a, b], 4);
        p.add(ids[1], &[a, c], 4);
        p.add(ids[2], &[a, b], 4);
        assert_eq!(p.by_owner.len(), 4);
        let mut older = Cut::default();
        assert!(p.select(a, &ids[..1], &mut older).is_empty());
        assert_eq!(older.shared, BTreeSet::from([Key(a, ids[0])]));
        let mut latest = Cut::default();
        latest.inserts.insert(Key(a, ids[0]), false);
        assert_eq!(p.select(a, &ids, &mut latest), [ids[2]]);
        assert_eq!(latest.shared, BTreeSet::from([Key(a, ids[1])]));
        assert_eq!(p.select(b, &ids, &mut latest), [ids[2]]);
        assert_eq!(latest.shared.len(), 2);
    }
}
