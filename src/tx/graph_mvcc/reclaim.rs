//! Reclaim immutable objects unreachable from any live or retained graph.
//! A legacy store needs exclusive access. Epoch stores separate the initial
//! candidate inventory, reader grace period and physical deletion.
use super::super::backend::{DATA, PACK, PIN, VERSION, matches_key};
use super::*;
use bytes::Bytes;
use std::collections::HashSet;

/// Verified receipt lists for immutable slots. These are lookup hints only.
/// The authoritative list of slots and receipts is still observed under CAS.
#[derive(Default)]
pub(super) struct RotationHints(BTreeMap<Graph, (Slot, Bytes)>);

impl RotationHints {
    pub(super) fn observed(&self, g: Graph, slot: Slot) -> Option<Bytes> {
        self.0
            .get(&g)
            .filter(|(s, _)| *s == slot)
            .map(|(_, ids)| ids.clone())
    }
}

impl Mode {
    // Both the inventory prepass and deletion must distinguish graph edits
    // from insert receipts, shared payloads, directories and tombstones.
    fn inventory_slot(self, key: &str) -> Result<Option<(Graph, Slot)>> {
        let Some(suffix) = key.strip_prefix(delta::PREFIX) else {
            return Ok(None);
        };
        let tag = self.slot_tag();
        if suffix.len() != 112 + tag.len() || !suffix.is_ascii() {
            return Ok(None);
        }
        let Some(tail) = suffix[64..].strip_prefix(tag) else {
            return Ok(None);
        };
        let g = super::super::wire::raw(&suffix[..64])?;
        let epoch = super::super::wire::raw(&tail[..32])?;
        let ordinal = u64::from_str_radix(&tail[32..], 16)?;
        ensure!(ordinal > 0, "invalid graph slot");
        Ok(Some((g, Slot { epoch, ordinal })))
    }
}

#[derive(Default)]
struct Roots {
    tips: HashSet<(Graph, Slot)>,
    inserts: HashSet<delta::Key>,
}

impl Roots {
    fn include(&mut self, cut: Cut) {
        self.tips.extend(cut.tips);
        // An older R226INS2 overlay may reference a standalone RDF body.
        // A shared receipt's physical owner differs from its graph owner.
        for (k, live) in cut.inserts {
            if live {
                self.inserts.insert(if cut.shared.contains(&k) {
                    delta::Key(SHARED, k.1)
                } else {
                    k
                });
            }
        }
    }
}

impl GraphDatabase {
    /// Remove unreachable storage in a dedicated, **offline** graph store.
    /// The caller must stop every other client (including readers) and open
    /// a fresh handle. The gate and pin checks are additional safeguards:
    /// neither detects an already running unpinned S3 reader.
    pub fn reclaim_offline(&self) -> Result<usize> {
        ensure!(self.independent_deletes(), "unsupported reclamation layout");
        ensure!(
            !self.online_gc_enabled(),
            "use reclaim_online on an upgraded store"
        );
        let _guard = self.db.exclusive()?;
        ensure!(self.db.list(PIN)?.is_empty(), "active pin");
        self.offline_barrier(|live| {
            let frozen = Gate::read(&self.db)?.0;
            ensure!(!frozen.active() && frozen.mode == self.mode, Conflict);
            let garbage = self.unreachable(self.db.observed_keys("tx-")?, live, frozen)?;
            ensure!(self.db.list(PIN)?.is_empty(), "active pin");
            ensure!(Gate::read(&self.db)?.0 == frozen, Conflict);
            Ok((self.erase(&garbage)?, None))
        })
    }

    /// Rotate the publication epoch, wait for old readers and remove only
    /// unreachable objects inventoried before the rotation. Does not expire
    /// numbered snapshots. A failed pass may already have advanced HEAD.
    pub fn reclaim_online(&self) -> Result<usize> {
        ensure!(
            self.online_gc_enabled(),
            "run enable-online-gc offline before online reclamation"
        );
        // Validate the monotonic retention floor instead of leaving a
        // permanent pin if this collector crashes. New bookmarks after
        // the rotation derive from a marked root or a new object.
        let floor = self.oldest()?;
        let inventory = self.db.list("tx-")?;
        let (live, gate) = {
            let _ticket = self.ticket()?;
            let hints = self.rotation_hints(&inventory, self.writer_gate()?)?;
            self.rotate_for_gc(&hints)?
        };
        self.drain(gate.generation)?;
        // Finish any local cut publication already in flight at expiry.
        drop(self.local_guard()?);
        let _ticket = self.ticket()?;
        let garbage = self.unreachable(inventory, live, gate)?;
        // Concurrent ordinary updates can only build on the marked cut,
        // a retained handle, or a new object absent from the inventory.
        ensure!(
            Gate::read_raw(&self.db)?.0.generation == gate.generation && self.oldest()? == floor,
            Conflict
        );
        self.erase(&garbage)
    }

    // Use the existing deletion inventory to move independent tip GETs out
    // of the reader pause. A stale or incomplete inventory can only reduce
    // the hit rate. Keep just the observed IDs beyond the normal tip LRU.
    pub(super) fn rotation_hints(&self, inventory: &[String], gate: Gate) -> Result<RotationHints> {
        // A previous rotation may have left a paged base. inherited()
        // checks its exact immutable ID again inside the fence.
        self.inherited(gate.base)?;
        let mut latest = BTreeMap::<Graph, Slot>::new();
        for key in inventory {
            if let Some((g, slot)) = gate.mode.inventory_slot(key)?
                && slot.epoch == gate.epoch
            {
                let current = latest.entry(g).or_insert(slot);
                current.ordinal = current.ordinal.max(slot.ordinal);
            }
        }
        let mut hints = RotationHints::default();
        const RECEIPT_BUDGET: usize = 8 << 20;
        let mut remaining = RECEIPT_BUDGET;
        let mut keys = latest.into_iter();
        loop {
            let batch: Vec<_> = keys.by_ref().take(8).collect();
            if batch.is_empty() {
                break;
            }
            let records = batch
                .par_iter()
                .map(|&(g, slot)| self.tip_record(g, slot).map(|(_, ids)| ids))
                .collect::<Result<Vec<_>>>()?;
            for ((g, slot), ids) in batch.into_iter().zip(records) {
                // An IDs slice may retain the entire encoded graph head.
                // Bound the compact copies separately from the normal LRU.
                if ids.len() <= remaining {
                    remaining -= ids.len();
                    hints.0.insert(g, (slot, Bytes::copy_from_slice(&ids)));
                }
            }
        }
        Ok(hints)
    }

    fn erase(&self, garbage: &[String]) -> Result<usize> {
        self.db.sweep(garbage)?;
        if let super::super::Medium::Disk(path) = &self.db.storage {
            std::fs::File::open(path)?.sync_all()?;
        }

        Ok(garbage.len())
    }

    fn unreachable(&self, inventory: Vec<String>, live: Cut, frozen: Gate) -> Result<Vec<String>> {
        let end = self.latest_bookmark()?;
        let mut roots = Roots::default();
        roots.include(live);
        let mut candidates = HashSet::new();
        let mut cuts = HashSet::new();
        let mut base_found = frozen.base == 0;
        for name in inventory {
            if name.starts_with(super::super::graph_keys::SWEEP_PAGE) {
                continue;
            }
            if matches_key(&name, DATA) || matches_key(&name, VERSION) || matches_key(&name, PACK) {
                candidates.insert(name);
            } else if let Some((_, slot)) = self.mode.inventory_slot(&name)? {
                // Never remove receipts or punch holes in the current epoch.
                if slot.epoch != frozen.epoch {
                    candidates.insert(name);
                }
            } else if let Some(id) = name
                .strip_prefix(storage::CUT)
                .or_else(|| name.strip_prefix(storage::PAGE))
            {
                let id = u64::from_str_radix(&id[..16], 16)?;
                if id & storage::BASE_ID != 0 && id != frozen.base {
                    candidates.insert(name);
                } else if name.starts_with(storage::CUT) {
                    base_found |= id == frozen.base;
                    cuts.insert(id);
                }
            }
        }
        if self.online_gc_enabled() && frozen.active() {
            // The new base and any checkpoints that finished during
            // rotation were not necessarily in the candidate inventory.
            for name in self.db.list(storage::CUT)? {
                let id = u64::from_str_radix(&name[storage::CUT.len()..], 16)?;
                if id & storage::BASE_ID == 0 || id == frozen.base {
                    base_found |= id == frozen.base;
                    cuts.insert(id);
                }
            }
        }
        ensure!(base_found, "missing current graph base");
        self.check_retained(&cuts, end)?;
        let cuts: Vec<_> = cuts.into_iter().collect();
        // Load all surviving handles, including unnumbered snapshots
        // and bases written before internal IDs acquired a reserved bit.
        for batch in cuts.chunks(4) {
            for cut in batch
                .par_iter()
                .map(|&id| self.load_cut(id))
                .collect::<Result<Vec<_>>>()?
            {
                roots.include(cut);
            }
        }
        let tips: Vec<_> = roots.tips.into_iter().collect();
        for batch in tips.chunks(8) {
            let heads = batch
                .par_iter()
                .map(|&(g, s)| self.tip(g, s))
                .collect::<Result<Vec<_>>>()?;
            for (&(g, s), mut head) in batch.iter().zip(heads) {
                candidates.remove(&self.slot_key(g, s));
                head.tail.directory.protect(&mut candidates);
                // Graph history selects an immutable tip by cut. Each
                // retained tip is marked independently, including the
                // B+ receipt and history trees needed for later edits.
                head.oldest = head.version;
                let lease = Lease::branch(&self.db, View::branch(&head), false);
                super::super::history::mark(&lease.backend, &head, &mut candidates)?;
            }
        }
        if candidates.iter().any(|k| k.starts_with(DATA)) {
            let keys: Vec<_> = roots.inserts.into_iter().collect();
            for batch in keys.chunks(8) {
                let names = batch
                    .par_iter()
                    .map(|&k| -> Result<_> {
                        let bytes = record::load(&self.db, &self.mode.insert_path(k))?;
                        Ok(format!("{DATA}{}", hex::encode(&bytes[40..56])))
                    })
                    .collect::<Result<Vec<_>>>()?;
                for name in names {
                    candidates.remove(&name);
                }
            }
        }

        Ok(candidates.into_iter().collect())
    }
}
