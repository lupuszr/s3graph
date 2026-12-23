//! Immutable B+ pages. A commit packs all changed paths in one object.
//! Separators are inclusive subtree minima. Only leaves hold values.
use super::{
    backend::{Backend, VERSION},
    manifest::Blob,
};
use crate::{
    catalog::{self, table},
    format::{MAX_CATALOG_BYTES, take},
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) const MAGIC: &[u8; 8] = b"R226BPT1";
const HEADER: usize = 40;
const REF: usize = 61;
const DEPTH: u8 = 16;
const FANOUT: usize = 64;
const CACHE_BYTES: usize = 16 << 20;
const PAGE_TARGET: usize = 64 << 10;
const ROOTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Kind {
    Parts,
    Graphs,
    Receipts,
    History,
}
impl Kind {
    fn width(self) -> Option<usize> {
        match self {
            Self::Parts => Some(8),
            Self::Graphs => None,
            Self::Receipts => Some(32),
            Self::History => Some(16),
        }
    }
    fn capacity(self, level: u8) -> usize {
        if level != 0 {
            return FANOUT;
        }
        match self {
            Self::Parts => 24,
            Self::Graphs => 128,
            Self::Receipts | Self::History => 24,
        }
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq, Debug)]
pub(super) struct Page {
    pub(super) id: [u8; 16],
    pub(super) total: u32,
    pub(super) start: u32,
    pub(super) size: u32,
    pub(super) digest: [u8; 32],
    pub(super) level: u8,
}
impl Page {
    fn read(src: &mut &[u8]) -> Result<Self> {
        let p = Self {
            id: take(src)?,
            total: u32::from_le_bytes(take(src)?),
            start: u32::from_le_bytes(take(src)?),
            size: u32::from_le_bytes(take(src)?),
            digest: take(src)?,
            level: take::<1>(src)?[0],
        };
        ensure!(
            p.level <= DEPTH
                && p.size > 0
                && p.start as usize >= HEADER
                && p.start as u64 + p.size as u64 <= MAX_CATALOG_BYTES as u64,
            "invalid tree reference"
        );
        Ok(p)
    }
    // A reference within its own immutable pack uses zero as a relative
    // length. Resolve it before copying the reference into another pack.
    fn resolve(mut self, id: [u8; 16], len: u32) -> Result<Self> {
        if self.total == 0 {
            ensure!(self.id == id, "invalid relative reference");
            self.total = len;
        }
        ensure!(
            self.total as usize <= MAX_CATALOG_BYTES && self.start + self.size <= self.total,
            "invalid tree extent"
        );
        Ok(self)
    }
    fn encode(self, b: &mut Vec<u8>) {
        b.extend(self.id);
        b.extend(self.total.to_le_bytes());
        b.extend(self.start.to_le_bytes());
        b.extend(self.size.to_le_bytes());
        b.extend(self.digest);
        b.push(self.level);
    }
    pub(super) fn name(self) -> String {
        format!("{VERSION}{}", hex::encode(self.id))
    }
}

#[derive(Clone, Default)]
pub(super) struct Roots {
    pub version: u64,
    pub time: u64,
    pub last_id: u64,
    pub charge: u64,
    pub pages: [Option<Page>; ROOTS],
}
impl Roots {
    pub fn read(data: &Bytes, blob: &Blob, version: u64) -> Result<Self> {
        let mut src = data.strip_prefix(MAGIC).context("invalid tree header")?;
        ensure!(
            u64::from_le_bytes(take(&mut src)?) == version && version > 0,
            "wrong tree version"
        );
        let time = u64::from_le_bytes(take(&mut src)?);
        let last_id = u64::from_le_bytes(take(&mut src)?);
        let charge = u64::from_le_bytes(take(&mut src)?);
        ensure!(
            charge <= catalog::MAX_EXPANDED as u64,
            "catalog scan budget exceeded"
        );
        let id = super::wire::raw::<16>(blob.name.strip_prefix(VERSION).context("bad pack name")?)?;
        let (&bits, body) = src.split_last().context("missing roots")?;
        ensure!(bits < 16 && time > 0 && bits & 4 != 0, "invalid roots");
        let mut refs = body
            .get(
                body.len()
                    .checked_sub(REF * bits.count_ones() as usize)
                    .context("short roots")?..,
            )
            .context("missing root")?;
        let mut pages = [None; ROOTS];
        for (i, p) in pages.iter_mut().enumerate() {
            if bits & (1 << i) != 0 {
                *p = Some(Page::read(&mut refs)?.resolve(id, data.len() as u32)?);
            }
        }
        Ok(Self {
            version,
            time,
            last_id,
            charge,
            pages,
        })
    }
    pub fn get(&self, k: Kind) -> Option<Page> {
        self.pages[k as usize]
    }
}
pub(super) type Changes = BTreeMap<Bytes, Option<Bytes>>;
type Entry = (Bytes, Bytes);
type Children = Vec<Entry>;

/// A traversal shares verified pack buffers. Eviction does not invalidate
/// borrowed rows. This cache never survives the operation that opened it.
#[derive(Default)]
pub(super) struct Cache {
    packs: HashMap<[u8; 16], Bytes>,
    pages: HashMap<Page, (Bytes, usize)>,
    shared: bool,
    size: usize,
}
impl Cache {
    pub fn reader(db: &Backend) -> Self {
        Self {
            shared: db.options.cache_bytes > 0,
            ..Self::default()
        }
    }
    fn hit(&mut self, db: &Backend, p: Page) -> Result<bool> {
        if !self.shared {
            return Ok(false);
        }
        let mut shared = db.cache.lock().unwrap();
        if let Some(data) = shared.page(p)? {
            db.count(|s| s.metadata_hits += 1);
            self.reserve(data.len());
            self.pages.insert(p, (data, 0));
            return Ok(true);
        }
        // A pack retained from an earlier open may contain this page.
        // Its original root digest does not replace the page hash check.
        if let Some(b) = shared.containing(p)? {
            db.count(|s| s.metadata_hits += 1);
            self.remember(p.id, b);
            return Ok(true);
        }
        Ok(false)
    }
    fn remember(&mut self, id: [u8; 16], data: Bytes) {
        self.reserve(data.len());
        self.packs.insert(id, data);
    }
    pub fn load(&mut self, backend: &Backend, blob: &Blob) -> Result<Bytes> {
        let id = super::wire::raw::<16>(
            blob.name
                .strip_prefix(VERSION)
                .context("bad version name")?,
        )?;
        if let Some(b) = self.packs.get(&id) {
            ensure!(
                b.len() as u64 == blob.bytes && super::backend::sha(b) == blob.digest,
                "invalid cached root"
            );
            return Ok(b.clone());
        }
        if self.shared {
            let digest = super::wire::raw::<32>(&blob.digest)?;
            if let Some(b) = backend.cache.lock().unwrap().pack(id, blob.bytes, digest)? {
                backend.count(|s| s.metadata_hits += 1);
                self.remember(id, b.clone());
                return Ok(b);
            }
        }
        let b = blob.load(backend, MAX_CATALOG_BYTES)?;
        if self.shared {
            backend.cache.lock().unwrap().insert_pack(
                id,
                super::wire::raw::<32>(&blob.digest)?,
                b.clone(),
            );
        }
        self.remember(id, b.clone());
        Ok(b)
    }
    fn reserve(&mut self, n: usize) {
        if self.size + n > CACHE_BYTES {
            self.packs.clear();
            self.pages.clear();
            self.size = 0;
        }
        self.size += n;
    }
    // Siblings can live in different packs. Read independent ranges in
    // parallel, sharing one response for consecutive pages from a pack.
    fn prefetch(&mut self, db: &Backend, children: impl Iterator<Item = Page>) -> Result<()> {
        let mut groups: Vec<(Page, u32, Vec<Page>)> = Vec::new();
        for p in children {
            if self.packs.contains_key(&p.id) || self.pages.contains_key(&p) || self.hit(db, p)? {
                continue;
            }
            if let Some((first, end, refs)) = groups.last_mut()
                && p.id == first.id
                && p.total == first.total
                && p.start >= *end
                && p.start - *end <= 4096
            {
                *end = p.start + p.size;
                refs.push(p);
            } else {
                groups.push((p, p.start + p.size, vec![p]));
            }
        }
        // Bound concurrent response bytes and leave space for the root.
        let mut budget = CACHE_BYTES / 2;
        let count = groups
            .iter()
            .take_while(|(p, end, _)| {
                let n = (*end - p.start) as usize;
                if n > budget {
                    return false;
                }
                budget -= n;
                true
            })
            .count();
        for batch in groups[..count].chunks(8) {
            let read = |(p, end, _): &(Page, u32, Vec<Page>)| {
                db.range(
                    &p.name(),
                    p.start.into(),
                    (*end - p.start) as usize,
                    p.total.into(),
                )
            };
            let responses = if db.remote() && batch.len() > 1 {
                batch.par_iter().map(read).collect::<Result<Vec<_>>>()?
            } else {
                batch.iter().map(read).collect::<Result<Vec<_>>>()?
            };
            for ((first, _, refs), data) in batch.iter().zip(responses) {
                self.reserve(data.len());
                for p in refs {
                    let start = (p.start - first.start) as usize;
                    self.pages
                        .insert(*p, (data.slice(start..start + p.size as usize), data.len()));
                }
            }
        }
        Ok(())
    }
    fn page(&mut self, backend: &Backend, page: Page, kind: Kind) -> Result<Vec<Entry>> {
        if !self.packs.contains_key(&page.id) && !self.pages.contains_key(&page) {
            self.hit(backend, page)?;
        }
        let mut allocation = 0;
        let stored = if let Some(b) = self.packs.get(&page.id) {
            ensure!(
                b.len() == page.total as usize && b.starts_with(MAGIC),
                "wrong tree pack"
            );
            b.slice(page.start as usize..page.start as usize + page.size as usize)
        } else if let Some((b, n)) = self.pages.get(&page) {
            allocation = *n;
            b.clone()
        } else {
            let b = backend.range(
                &page.name(),
                page.start.into(),
                page.size as usize,
                page.total.into(),
            )?;
            self.reserve(b.len());
            allocation = b.len();
            self.pages.insert(page, (b.clone(), allocation));
            b
        };
        ensure!(
            Sha256::digest(&stored).as_slice() == page.digest,
            "tree page digest mismatch"
        );
        if self.shared && allocation > 0 {
            backend
                .cache
                .lock()
                .unwrap()
                .insert_page(page, stored.clone(), allocation);
        }
        let bytes = catalog::unpack(stored)?;
        let mut src = bytes.as_ref();
        let tag = take::<2>(&mut src)?;
        let routed = kind == Kind::Parts && page.level > 0 && tag[0] == 128;
        ensure!(
            (tag[0] == kind as u8 || routed) && tag[1] == page.level,
            "wrong tree page type"
        );
        let rows = table::Rows::read(&mut src)?;
        ensure!(
            src.is_empty() && (1..=kind.capacity(page.level)).contains(&rows.len()),
            "bad tree page length"
        );
        rows.validate()?;
        let mut entries: Vec<Entry> = Vec::with_capacity(rows.len());
        for mut row in rows.iter() {
            let key = match kind.width() {
                Some(n) => row.split_off(..n).context("short key")?,
                None => table::block(&mut row)?,
            };
            ensure!(
                !key.is_empty() && entries.last().is_none_or(|e| e.0.as_ref() < key),
                "invalid key order"
            );
            if kind == Kind::History {
                ensure!(
                    entries.last().is_none_or(|e| e.0[..8] < key[..8]
                        && (e.0[8..] < key[8..] || key[8..] == [0; 8] && e.0[8..] == [0; 8])),
                    "invalid history order"
                );
            }
            if page.level > 0 {
                let mut r = row;
                let raw = Page::read(&mut r)?;
                let child = raw.resolve(page.id, page.total)?;
                ensure!(
                    r.len() == if routed { super::selective::WIDTH } else { 0 }
                        && child.level + 1 == page.level,
                    "broken tree depth"
                );
                // Only self-relative references need normalization. Borrow
                // absolute references and routing filters from the page.
                let pin = if raw.total == 0 {
                    let mut pin = Vec::with_capacity(row.len());
                    child.encode(&mut pin);
                    pin.extend(r);
                    Bytes::from(pin)
                } else {
                    bytes.slice_ref(row)
                };
                entries.push((bytes.slice_ref(key), pin));
                continue;
            } else {
                ensure!(
                    match kind {
                        Kind::Parts => row.len() >= 52,
                        Kind::Graphs => row.is_empty(),
                        Kind::Receipts => row.len() == 40,
                        Kind::History => row.len() == 56,
                    },
                    "wrong leaf length"
                );
            }
            entries.push((bytes.slice_ref(key), bytes.slice_ref(row)));
        }
        Ok(entries)
    }

    /// The history key contains two monotone fields. Either one can route
    /// a predecessor lookup, including an instant between two commits.
    pub fn floor(
        &mut self,
        db: &Backend,
        kind: Kind,
        root: Option<Page>,
        key: &[u8],
        by_time: bool,
    ) -> Result<Option<Entry>> {
        let mut next = root;
        let mut lower: Option<Bytes> = None;
        let mut upper: Option<Bytes> = None;
        let start = if by_time { 8 } else { 0 };
        while let Some(page) = next {
            let mut entries = self.page(db, page, kind)?;
            ensure!(
                lower.as_ref().is_none_or(|k| k == &entries[0].0)
                    && upper
                        .as_ref()
                        .is_none_or(|k| entries.last().unwrap().0[start..] < k[start..]),
                "bad tree separator"
            );
            let end = entries.partition_point(|e| &e.0[start..] <= key);
            if end == 0 {
                return Ok(None);
            }
            if page.level == 0 {
                return Ok(Some(entries.swap_remove(end - 1)));
            }
            if let Some(e) = entries.get(end) {
                upper = Some(e.0.clone());
            }
            lower = Some(entries[end - 1].0.clone());
            next = Some(Page::read(&mut entries[end - 1].1.as_ref())?);
        }
        Ok(None)
    }
    pub fn find(
        &mut self,
        db: &Backend,
        kind: Kind,
        root: Option<Page>,
        key: &[u8],
    ) -> Result<Option<Bytes>> {
        Ok(self
            .floor(db, kind, root, key, false)?
            .filter(|e| e.0.as_ref() == key)
            .map(|e| e.1))
    }

    pub fn visit(
        &mut self,
        db: &Backend,
        k: Kind,
        root: Option<Page>,
        seen: &mut HashSet<Page>,
        f: &mut impl FnMut(Bytes, Bytes) -> Result<()>,
    ) -> Result<()> {
        self.visit_if(db, k, root, seen, None, f)
    }

    pub fn visit_if(
        &mut self,
        db: &Backend,
        k: Kind,
        root: Option<Page>,
        seen: &mut HashSet<Page>,
        filter: Option<&super::selective::Selection>,
        f: &mut impl FnMut(Bytes, Bytes) -> Result<()>,
    ) -> Result<()> {
        let Some(p) = root else { return Ok(()) };
        if !seen.insert(p) {
            return Ok(());
        }
        ensure!(seen.len() <= 1_000_000, "tree traversal budget exceeded");
        let mut stack = vec![(p, None::<Bytes>, None::<Bytes>)];
        while let Some((p, low, high)) = stack.pop() {
            let entries = self.page(db, p, k)?;
            ensure!(
                low.as_ref().is_none_or(|x| *x == entries[0].0)
                    && high.as_ref().is_none_or(|x| entries.last().unwrap().0 < *x),
                "invalid subtree bounds"
            );
            if p.level == 0 {
                for (key, value) in entries {
                    f(key, value)?
                }
            } else {
                let mut hi = high;
                let base = stack.len();
                for (key, value) in entries.into_iter().rev() {
                    let child = Page::read(&mut value.as_ref())?;
                    if filter.is_none_or(|s| s.may_match(&value[REF..])) && seen.insert(child) {
                        ensure!(seen.len() <= 1_000_000, "tree traversal budget exceeded");
                        stack.push((child, Some(key.clone()), hi));
                    }
                    hi = Some(key);
                }
                self.prefetch(db, stack[base..].iter().rev().map(|e| e.0))?;
            }
        }
        Ok(())
    }
}

pub(super) struct Builder<'a> {
    db: &'a Backend,
    cache: &'a mut Cache,
    id: [u8; 16],
    output: Vec<u8>,
    pub roots: Roots,
}
impl<'a> Builder<'a> {
    pub fn new(db: &'a Backend, cache: &'a mut Cache, roots: Roots) -> Self {
        let mut output = MAGIC.to_vec();
        output.extend(roots.version.to_le_bytes());
        output.extend(roots.time.to_le_bytes());
        output.extend(roots.last_id.to_le_bytes());
        output.extend(roots.charge.to_le_bytes());
        Self {
            db,
            cache,
            id: rand::random(),
            output,
            roots,
        }
    }
    pub fn store(mut self) -> Result<Blob> {
        ensure!(
            self.roots.charge <= catalog::MAX_EXPANDED as u64,
            "catalog scan budget exceeded"
        );
        self.output[32..40].copy_from_slice(&self.roots.charge.to_le_bytes());
        let mut bits = 0u8;
        for (i, r) in self.roots.pages.iter().enumerate() {
            if let Some(p) = r {
                bits |= 1 << i;
                p.encode(&mut self.output);
            }
        }
        self.output.push(bits);
        ensure!(
            self.output.len() <= MAX_CATALOG_BYTES,
            "tree pack exceeds metadata budget"
        );
        let b = Blob {
            name: format!("{VERSION}{}", hex::encode(self.id)),
            bytes: self.output.len() as u64,
            digest: super::backend::sha(&self.output),
        };
        ensure!(
            self.db.put(&b.name, self.output.into(), None)?,
            "immutable key collision"
        );
        b.load(self.db, MAX_CATALOG_BYTES)?;
        Ok(b)
    }
    fn write(&mut self, k: Kind, level: u8, rows: &[Entry]) -> Result<Page> {
        ensure!(level <= DEPTH && !rows.is_empty());
        let routed = k == Kind::Parts && level > 0 && self.db.options.lazy;
        let mut raw = vec![if routed { 128 } else { k as u8 }, level];
        table::write(&mut raw, rows.iter(), |out, (key, value)| {
            if let Some(n) = k.width() {
                ensure!(key.len() == n);
                out.extend(key)
            } else {
                table::put_block(out, key)?
            }
            if level == 0 {
                out.extend(value)
            } else {
                out.extend(&value[..REF]);
                if routed {
                    if value.len() == REF {
                        out.extend([255; super::selective::WIDTH])
                    } else {
                        out.extend(&value[REF..])
                    }
                }
            }
            Ok(())
        })?;
        let data = catalog::finish(raw)?;
        let p = Page {
            id: self.id,
            total: 0,
            start: self.output.len().try_into()?,
            size: data.len().try_into()?,
            digest: Sha256::digest(&data).into(),
            level,
        };
        ensure!(
            self.output.len() + data.len() <= MAX_CATALOG_BYTES,
            "tree pack too large"
        );
        self.output.extend(data);
        Ok(p)
    }
    fn reference(&self, k: Kind, p: Page, rows: &[Entry]) -> Result<Entry> {
        let routed = k == Kind::Parts && self.db.options.lazy;
        let mut pin = Vec::with_capacity(REF + if routed { super::selective::WIDTH } else { 0 });
        p.encode(&mut pin);
        if routed {
            let mut summary = super::selective::Summary::default();
            for (_, row) in rows {
                if p.level == 0 {
                    summary.include(row.clone())?;
                } else {
                    summary.merge(&row[REF..]);
                }
            }
            pin.extend(summary.0);
        }
        Ok((rows[0].0.clone(), pin.into()))
    }
    fn split(&mut self, k: Kind, level: u8, mut rows: &[Entry], append: bool) -> Result<Children> {
        let cap = k.capacity(level);
        let mut out = Vec::new();
        while !rows.is_empty() {
            // Fill sequential pages before creating a new right edge. Random
            // inserts leave room on both sides of a split.
            let limit = if !append && rows.len() > cap && rows.len() < 2 * cap {
                rows.len() / 2
            } else {
                cap
            };
            let mut n = 0;
            let mut size = 0;
            for (key, value) in rows.iter().take(limit) {
                size += key.len() + value.len() + 8;
                if n > 0 && size > PAGE_TARGET && level == 0 {
                    break;
                }
                n += 1;
            }
            let p = self.write(k, level, &rows[..n])?;
            out.push(self.reference(k, p, &rows[..n])?);
            rows = &rows[n..];
        }
        Ok(out)
    }
    /// Apply a sorted batch once per touched path. Empty subtrees disappear.
    fn edit(
        &mut self,
        k: Kind,
        page: Option<Page>,
        changes: Changes,
        cut: Option<&Bytes>,
    ) -> Result<Children> {
        let level = page.map_or(0, |p| p.level);
        let old = if let Some(p) = page {
            self.cache.page(self.db, p, k)?
        } else {
            vec![]
        };
        let mut rows = Vec::new();
        let append = old
            .last()
            .is_none_or(|last| changes.keys().next().is_some_and(|key| *key > last.0));
        if level == 0 {
            if cut.is_none() && append && old.len() == k.capacity(0) {
                let mut children = vec![self.reference(k, page.unwrap(), &old)?];
                children.extend(self.edit(k, None, changes, None)?);
                return Ok(children);
            }
            let mut values: BTreeMap<_, _> = old.iter().cloned().collect();
            if let Some(floor) = cut {
                values = values.split_off(floor);
            }
            for (key, val) in changes {
                match val {
                    Some(v) => {
                        values.insert(key, v);
                    }
                    None => {
                        values.remove(&key);
                    }
                }
            }
            rows.extend(values);
            if matches!(k, Kind::Graphs | Kind::Parts) {
                let charge = |r: &[Entry]| {
                    r.iter()
                        .map(|(key, v)| {
                            (key.len() + v.len() + if k == Kind::Graphs { 4 } else { 0 }) as u64
                        })
                        .sum::<u64>()
                };
                self.roots.charge = self
                    .roots
                    .charge
                    .checked_sub(charge(&old))
                    .and_then(|n| n.checked_add(charge(&rows)))
                    .context("catalog size overflow")?;
            }
        } else {
            let mut pending = changes;
            for (i, (key, pin)) in old.iter().enumerate() {
                let child = Page::read(&mut pin.as_ref())?;
                let next = old.get(i + 1).map(|e| &e.0);
                let rest = next.map(|key| pending.split_off(key)).unwrap_or_default();
                let edits = std::mem::replace(&mut pending, rest);
                if cut.is_some_and(|floor| next.is_some_and(|n| n <= floor)) {
                    ensure!(edits.is_empty());
                    continue;
                }
                let trim = cut.filter(|floor| key < floor);
                if edits.is_empty() && trim.is_none() {
                    rows.push((key.clone(), pin.clone()));
                    continue;
                }
                rows.extend(self.edit(k, Some(child), edits, trim)?);
            }
        }
        if let Some(original) = page
            && rows == old
        {
            return Ok(vec![self.reference(k, original, &old)?]);
        }
        self.split(k, level, &rows, append)
    }
    pub fn apply(&mut self, k: Kind, changes: Changes, cut: Option<Bytes>) -> Result<()> {
        if changes.is_empty() && cut.is_none() {
            return Ok(());
        }
        let mut children = self.edit(k, self.roots.get(k), changes, cut.as_ref())?;
        while children.len() > 1 {
            let level = Page::read(&mut children[0].1.as_ref())?.level + 1;
            children = self.split(k, level, &children, true)?;
        }
        self.roots.pages[k as usize] = children
            .first()
            .map(|e| Page::read(&mut e.1.as_ref()))
            .transpose()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::Database;

    fn key(i: u64) -> Bytes {
        let mut b = [0u8; 32];
        b[..8].copy_from_slice(&i.to_be_bytes());
        Bytes::copy_from_slice(&b)
    }

    #[test]
    fn multi_level_copy_on_write_and_shared_page_integrity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = &Database::local(dir.path())?.0;
        let mut cache = Cache::default();
        let kind = Kind::Receipts;
        let mut build = Builder::new(
            db,
            &mut cache,
            Roots {
                version: 1,
                time: 1,
                ..Roots::default()
            },
        );
        let mut expected: BTreeMap<_, _> = (0..2048u64)
            .map(|i| (key(i), Bytes::from(vec![(i % 251) as u8; 40])))
            .collect();
        build.apply(
            kind,
            expected
                .iter()
                .map(|(k, v)| (k.clone(), Some(v.clone())))
                .collect(),
            None,
        )?;
        let first = build.store()?;
        let bytes = cache.load(db, &first)?;
        let a = Roots::read(&bytes, &first, 1)?;
        assert!(Roots::read(&bytes.slice(..HEADER + 1), &first, 1).is_err());
        assert_eq!(a.get(kind).unwrap().level, 2);
        let scan = |root: &Roots, values: &BTreeMap<Bytes, Bytes>| -> Result<HashSet<Page>> {
            let mut seen = HashSet::new();
            let mut rows = values.iter();
            Cache::default().visit(db, kind, root.get(kind), &mut seen, &mut |k, v| {
                assert_eq!(rows.next(), Some((&k, &v)));
                Ok(())
            })?;
            assert!(rows.next().is_none());
            Ok(seen)
        };
        let before = scan(&a, &expected)?;
        let replacement = Bytes::from(vec![255; 40]);
        let original = expected.insert(key(1010), replacement.clone()).unwrap();
        let mut build = Builder::new(
            db,
            &mut cache,
            Roots {
                version: 2,
                time: 2,
                ..a.clone()
            },
        );
        build.apply(
            kind,
            Changes::from([(key(1010), Some(replacement.clone()))]),
            None,
        )?;
        let second = build.store()?;
        let b = Roots::read(&cache.load(db, &second)?, &second, 2)?;
        let after = scan(&b, &expected)?;
        assert_eq!(before.difference(&after).count(), 3);
        assert_eq!(after.difference(&before).count(), 3);
        assert_eq!(
            cache.find(db, kind, a.get(kind), &key(1010))?,
            Some(original)
        );
        assert_eq!(
            cache.find(db, kind, b.get(kind), &key(1010))?,
            Some(replacement)
        );

        // Empty entire subtrees, then seek across the resulting gap.
        let mut build = Builder::new(
            db,
            &mut cache,
            Roots {
                version: 3,
                time: 3,
                ..b.clone()
            },
        );
        build.apply(kind, (24..1920).map(|i| (key(i), None)).collect(), None)?;
        let third = build.store()?;
        let c = Roots::read(&cache.load(db, &third)?, &third, 3)?;
        expected.retain(|k, _| k < &key(24) || k >= &key(1920));
        scan(&c, &expected)?;
        assert_eq!(
            cache
                .floor(db, kind, c.get(kind), &key(1919), false)?
                .unwrap()
                .0,
            key(23)
        );

        let shared = before
            .intersection(&after)
            .filter(|p| p.level == 0)
            .min_by_key(|p| p.start)
            .unwrap();
        let path = dir.path().join(shared.name());
        let mut broken = std::fs::read(&path)?;
        broken[shared.start as usize] ^= 1;
        std::fs::write(path, broken)?;
        for root in [a, b, c] {
            let err = Cache::default()
                .find(db, kind, root.get(kind), &key(0))
                .unwrap_err();
            assert!(err.to_string().contains("digest mismatch"));
        }
        Ok(())
    }
}
