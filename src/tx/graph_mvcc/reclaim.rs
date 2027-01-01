//! Physical reclamation requires an offline maintenance window. Live S3
//! reads, direct INSERTs and immutable handles do not all register pins.
//! Ordinary bookmark expiry never enters this code.
use super::super::backend::{DATA, PACK, PIN, VERSION, matches_key};
use super::*;
use std::collections::HashSet;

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
        let _guard = self.db.exclusive()?;
        ensure!(self.db.list(PIN)?.is_empty(), "active pin");
        self.barrier(|live| {
            let frozen = Gate::read(&self.db)?.0;
            ensure!(!frozen.active() && frozen.mode == self.mode, Conflict);
            let mut roots = Roots::default();
            roots.include(live);
            let mut candidates = HashSet::new();
            let mut cuts = HashSet::new();
            let mut base_found = frozen.base == 0;
            let inventory = self.db.observed_keys("tx-")?;
            let retired = inventory
                .iter()
                .filter(|k| k.starts_with("tx-ge-"))
                .cloned()
                .collect();
            let embedded =
                self.mode == Mode::Tombstones && inventory.iter().any(|k| k == capture::MARKER);
            let revisions: Vec<_> = inventory
                .iter()
                .filter(|key| {
                    key.starts_with(revisions::JOURNAL)
                        || embedded && revisions::embedded_path(key).is_some()
                })
                .collect();
            for batch in revisions.chunks(8) {
                for cut in batch
                    .par_iter()
                    .map(|id| self.retained_revision(id, &retired))
                    .collect::<Result<Vec<_>>>()?
                {
                    roots.include(cut);
                }
            }
            for name in inventory {
                if name.starts_with(super::super::graph_keys::SWEEP_PAGE) {
                    continue;
                }
                if matches_key(&name, DATA)
                    || matches_key(&name, VERSION)
                    || matches_key(&name, PACK)
                {
                    candidates.insert(name);
                } else if let Some(slot) = name.strip_prefix(delta::PREFIX) {
                    // Never remove insert, delete or idempotency receipts, or
                    // punch holes in the current epoch's slot sequence.
                    let tag = self.mode.slot_tag();
                    if slot.len() == 112 + tag.len()
                        && let Some(tail) = slot[64..].strip_prefix(tag)
                        && super::super::wire::raw::<16>(&tail[..32])? != frozen.epoch
                    {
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
            ensure!(base_found, "missing current graph base");
            self.check_retained(&cuts)?;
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
            ensure!(self.db.list(PIN)?.is_empty(), "active pin");
            ensure!(Gate::read(&self.db)?.0 == frozen, Conflict);
            let garbage: Vec<_> = candidates.into_iter().collect();
            self.db.sweep(&garbage)?;
            if let super::super::Medium::Disk(path) = &self.db.storage {
                std::fs::File::open(path)?.sync_all()?;
            }
            Ok((garbage.len(), None))
        })
    }
}
