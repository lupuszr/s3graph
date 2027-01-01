//! Optional create-only per-graph insert directory. A staged receipt becomes
//! visible when its ID wins a gap-free ordinal. No global counter or lease.
use super::*;
use delta::Key;
use std::num::NonZeroUsize;

pub(super) const STAGED: &str = "tx-ga-";
const MAGIC: &[u8; 8] = b"R226GDI1";

impl Mode {
    pub(super) fn insert_tag(self) -> &'static str {
        if self.split() { "a0" } else { "" }
    }
    pub(super) fn insert_path(self, key: Key) -> String {
        if self.indexed() {
            format!("{STAGED}{}{}", hex::encode(key.0), hex::encode(key.1))
        } else if self.split() {
            format!(
                "{}{}a0{}",
                delta::PREFIX,
                hex::encode(key.0),
                hex::encode(key.1)
            )
        } else {
            key.name()
        }
    }
    fn posting(self, g: Graph, n: u64) -> String {
        format!(
            "{}{}{}{:016x}",
            delta::PREFIX,
            hex::encode(g),
            self.insert_tag(),
            n
        )
    }
}

// These are hints for known immutable prefixes, never proofs of freshness.
// A missing cache entry can only increase probing, not change visibility.
pub(super) struct Directory(Mutex<Hints>);
struct Hints {
    last: LruCache<Graph, u64>,
    pages: LruCache<(Graph, u64), Graph>,
}
impl Default for Directory {
    fn default() -> Self {
        Self(Mutex::new(Hints {
            last: LruCache::new(NonZeroUsize::new(1024).unwrap()),
            pages: LruCache::new(NonZeroUsize::new(16384).unwrap()),
        }))
    }
}
impl Directory {
    pub(super) fn last(&self, g: Graph) -> u64 {
        self.0.lock().unwrap().last.get(&g).copied().unwrap_or(0)
    }
    fn remember(&self, g: Graph, n: u64, id: Graph) {
        let mut h = self.0.lock().unwrap();
        h.pages.put((g, n), id);
        let hi = h.last.get_or_insert_mut(g, || 0);
        *hi = (*hi).max(n);
    }
}

impl GraphDatabase {
    fn posting(&self, g: Graph, n: u64) -> Result<Option<Graph>> {
        if let Some(&id) = self.directory.0.lock().unwrap().pages.get(&(g, n)) {
            return Ok(Some(id));
        }
        let name = self.mode.posting(g, n);
        let Some((bytes, _)) = self.db.read_physical(&name, 72)? else {
            return Ok(None);
        };
        let data = storage::open(&name, bytes, MAGIC)?;
        let id = data.as_ref().try_into()?;
        self.directory.remember(g, n, id);
        Ok(Some(id))
    }

    pub(super) fn index_insert(
        &self,
        key: Key,
        existing: bool,
        before: u64,
    ) -> Result<(bool, u32)> {
        // Sample 'before' before staging the payload. A peer replay may
        // have published it while our receipt PUT was still in flight.
        let mut n = if existing { 0 } else { before };
        let mut conflicts = 0;
        loop {
            n = n.checked_add(1).context("insert ordinal overflow")?;
            // A cold writer can start behind a long existing directory. After
            // the first collision read through that prefix instead of spending
            // the contention budget on already occupied immutable positions.
            if (existing || conflicts != 0 || n <= self.directory.last(key.0))
                && let Some(id) = self.posting(key.0, n)?
            {
                if id == key.1 {
                    return Ok((true, conflicts));
                }
                continue;
            }
            let name = self.mode.posting(key.0, n);
            let mut raw = MAGIC.to_vec();
            raw.extend(key.1);
            let put = self.put_verified(&name, storage::seal(&name, raw));
            if matches!(put, Ok(true)) {
                self.directory.remember(key.0, n, key.1);
                return Ok((false, conflicts));
            }
            // A missing acknowledgement cannot cause a second append.
            let Some(winner) = self.posting(key.0, n)? else {
                put?;
                anyhow::bail!("missing winning directory record")
            };
            if winner == key.1 {
                return Ok((true, conflicts));
            }
            conflicts += 1;
            ensure!(conflicts < 128, Conflict);
        }
    }

    pub(super) fn add_directory(&self, g: Graph, last: u64, cut: &mut Cut) -> Result<()> {
        let mut first = 0;
        while first < last {
            let end = first.saturating_add(16).min(last);
            let read = |n| {
                self.posting(g, n)?
                    .context("missing insert directory entry")
            };
            let ids = if self.db.remote() && first + 1 < end {
                (first + 1..=end)
                    .into_par_iter()
                    .map(read)
                    .collect::<Result<Vec<_>>>()?
            } else {
                (first + 1..=end).map(read).collect::<Result<Vec<_>>>()?
            };
            for id in ids {
                cut.inserts.entry(Key(g, id)).or_insert(true);
            }
            first = end;
        }
        Ok(())
    }

    pub(super) fn indexed_cut(&self, gate: Gate, g: Graph) -> Result<Cut> {
        let base = self.inherited(gate.base)?;
        let mut cut = Self::graph_base(&base, g, false);
        let mut ordinal = self.cached_slot(g, gate);
        let mut last = self.directory.last(g);
        // Both prefixes were known before these probes. Two absent successors
        // prove that this pair of bounds coexisted at the start of the round.
        // Never combine an old tip with a later, independently observed add.
        for _ in 0..64 {
            let next = Slot {
                epoch: gate.epoch,
                ordinal: ordinal.checked_add(1).context("slot overflow")?,
            };
            let next_id = last.checked_add(1).context("insert ordinal overflow")?;
            let (tip, insert) = rayon::join(|| self.try_tip(g, next), || self.posting(g, next_id));
            let tip = tip?.is_some();
            let insert = insert?.is_some();
            if !tip && !insert {
                if ordinal != 0 {
                    cut.insert(
                        g,
                        Slot {
                            epoch: gate.epoch,
                            ordinal,
                        },
                    );
                }
                self.add_directory(g, last, &mut cut)?;
                return self.resolve_tips(gate, cut, None);
            }
            // Skip ahead over long immutable prefixes on a cold server.
            let (tips, ids) = rayon::join(
                || {
                    if tip {
                        advance(next.ordinal, |n| {
                            Ok(self
                                .try_tip(
                                    g,
                                    Slot {
                                        epoch: gate.epoch,
                                        ordinal: n,
                                    },
                                )?
                                .is_some())
                        })
                    } else {
                        Ok(ordinal)
                    }
                },
                || {
                    if insert {
                        advance(next_id, |n| Ok(self.posting(g, n)?.is_some()))
                    } else {
                        Ok(last)
                    }
                },
            );
            ordinal = tips?;
            last = ids?;
        }
        Err(Conflict.into())
    }
}

fn advance(mut low: u64, mut present: impl FnMut(u64) -> Result<bool>) -> Result<u64> {
    let mut step = 1;
    let mut high = loop {
        let candidate = low.checked_add(step).context("directory overflow")?;
        if !present(candidate)? {
            break candidate;
        }
        low = candidate;
        step = step.checked_mul(2).context("directory overflow")?;
    };
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if present(mid)? { low = mid } else { high = mid }
    }
    Ok(low)
}
