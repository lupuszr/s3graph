//! Redundant, immutable copies of confirmed removal records. Neither publication
//! nor the contents of a snapshot depend on the existence of these packs.
use super::super::{backend::sha, manifest::Blob};
use super::*;
use bytes::{Buf, Bytes};
use delta::Key;

pub(super) const PREFIX: &str = "tx-gm-";
const MAGIC: &[u8; 8] = b"R226DLP1";
const WIDTH: usize = 16;
const MAX_RECORD: usize = 4096;
const LIMIT: usize = 40 + WIDTH * (36 + MAX_RECORD);
type Batch = Vec<(Graph, Bytes)>;

pub(super) struct Packs(Mutex<LruCache<Graph, Batch>>);
impl Default for Packs {
    fn default() -> Self {
        Self(Mutex::new(LruCache::new(32.try_into().unwrap())))
    }
}

impl Packs {
    pub(super) fn confirm(&self, db: &GraphDatabase, key: Key, body: Bytes) {
        if body.len() > MAX_RECORD {
            return;
        }
        let batch = {
            let mut pending = self.0.lock().unwrap();
            let batch = pending.get_or_insert_mut(key.0, Vec::new);
            batch.push((key.1, body));
            if batch.len() < WIDTH {
                return;
            }
            std::mem::take(batch)
        };
        let name = format!("{PREFIX}{}{}", hex::encode(key.0), hex::encode(batch[0].0));
        let mut data = MAGIC.to_vec();
        for (id, record) in batch {
            data.extend(id);
            data.extend((record.len() as u32).to_le_bytes());
            data.extend(record);
        }
        let data = storage::seal(&name, data);
        let blob = Blob {
            name,
            digest: sha(&data),
            bytes: data.len() as u64,
        };
        // A receipt is already durable. A failed optional PUT must not turn
        // that commit into an ambiguous result or trigger a second delete.
        let _ = db.db.upload(&blob, data);
    }
}

impl GraphDatabase {
    fn load_pack(&self, path: &str, anchor: Key) -> Result<usize> {
        let (raw, _) = self
            .db
            .read_physical(path, LIMIT)?
            .context("missing removal pack")?;
        let size = raw.len();
        let mut data = storage::open(path, raw, MAGIC)?;
        let mut entries = BTreeMap::new();
        for i in 0..WIDTH {
            ensure!(data.len() >= 36, "truncated removal pack");
            let mut id = [0; 32];
            data.copy_to_slice(&mut id);
            ensure!(i != 0 || id == anchor.1, "invalid removal anchor");
            let key = Key(anchor.0, id);
            let n = data.get_u32_le() as usize;
            ensure!(n <= MAX_RECORD && n <= data.len(), "invalid removal size");
            let record = storage::open(
                &tombstone::name(key, self.mode),
                data.split_to(n),
                tombstone::MAGIC,
            )?;
            ensure!(
                record.len() >= 32 && entries.insert(key, record).is_none(),
                "invalid removal entry"
            );
        }
        ensure!(data.is_empty(), "trailing removal bytes");
        for (key, body) in entries {
            // Charge only the individual record to the shared LRU. A single
            // surviving entry must not pin an entire pack after eviction.
            self.removes.remember(key, Bytes::copy_from_slice(&body));
        }
        Ok(size)
    }

    pub(super) fn prefetch_packs(&self, cut: &Cut, g: Graph) {
        let misses = cut
            .removes
            .range(Key(g, [0; 32])..=Key(g, [255; 32]))
            .filter(|&&k| self.removes.get(k).is_none())
            .take(WIDTH)
            .count();
        if misses < WIDTH {
            return;
        }
        let prefix = format!("{PREFIX}{}", hex::encode(g));
        let Ok(paths) = self.db.list(&prefix) else {
            return;
        };
        let mut candidates = paths.iter().filter_map(|path| {
            let mut id = [0; 32];
            hex::decode_to_slice(path.strip_prefix(&prefix)?, &mut id).ok()?;
            let key = Key(g, id);
            (cut.removes.contains(&key) && self.removes.get(key).is_none()).then_some((path, key))
        });
        // Bound speculative work below the existing 8 MiB receipt cache.
        // The authoritative loop still visits only the keys in this cut.
        let mut budget = 4usize << 20;
        while budget > 0 {
            let batch: Vec<_> = candidates.by_ref().take(WIDTH).collect();
            if batch.is_empty() {
                break;
            }
            let cost: usize = batch
                .par_iter()
                .map(|&(path, key)| self.load_pack(path, key).unwrap_or(LIMIT) + WIDTH * 256)
                .sum();
            budget = budget.saturating_sub(cost);
        }
    }
}
