//! The gate and optional routing pages are mutable. A graph has its own create-only slot
//! sequence within an epoch. Cuts reference immutable slots, never live keys.
use super::*;
use crate::format::take;
use bytes::Bytes;
use sha2::{Digest, Sha256};

const SLOT: &str = "tx-gv-";
pub(super) const BASE_ID: u64 = 1 << 63;
pub(super) const CUT: &str = "tx-gc-";
pub(super) const PAGE: &str = "tx-gp-";
const PAGE_BYTES: usize = 4 << 20;
const MAX_CUT: usize = 64 << 20;
pub(super) type Epoch = [u8; 16];
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Slot {
    pub epoch: Epoch,
    pub ordinal: u64,
}
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(super) struct Cut {
    pub tips: BTreeMap<Graph, Slot>,
    // True while the insertion is an overlay. Once materialized the entry
    // prevents a retained receipt from resurrecting deleted RDF.
    pub inserts: BTreeMap<delta::Key, bool>,
    // Active rows whose bytes belong to a shared INSERT receipt.
    pub shared: std::collections::BTreeSet<delta::Key>,
    pub ignored: std::collections::BTreeSet<delta::Key>,
    pub removes: std::collections::BTreeSet<delta::Key>,
}
impl std::ops::Deref for Cut {
    type Target = BTreeMap<Graph, Slot>;
    fn deref(&self) -> &Self::Target {
        &self.tips
    }
}
impl std::ops::DerefMut for Cut {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tips
    }
}
impl Slot {
    pub fn next(self, epoch: Epoch) -> Result<Self> {
        Ok(Self {
            epoch,
            ordinal: if self.epoch == epoch {
                self.ordinal.checked_add(1).context("graph slot overflow")?
            } else {
                1
            },
        })
    }
}

pub(super) fn seal(key: &str, mut bytes: Vec<u8>) -> Bytes {
    let digest = Sha256::new()
        .chain_update(key)
        .chain_update(&bytes)
        .finalize();
    bytes.extend(digest);
    bytes.into()
}
pub(super) fn open(key: &str, bytes: Bytes, magic: &[u8; 8]) -> Result<Bytes> {
    ensure!(
        bytes.len() >= 40 && bytes.starts_with(magic),
        "unexpected graph record format"
    );
    let end = bytes.len() - 32;
    ensure!(
        Sha256::new()
            .chain_update(key)
            .chain_update(&bytes[..end])
            .finalize()[..]
            == bytes[end..],
        "graph record checksum mismatch"
    );
    Ok(bytes.slice(8..end))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Inserts,
    Local,
    Tombstones,
    Shared,
    Routed,
    Split,
    Indexed,
    SplitIndexed,
}
impl Mode {
    pub(super) fn shared(self) -> bool {
        matches!(self, Self::Shared | Self::Routed)
    }
    pub(super) fn split(self) -> bool {
        matches!(self, Self::Split | Self::SplitIndexed)
    }
    pub(super) fn indexed(self) -> bool {
        matches!(self, Self::Indexed | Self::SplitIndexed)
    }
    pub(super) fn slot_tag(self) -> &'static str {
        if self.split() { "a1" } else { "" }
    }
    fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::Inserts => b"R226GAD1",
            Self::Local => b"R226GAL1",
            Self::Shared => b"R226GMS1",
            Self::Routed => b"R226GMR1",
            Self::Tombstones => b"R226GTR1",
            Self::Split => b"R226GTS1",
            Self::Indexed => b"R226GTI1",
            Self::SplitIndexed => b"R226GTB1",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Gate {
    pub generation: u64,
    pub epoch: Epoch,
    pub base: u64,
    pub lock: Epoch,
    pub renewable: bool,
    pub mode: Mode,
}
impl Gate {
    pub fn new(base: u64, mode: Mode) -> Self {
        Self {
            mode,
            generation: 0,
            epoch: rand::random(),
            base,
            lock: [0; 16],
            renewable: false,
        }
    }
    pub fn active(self) -> bool {
        self.lock == [0; 16]
    }
    pub fn bytes(self) -> Bytes {
        let mut b = self.mode.magic().to_vec();
        b.extend(self.epoch);
        b.extend(self.base.to_le_bytes());
        b.extend(self.lock);
        if self.generation != 0 {
            b.extend(b"R226GCE1");
            b.extend(self.generation.to_le_bytes());
        }
        if self.renewable {
            b.extend(b"R226LSE1");
        }
        seal(HEAD, b)
    }
    pub fn read_raw(db: &Backend) -> Result<(Self, String)> {
        let (raw, tag) = db
            .read(HEAD, head_log::MAX_HEAD)?
            .context("missing graph epoch")?;
        let mode = [
            Mode::Inserts,
            Mode::Local,
            Mode::Shared,
            Mode::Routed,
            Mode::Tombstones,
            Mode::Split,
            Mode::Indexed,
            Mode::SplitIndexed,
        ]
        .into_iter()
        .find(|m| raw.starts_with(m.magic()))
        .context("unsupported graph HEAD. For a legacy catalog copy immutable dependencies to a fresh destination and use --graph-seed with the original 96-byte HEAD")?;
        let data = open(HEAD, raw, mode.magic())?;
        let mut b = &data[..];
        let gate = Self {
            mode,
            epoch: take(&mut b)?,
            base: u64::from_le_bytes(take(&mut b)?),
            lock: take(&mut b)?,
            generation: if let Some(rest) = b.strip_prefix(b"R226GCE1") {
                b = rest;
                let n = u64::from_le_bytes(take(&mut b)?);
                ensure!(n > 0, "invalid GC generation");
                n
            } else {
                0
            },
            renewable: b == b"R226LSE1",
        };
        ensure!(
            b.is_empty() || (gate.renewable && !gate.active()),
            "bad graph gate"
        );
        Ok((gate, tag))
    }
}

// Cost is per immutable graph head. The bound covers cached entries,
// not live snapshots, request buffers or other caches in the database.
pub(super) struct TipCache {
    entries: LruCache<Graph, ((Slot, Head), Bytes)>,
    pub(super) used: usize,
    budget: usize,
}
impl TipCache {
    pub fn new(budget: usize) -> Self {
        Self {
            entries: LruCache::unbounded(),
            used: 0,
            budget,
        }
    }
    #[cfg(test)]
    pub fn get(&mut self, g: &Graph) -> Option<&(Slot, Head)> {
        self.entries.get(g).map(|(tip, _)| tip)
    }
    fn charge(h: &Head, ids: &Bytes) -> usize {
        size_of::<Head>() + 512 + h.tail.graph_cache_charge() + ids.len()
    }
    #[cfg(test)]
    pub fn put(&mut self, g: Graph, entry: (Slot, Head)) {
        self.remember(g, entry, Bytes::new());
    }
    fn remember(&mut self, g: Graph, entry: (Slot, Head), ids: Bytes) {
        if let Some(((_, previous), keys)) = self.entries.pop(&g) {
            self.used -= Self::charge(&previous, &keys);
        }
        let cost = Self::charge(&entry.1, &ids);
        if cost > self.budget {
            return;
        }
        while self.used > self.budget - cost {
            let (_, ((_, old), keys)) = self.entries.pop_lru().expect("charged head");
            self.used -= Self::charge(&old, &keys);
        }
        self.used += cost;
        self.entries.put(g, (entry, ids));
    }
}
impl GraphDatabase {
    // All the independently published keys share one prefix. A complete
    // S3 page is a single observation. observed_keys checks two entire
    // passes for pagination or readdir before we resolve any payloads.
    fn delta_keys(&self) -> Result<Vec<String>> {
        if self.fast_discovery {
            self.db.observed_keys(delta::PREFIX)
        } else {
            self.db.list(delta::PREFIX)
        }
    }

    pub(super) fn list(&self, gate: Gate, graph: Option<Graph>) -> Result<Cut> {
        self.list_with_hints(gate, graph, None)
    }

    pub(super) fn list_with_hints(
        &self,
        gate: Gate,
        graph: Option<Graph>,
        hints: Option<&reclaim::RotationHints>,
    ) -> Result<Cut> {
        let inherited = self.inherited(gate.base)?;
        match gate.mode {
            mode if mode != Mode::Inserts => self.local_cut(gate, graph, &inherited, false, hints),
            _ => {
                ensure!(graph.is_none());
                let mut cut = (*inherited).clone();
                for name in self.delta_keys()? {
                    cut.inserts.entry(delta::Key::parse(&name)?).or_insert(true);
                }
                Ok(cut)
            }
        }
    }
    // Local slots share a LIST with independent inserts. A slot consumes
    // just the receipts it observed, never a lexical high-water mark.
    pub(super) fn deletion_cut(&self, gate: Gate, g: Graph) -> Result<Cut> {
        if self.mode.indexed() {
            self.indexed_cut(gate, g)
        } else if self.mode.split() {
            self.local_cut(
                gate,
                Some(g),
                self.inherited(gate.base)?.as_ref(),
                true,
                None,
            )
        } else {
            self.list(gate, Some(g))
        }
    }
    pub(super) fn graph_base(inherited: &Cut, g: Graph, removals: bool) -> Cut {
        let mut c = Cut::default();
        if let Some(&s) = inherited.get(&SEED) {
            c.insert(SEED, s);
        }
        if let Some(&s) = inherited.get(&g) {
            c.insert(g, s);
        }
        let range = delta::Key(g, [0; 32])..=delta::Key(g, [255; 32]);
        if removals {
            c.ignored
                .extend(inherited.ignored.range(range.clone()).copied());
            c.removes
                .extend(inherited.removes.range(range.clone()).copied());
        }
        c.shared
            .extend(inherited.shared.range(range.clone()).copied());
        c.inserts
            .extend(inherited.inserts.range(range).map(|(&k, &v)| (k, v)));
        c
    }

    fn local_cut(
        &self,
        gate: Gate,
        only: Option<Graph>,
        inherited: &Cut,
        delete: bool,
        hints: Option<&reclaim::RotationHints>,
    ) -> Result<Cut> {
        let mut cut = only.map_or_else(
            || inherited.clone(),
            |g| Self::graph_base(inherited, g, !delete),
        );
        if let (Some(g), Some(routes)) = (only, &self.routes) {
            routes.discover(self, gate, g, &mut cut)?;
            return self.resolve_tips(gate, cut, hints);
        }
        // A shared insert is a single object. Observe its key in the same
        // listing as graph-local slots to avoid tearing an atomic publication.
        let names = if let (Some(g), Some(index)) = (only, &self.reverse) {
            index.scoped(self, g, &mut cut)?
        } else if let Some(g) = only
            && !self.mode.shared()
        {
            self.db.observed_keys(&format!(
                "{}{}{}",
                delta::PREFIX,
                hex::encode(g),
                if delete { "a" } else { "" }
            ))?
        } else {
            let names = self.delta_keys()?;
            if let Some(index) = &self.reverse {
                index.observe(&names);
            }
            names
        };
        let mut directories = BTreeMap::<Graph, (u64, u64)>::new();
        for name in names {
            let suffix = &name[delta::PREFIX.len()..];
            ensure!(suffix.len() >= 64 && suffix.is_ascii(), "bad delta key");
            let (raw_graph, tail) = suffix.split_at(64);
            let g = super::super::wire::raw::<32>(raw_graph)?;
            if self.mode.shared() && g == SHARED {
                let id = super::super::wire::raw::<32>(tail)?;
                for &owner in self.shared_scope(id)?.iter() {
                    if only.is_some_and(|selected| selected != owner) {
                        continue;
                    }
                    cut.alias(owner, id);
                }
                continue;
            }
            if only.is_some_and(|selected| selected != g) {
                continue;
            }
            let (tag, tail) = if self.mode.split() {
                ensure!(tail.len() >= 2, "short delta key");
                tail.split_at(2)
            } else {
                ("", tail)
            };
            if self.independent_deletes() && (tag == "d0" || (tag.is_empty() && tail.len() == 66)) {
                let id = if tag.is_empty() {
                    tail.strip_suffix("01").context("unknown delta kind")?
                } else {
                    tail
                };
                let key = delta::Key(g, super::super::wire::raw::<32>(id)?);
                if !cut.ignored.contains(&key) {
                    cut.removes.insert(key);
                }
                continue;
            }
            if self.mode.indexed() && tail.len() == 16 {
                ensure!(tag == self.mode.insert_tag(), "invalid index tag");
                let n = u64::from_str_radix(tail, 16)?;
                let (last, count) = directories.entry(g).or_default();
                *last = (*last).max(n);
                *count += 1;
                continue;
            }
            if !self.mode.indexed() && tail.len() == 64 {
                ensure!(tag == self.mode.insert_tag(), "invalid insert tag");
                cut.inserts
                    .entry(delta::Key(g, super::super::wire::raw::<32>(tail)?))
                    .or_insert(true);
                continue;
            }
            ensure!(tag == self.mode.slot_tag(), "invalid slot tag");
            let row = super::super::wire::raw::<24>(tail)?;
            if row[..16] != gate.epoch {
                continue;
            }
            let ordinal = u64::from_be_bytes(row[16..].try_into()?);
            ensure!(ordinal > 0, "invalid graph slot");
            let slot = cut.entry(g).or_default();
            if slot.epoch != gate.epoch || slot.ordinal < ordinal {
                *slot = Slot {
                    epoch: gate.epoch,
                    ordinal,
                };
            }
        }
        for (g, (last, count)) in directories {
            ensure!(last == count, "noncontiguous insert directory");
            self.add_directory(g, last, &mut cut)?;
        }
        self.resolve_tips(gate, cut, hints)
    }

    pub(super) fn resolve_tips(
        &self,
        gate: Gate,
        mut cut: Cut,
        hints: Option<&reclaim::RotationHints>,
    ) -> Result<Cut> {
        for (&g, &slot) in &cut.tips {
            if slot.epoch != gate.epoch {
                continue;
            }
            let ids = match hints.and_then(|h| h.observed(g, slot)) {
                Some(ids) => ids,
                None => self.tip_record(g, slot)?.1,
            };
            for id in ids.chunks_exact(32) {
                // LIST can straddle a concurrent addition on another page.
                // An observed ID is necessarily present before publication.
                let k = delta::Key(g, id.try_into()?);
                cut.inserts.insert(k, false);
                cut.shared.remove(&k);
            }
        }
        Ok(cut)
    }
    pub(super) fn inherited(&self, id: u64) -> Result<Arc<Cut>> {
        if let Some((_, c)) = self.base.lock().unwrap().as_ref().filter(|(v, _)| *v == id) {
            return Ok(c.clone());
        }
        let cut = Arc::new(if id == 0 {
            Cut::default()
        } else {
            self.load_cut(id)?
        });
        *self.base.lock().unwrap() = Some((id, cut.clone()));
        Ok(cut)
    }
    pub(super) fn load_cut(&self, id: u64) -> Result<Cut> {
        let key = format!("{CUT}{id:016x}");
        let (bytes, _) = self
            .db
            .read(&key, MAX_CUT)?
            .ok_or(super::super::HistoryError::NotFound)?;
        let mut cut = Cut::default();
        if bytes.starts_with(b"R226CUX1") {
            let directory = open(&key, bytes, b"R226CUX1")?;
            ensure!(
                !directory.is_empty() && directory.len() % 32 == 0,
                "invalid cut directory"
            );
            for (i, digest) in directory.chunks_exact(32).enumerate() {
                let name = format!("{PAGE}{id:016x}{i:08x}");
                let (page, _) = self
                    .db
                    .read(&name, PAGE_BYTES)?
                    .context("missing cut page")?;
                ensure!(
                    Sha256::digest(&page)[..] == *digest,
                    "cut page digest mismatch"
                );
                self.decode_page(&mut cut, open(&name, page, b"R226CUP1")?)?;
            }
        } else {
            self.decode_page(&mut cut, open(&key, bytes, b"R226CUD1")?)?;
        }
        Ok(cut)
    }
    fn decode_page(&self, cut: &mut Cut, data: Bytes) -> Result<()> {
        let mut b = &data[..];
        let count = u32::from_le_bytes(take(&mut b)?) as usize;
        ensure!(count <= b.len() / 56);
        for _ in 0..count {
            let graph = take(&mut b)?;
            let slot = Slot {
                epoch: take(&mut b)?,
                ordinal: u64::from_le_bytes(take(&mut b)?),
            };
            ensure!(
                slot.ordinal > 0 && cut.insert(graph, slot).is_none(),
                "invalid graph vector"
            );
        }
        while !b.is_empty() {
            let k = delta::Key(take(&mut b)?, take(&mut b)?);
            let [active] = take(&mut b)?;
            if active == 4 && self.mode.shared() {
                ensure!(
                    cut.inserts.insert(k, true).is_none() && cut.shared.insert(k),
                    "bad shared insert vector"
                );
                continue;
            }
            if active == 3 && self.independent_deletes() {
                ensure!(
                    !cut.removes.contains(&k) && cut.ignored.insert(k),
                    "invalid superseded mask"
                );
                continue;
            }
            if active == 2 && self.independent_deletes() {
                ensure!(
                    !cut.ignored.contains(&k) && cut.removes.insert(k),
                    "duplicate removal"
                );
                continue;
            }
            ensure!(
                active <= 1 && cut.inserts.insert(k, active == 1).is_none(),
                "bad insert vector"
            );
        }
        Ok(())
    }
    pub(super) fn save_cut(&self, cut: &Cut) -> Result<u64> {
        self.write_cut(cut, PAGE_BYTES)
    }

    // Limit individual transfers. Commit the directory after every referenced
    // page has been verified. Pages are not valid standalone snapshot handles.
    pub(super) fn write_cut(&self, cut: &Cut, size: usize) -> Result<u64> {
        self.write_vector(cut, size, 0)
    }

    // The high bit has never been issued by snapshot(). Older untagged
    // bases cannot be distinguished from user handles and stay protected.
    pub(super) fn save_base(&self, cut: &Cut) -> Result<u64> {
        self.write_vector(cut, PAGE_BYTES, BASE_ID)
    }

    fn write_vector(&self, cut: &Cut, size: usize, tag: u64) -> Result<u64> {
        // Public IDs start with a zero bit. Internal bases start with
        // binary 10. Binary 11 is reserved for control pages.
        let id = if tag == BASE_ID {
            BASE_ID | rand::random_range(1..1u64 << 62)
        } else {
            rand::random_range(1..=i64::MAX as u64)
        };
        let key = format!("{CUT}{id:016x}");
        let mut tips = cut.tips.iter().peekable();
        ensure!(cut.removes.is_empty() || self.independent_deletes());
        let mut inserts = cut
            .inserts
            .iter()
            .map(|(k, &live)| {
                (
                    k,
                    if live && cut.shared.contains(k) {
                        4
                    } else {
                        u8::from(live)
                    },
                )
            })
            .chain(cut.removes.iter().map(|k| (k, 2)))
            .chain(cut.ignored.iter().map(|k| (k, 3)))
            .peekable();
        ensure!((109..=MAX_CUT).contains(&size));
        let mut dir = b"R226CUX1".to_vec();
        let body = loop {
            let mut b = b"R226CUD1".to_vec();
            b.extend([0; 4]);
            let mut count = 0u32;
            while b.len() + 56 + 32 <= size
                && let Some((graph, slot)) = tips.next()
            {
                b.extend(graph);
                b.extend(slot.epoch);
                b.extend(slot.ordinal.to_le_bytes());
                count += 1;
            }
            b[8..12].copy_from_slice(&count.to_le_bytes());
            while b.len() + 65 + 32 <= size
                && let Some((&delta::Key(g, req), active)) = inserts.next()
            {
                b.extend(g);
                b.extend(req);
                b.push(active);
            }
            let done = tips.peek().is_none() && inserts.peek().is_none();
            if done && dir.len() == 8 {
                break b;
            }
            ensure!(dir.len() + 64 <= MAX_CUT, "graph vector too large");
            let index = (dir.len() - 8) / 32;
            let name = format!("{PAGE}{id:016x}{index:08x}");
            b[..8].copy_from_slice(b"R226CUP1");
            let page = seal(&name, b);
            dir.extend(Sha256::digest(&page));
            ensure!(self.put_verified(&name, page)?, Conflict);
            if done {
                break dir;
            }
        };
        ensure!(self.put_verified(&key, seal(&key, body))?, Conflict);
        Ok(id)
    }
    pub(super) fn put_verified(&self, key: &str, bytes: Bytes) -> Result<bool> {
        let blob = super::super::manifest::Blob {
            name: key.into(),
            digest: super::super::sha(&bytes),
            bytes: bytes.len() as u64,
        };
        let result = self.db.upload(&blob, bytes)?;
        if result.written && !result.verified {
            blob.load(&self.db, blob.bytes as usize)?;
        }
        Ok(result.written)
    }
    pub(super) fn slot_key(&self, graph: Graph, slot: Slot) -> String {
        if self.mode != Mode::Inserts {
            format!(
                "{}{}{}{}{:016x}",
                delta::PREFIX,
                hex::encode(graph),
                self.mode.slot_tag(),
                hex::encode(slot.epoch),
                slot.ordinal
            )
        } else {
            format!(
                "{SLOT}{}{}{:016x}",
                hex::encode(slot.epoch),
                hex::encode(graph),
                slot.ordinal
            )
        }
    }
    pub(super) fn put_tip(&self, graph: Graph, slot: Slot, head: &Head) -> Result<bool> {
        self.put_observed(graph, slot, head, Bytes::new())
    }
    pub(super) fn put_observed(
        &self,
        graph: Graph,
        slot: Slot,
        head: &Head,
        ids: Bytes,
    ) -> Result<bool> {
        let key = self.slot_key(graph, slot);
        let mut bytes = if self.mode != Mode::Inserts {
            let mut b = b"R226LOC1".to_vec();
            ensure!(
                ids.len() <= MAX_CUT && ids.len().is_multiple_of(32),
                "invalid observation set"
            );
            b.extend(u32::try_from(ids.len() / 32)?.to_le_bytes());
            b.extend_from_slice(&ids);
            b
        } else {
            ensure!(ids.is_empty());
            b"R226TIP1".to_vec()
        };
        let data = head.encode()?;
        ensure!(data.len() <= head_log::MAX_HEAD);
        bytes.extend(data);
        let ok = self.put_verified(&key, seal(&key, bytes))?;
        if ok {
            if let Some(index) = &self.reverse {
                index.remember(&key);
            }
            self.cache
                .lock()
                .unwrap()
                .remember(graph, (slot, head.clone()), ids)
        } else {
            self.db.count(|io| io.conflicts += 1);
        }
        Ok(ok)
    }
    pub(super) fn tip(&self, g: Graph, slot: Slot) -> Result<Head> {
        self.tip_record(g, slot).map(|(h, _)| h)
    }
    pub(super) fn tip_record(&self, g: Graph, slot: Slot) -> Result<(Head, Bytes)> {
        self.try_tip(g, slot)?.context("missing graph tip")
    }
    pub(super) fn cached_slot(&self, g: Graph, gate: Gate) -> u64 {
        self.cache
            .lock()
            .unwrap()
            .entries
            .peek(&g)
            .filter(|((s, _), _)| s.epoch == gate.epoch)
            .map_or(0, |((s, _), _)| s.ordinal)
    }
    pub(super) fn try_tip(&self, g: Graph, slot: Slot) -> Result<Option<(Head, Bytes)>> {
        if let Some(((cached, head), ids)) = self.cache.lock().unwrap().entries.get(&g)
            && *cached == slot
        {
            return Ok(Some((head.clone(), ids.clone())));
        }
        let key = self.slot_key(g, slot);
        let local = self.mode != Mode::Inserts;
        let limit = head_log::MAX_HEAD + 40 + if local { MAX_CUT + 4 } else { 0 };
        let Some((bytes, _)) = self.db.read(&key, limit)? else {
            return Ok(None);
        };
        let (data, ids) = if local {
            let data = open(&key, bytes, b"R226LOC1")?;
            let count = u32::from_le_bytes(take(&mut &data[..])?) as usize;
            ensure!(
                count <= MAX_CUT / 32 && 4 + count * 32 <= data.len(),
                "invalid observed count"
            );
            let ids = data.slice(4..4 + count * 32);
            ensure!(
                ids.chunks_exact(32).is_sorted_by(|a, b| a < b),
                "invalid observed IDs"
            );
            (data.slice(4 + count * 32..), ids)
        } else {
            (open(&key, bytes, b"R226TIP1")?, Bytes::new())
        };
        ensure!(data.len() <= head_log::MAX_HEAD, "invalid graph head size");
        let head = head_log::decode(&self.db, data)?;
        ensure!(head.root.is_some(), "empty graph tip");
        self.cache
            .lock()
            .unwrap()
            .remember(g, (slot, head.clone()), ids.clone());
        Ok(Some((head, ids)))
    }
}
