//! Immutable B+ pages. A commit packs all changed paths in one object.
//! Separators are inclusive subtree minima. Only leaves hold values.
use super::{
    backend::{Backend, VERSION},
    cache::Backing,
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
pub(super) const REF: usize = 61;
const DEPTH: u8 = 16;
const FANOUT: usize = 64;
const CACHE_BYTES: usize = 16 << 20;
const PAGE_TARGET: usize = 64 << 10;
const ROOTS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Kind {
    Parts,
    Graphs,
    Receipts,
    History,
    Activity,
    // Subtrees rooted in Activity leaves, never a top-level root.
    Members,
    Projections,
}
impl Kind {
    // Wire tags identify pages. Only top-level trees have root bitmap slots.
    pub(super) fn slot(self) -> usize {
        match self {
            Self::Members => unreachable!("members are rooted in activity leaves"),
            Self::Projections => 5,
            _ => self as usize,
        }
    }
    fn width(self) -> Option<usize> {
        match self {
            Self::Parts => Some(8),
            Self::Graphs | Self::Activity | Self::Members | Self::Projections => None,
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
            Self::Graphs | Self::Activity => 128,
            Self::Members => 512,
            Self::Receipts | Self::History | Self::Projections => 24,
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
    pub(super) fn read(src: &mut &[u8]) -> Result<Self> {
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
    pub(super) fn encode(self, b: &mut Vec<u8>) {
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

#[derive(Clone, Default, PartialEq, Eq)]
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
        ensure!(
            bits < (1 << ROOTS) && time > 0 && bits & 4 != 0,
            "invalid roots"
        );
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
        self.pages[k.slot()]
    }
}
pub(super) type Changes = BTreeMap<Bytes, Option<Bytes>>;
type Entry = (Bytes, Bytes);
type Children = Vec<Entry>;
type EmitMember<'a, 'db> = dyn FnMut(&mut Builder<'db>, Entry) -> Result<()> + 'a;

/// A traversal shares verified pack buffers. Eviction does not invalidate
/// borrowed rows. This cache never survives the operation that opened it.
#[derive(Default)]
pub(super) struct Cache {
    packs: HashMap<[u8; 16], Bytes>,
    pages: HashMap<Page, (Bytes, Option<Backing>)>,
    shared: bool,
    probing: bool,
    writer: bool,
    group: bool,
    size: usize,
    // Decoded leaves retained by a prepared view, including rows skipped by
    // its filter. A raw slice may retain the pack that contains the leaf.
    retained: Option<(usize, HashSet<[u8; 16]>)>,
}
impl Cache {
    pub fn for_write(mut self, db: &Backend) -> Self {
        self.writer = db.writes.shared_cache && db.options.cache_bytes != 0;
        self.shared = self.writer;
        self
    }
    pub fn track_leaves(&mut self) {
        self.retained = Some(Default::default());
    }
    pub fn leaf_bytes(&self) -> usize {
        self.retained.as_ref().map_or(0, |(n, _)| *n)
    }
    /// A group owns one private bounded cache across its logical versions.
    pub fn group() -> Self {
        Self {
            group: true,
            ..Self::default()
        }
    }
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
            self.pages.insert(p, (data, None));
            return Ok(true);
        }
        // A pack retained from an earlier open may contain this page.
        // Its original root digest does not replace the page hash check.
        if let Some(b) = shared.containing(p, self.probing || self.writer)? {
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
            if let Some(b) =
                backend
                    .cache
                    .lock()
                    .unwrap()
                    .pack(id, blob.bytes, digest, self.writer)?
            {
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
    pub(super) fn prefetch(
        &mut self,
        db: &Backend,
        children: impl Iterator<Item = Page>,
    ) -> Result<()> {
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
                let backing = if refs.len() == 1 {
                    Backing::Single
                } else {
                    Backing::merged(data.len())
                };
                for p in refs {
                    let start = (p.start - first.start) as usize;
                    self.pages.insert(
                        *p,
                        (
                            data.slice(start..start + p.size as usize),
                            Some(backing.clone()),
                        ),
                    );
                }
            }
        }
        Ok(())
    }
    /// Share only immutable pages consulted by the membership probe. Keep
    /// them in this traversal for the subsequent copy-on-write edit as well.
    pub(super) fn probe<R>(
        &mut self,
        db: &Backend,
        f: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let previous = std::mem::replace(&mut self.shared, db.options.cache_bytes > 0);
        self.probing = true;
        let result = f(self);
        self.probing = false;
        self.shared = previous;
        result
    }

    fn decode(&mut self, backend: &Backend, page: Page, kind: Kind) -> Result<Bytes> {
        if !self.packs.contains_key(&page.id) && !self.pages.contains_key(&page) {
            self.hit(backend, page)?;
        }
        let mut backing = None;
        let stored = if let Some(b) = self.packs.get(&page.id) {
            ensure!(
                b.len() == page.total as usize && b.starts_with(MAGIC),
                "wrong tree pack"
            );
            b.slice(page.start as usize..page.start as usize + page.size as usize)
        } else if let Some((b, owner)) = self.pages.get(&page) {
            backing = owner.clone();
            b.clone()
        } else {
            let b = backend.range(
                &page.name(),
                page.start.into(),
                page.size as usize,
                page.total.into(),
            )?;
            self.reserve(b.len());
            backing = Some(Backing::Single);
            self.pages.insert(page, (b.clone(), backing.clone()));
            b
        };
        ensure!(
            Sha256::digest(&stored).as_slice() == page.digest,
            "tree page digest mismatch"
        );
        if self.shared
            && let Some(backing) = backing
        {
            backend
                .cache
                .lock()
                .unwrap()
                .insert_page(page, stored.clone(), backing);
        }
        let compressed = stored.starts_with(catalog::COMPRESSED);
        let bytes = catalog::unpack(stored)?;
        if page.level == 0
            && let Some((n, raw)) = &mut self.retained
        {
            let charge = if compressed {
                bytes.len()
            } else if raw.insert(page.id) {
                page.total as usize
            } else {
                0
            };
            *n = n.saturating_add(charge + 64);
        }
        let mut src = bytes.as_ref();
        let tag = take::<2>(&mut src)?;
        let routed = kind == Kind::Parts && page.level > 0 && tag[0] == 128;
        ensure!(
            (tag[0] == kind as u8 || routed) && tag[1] == page.level,
            "wrong tree page type"
        );
        Ok(bytes)
    }

    /// Validate and iterate the borrowed keys without allocating two Bytes
    /// handles per row in a read-only intersection.
    pub(super) fn member_leaf(
        &mut self,
        db: &Backend,
        page: Page,
        visit: impl FnMut(&[u8]),
    ) -> Result<()> {
        ensure!(page.level == 0, "expected membership leaf");
        let bytes = self.decode(db, page, Kind::Members)?;
        Self::each_key(&bytes[2..], visit)
    }

    fn each_key<'a>(mut src: &'a [u8], mut visit: impl FnMut(&'a [u8])) -> Result<()> {
        let mut prev: &[u8] = &[];
        let mut count = 0;
        while !src.is_empty() {
            let len = match take::<1>(&mut src)?[0] {
                255 => table::number(&mut src)?,
                n => usize::from(n),
            };
            let key = src.split_off(..len).context("short member key")?;
            count += 1;
            ensure!(
                key > prev && count <= Kind::Members.capacity(0),
                "invalid membership leaf"
            );
            visit(key);
            prev = key;
        }
        ensure!(count != 0, "empty membership leaf");
        Ok(())
    }

    pub(super) fn page(&mut self, backend: &Backend, page: Page, kind: Kind) -> Result<Vec<Entry>> {
        let bytes = self.decode(backend, page, kind)?;
        let mut src = &bytes[2..];
        let routed = bytes[0] == 128;
        if kind == Kind::Members && page.level == 0 {
            let mut entries = Vec::new();
            Self::each_key(src, |key| {
                entries.push((bytes.slice_ref(key), Bytes::new()))
            })?;
            return Ok(entries);
        }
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
                None if kind == Kind::Members => {
                    let n = row
                        .len()
                        .checked_sub(REF)
                        .context("short member separator")?;
                    row.split_off(..n).unwrap()
                }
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
                        Kind::Graphs | Kind::Members => row.is_empty(),
                        Kind::Activity => row.len() == 32 || row.len() == 32 + REF,
                        Kind::Receipts => row.len() == 40,
                        Kind::History => row.len() == 56,
                        Kind::Projections => !row.is_empty(),
                    },
                    "wrong leaf length"
                );
            }
            if kind == Kind::Activity && row.len() > 32 {
                let raw = Page::read(&mut &row[32..])?;
                let child = raw.resolve(page.id, page.total)?;
                if raw.total == 0 {
                    let mut normalized = row[..32].to_vec();
                    child.encode(&mut normalized);
                    entries.push((bytes.slice_ref(key), normalized.into()));
                    continue;
                }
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

    /// Mark a tree whose leaf values contain no further object references.
    /// The parent already names the containing pack of each child. Never
    /// prefetch a leaf when only reachability is required.
    pub fn mark_members(
        &mut self,
        db: &Backend,
        root: Page,
        seen: &mut HashSet<Page>,
    ) -> Result<()> {
        let mut stack = vec![root];
        while let Some(page) = stack.pop() {
            if !seen.insert(page) {
                continue;
            }
            ensure!(seen.len() <= 1_000_000, "tree traversal budget exceeded");
            if page.level == 0 {
                continue;
            }
            let start = stack.len();
            for (_, value) in self.page(db, page, Kind::Members)? {
                let child = Page::read(&mut value.as_ref())?;
                ensure!(
                    child.level + 1 == page.level,
                    "invalid membership child level"
                );
                stack.push(child);
            }
            if page.level > 1 {
                self.prefetch(db, stack[start..].iter().copied())?;
            }
        }
        Ok(())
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
                    let selected = match (k, filter) {
                        (Kind::Graphs, Some(s)) => s.graph_range(&key, hi.as_deref())?,
                        (Kind::Parts, Some(s)) => s.may_match(&value[REF..]),
                        _ => true,
                    };
                    if selected && seen.insert(child) {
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
    pub(super) db: &'a Backend,
    pub(super) cache: &'a mut Cache,
    sealed: HashMap<[u8; 16], u32>,
    pub(super) added: u64,
    pub(super) removed: u64,
    id: [u8; 16],
    output: Vec<u8>,
    has_members: bool,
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
            has_members: false,
            roots,
            sealed: HashMap::new(),
            added: 0,
            removed: 0,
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
        Self::persist(self.db, self.cache, self.id, self.output, self.has_members)
    }

    fn persist(
        db: &Backend,
        cache: &mut Cache,
        id: [u8; 16],
        data: Vec<u8>,
        has_members: bool,
    ) -> Result<Blob> {
        let b = Blob {
            name: format!("{VERSION}{}", hex::encode(id)),
            bytes: data.len() as u64,
            digest: super::backend::sha(&data),
        };
        ensure!(data.len() <= MAX_CATALOG_BYTES);
        let data = bytes::Bytes::from(data);
        let verified = if db.put_immutable(&b, data.clone())? {
            data
        } else {
            b.load(db, MAX_CATALOG_BYTES)?
        };
        // Keep the verified bytes for the next group member. No extra
        // GET or byte copy, and no private root in the shared snapshot cache.
        if cache.group && verified.len() <= CACHE_BYTES {
            cache.remember(id, verified.clone());
        }
        // Admit the already verified, immutable buffer, never a tentative
        // HEAD. A lost CAS cannot make a pack reachable through another root.
        if (has_members || cache.writer) && db.options.cache_bytes != 0 {
            db.cache.lock().unwrap().insert_read_back(
                id,
                super::wire::raw::<32>(&b.digest)?,
                verified,
            );
        }
        Ok(b)
    }
    // Membership pages are written first. Keep small paths inline. Seal bulk
    // runs separately so opening HEAD never requires an entire bulk import.
    pub(super) fn seal_members(&mut self) -> Result<()> {
        if self.output.len() > HEADER {
            let header = self.output[..HEADER].to_vec();
            let data = std::mem::replace(&mut self.output, header);
            let id = std::mem::replace(&mut self.id, rand::random());
            self.sealed.insert(id, data.len().try_into()?);
            Self::persist(self.db, self.cache, id, data, self.has_members)?;
            self.has_members = false;
        }
        Ok(())
    }

    pub(super) fn finish_members(&mut self) -> Result<()> {
        if self.output.len() > 32 << 10 {
            self.seal_members()?;
        }
        Ok(())
    }

    pub(super) fn absolute(&self, mut p: Page) -> Result<Page> {
        if p.total == 0 && p.id != self.id {
            p.total = *self.sealed.get(&p.id).context("unknown member pack")?;
        }
        Ok(p)
    }

    fn write(&mut self, k: Kind, level: u8, rows: &[Entry]) -> Result<Page> {
        ensure!(level <= DEPTH && !rows.is_empty());
        if k == Kind::Members && self.output.len() > 2 << 20 {
            self.seal_members()?;
        }
        self.has_members |= k == Kind::Members;
        let routed = k == Kind::Parts && level > 0 && self.db.options.lazy;
        let mut raw = vec![if routed { 128 } else { k as u8 }, level];
        if k == Kind::Members && level == 0 {
            for (key, _) in rows {
                if key.len() < 255 {
                    raw.push(key.len() as u8);
                } else {
                    raw.push(255);
                    table::put(&mut raw, key.len())?;
                }
                raw.extend(key);
            }
        } else {
            table::write(&mut raw, rows.iter(), |out, (key, value)| {
                if k == Kind::Members {
                    out.extend(key);
                } else if let Some(n) = k.width() {
                    ensure!(key.len() == n);
                    out.extend(key)
                } else {
                    table::put_block(out, key)?
                }
                if level == 0 {
                    if k == Kind::Activity && value.len() > 32 {
                        out.extend(&value[..32]);
                        self.absolute(Page::read(&mut &value[32..])?)?.encode(out);
                    } else {
                        out.extend(value)
                    }
                } else if k == Kind::Members {
                    self.absolute(Page::read(&mut value.as_ref())?)?.encode(out);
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
        }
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
    /// Pull one sorted change at a time. Unvisited subtrees stay shared.
    /// A long literal can occupy a leaf by itself, making even the list of
    /// separators as big as the input. Fold full levels into parents eagerly.
    pub(super) fn merge_members(
        &mut self,
        page: Option<Page>,
        mut next: impl FnMut() -> Result<Option<(Bytes, u64)>>,
    ) -> Result<Option<Page>> {
        let mut change = next()?;
        let mut levels = Vec::new();
        self.merge_path(page, None, &mut change, &mut next, &mut |writer, entry| {
            writer.push_member(&mut levels, entry)
        })?;
        ensure!(change.is_none(), "unconsumed membership changes");
        for level in 0..=DEPTH {
            let Some(rows) = levels.get_mut(level as usize) else {
                return Ok(None);
            };
            if rows.is_empty() {
                continue;
            }
            if rows.len() == 1 && !levels[(level as usize + 1)..].iter().any(|v| !v.is_empty()) {
                return Ok(Some(Page::read(&mut levels[level as usize][0].1.as_ref())?));
            }
            let rows = std::mem::take(&mut levels[level as usize]);
            let parent = self.member_parent(level + 1, &rows)?;
            self.push_member(&mut levels, parent)?;
        }
        anyhow::bail!("membership depth exceeded")
    }

    fn member_parent(&mut self, level: u8, rows: &[Entry]) -> Result<Entry> {
        let p = self.write(Kind::Members, level, rows)?;
        self.reference(Kind::Members, p, rows)
    }

    fn push_member(&mut self, levels: &mut Vec<Children>, mut entry: Entry) -> Result<()> {
        let mut level = Page::read(&mut entry.1.as_ref())?.level;
        loop {
            if levels.len() <= level as usize {
                levels.resize_with(level as usize + 1, Vec::new);
            }
            let rows = &mut levels[level as usize];
            rows.push(entry);
            if rows.len() < FANOUT {
                return Ok(());
            }
            level += 1;
            entry = self.member_parent(level, rows)?;
            rows.clear();
        }
    }

    fn merge_path(
        &mut self,
        page: Option<Page>,
        high: Option<&Bytes>,
        change: &mut Option<(Bytes, u64)>,
        next: &mut impl FnMut() -> Result<Option<(Bytes, u64)>>,
        emit: &mut EmitMember<'_, 'a>,
    ) -> Result<()> {
        let kind = Kind::Members;
        let level = page.map_or(0, |p| p.level);
        let old = if let Some(p) = page {
            self.cache.page(self.db, p, kind)?
        } else {
            Vec::new()
        };
        if level > 0 {
            let mut out = Vec::new();
            let mut flushed = false;
            let mut accept = |writer: &mut Self, entry| {
                out.push(entry);
                if out.len() == 2 * FANOUT {
                    for chunk in out.chunks(FANOUT) {
                        let parent = writer.member_parent(level, chunk)?;
                        emit(writer, parent)?;
                    }
                    out.clear();
                    flushed = true;
                }
                Ok(())
            };
            for (i, entry) in old.iter().enumerate() {
                let upper = old.get(i + 1).map(|e| &e.0).or(high);
                if change
                    .as_ref()
                    .is_some_and(|(k, _)| upper.is_none_or(|u| k < u))
                {
                    let child = Page::read(&mut entry.1.as_ref())?;
                    self.merge_path(Some(child), upper, change, next, &mut accept)?;
                } else {
                    accept(self, entry.clone())?;
                }
            }
            if !flushed && out == old {
                return emit(self, self.reference(kind, page.unwrap(), &old)?);
            }
            for parent in self.split(kind, level, &out, false)? {
                emit(self, parent)?;
            }
            return Ok(());
        }
        let append = old
            .last()
            .is_none_or(|e| change.as_ref().is_some_and(|(k, _)| k > &e.0));
        let mut existing = old.iter().peekable();
        let mut rows = Vec::new();
        let mut bytes = 0;
        let mut flushed = false;
        loop {
            let pending = change
                .as_ref()
                .filter(|(key, _)| high.is_none_or(|h| key < h));
            let key = match (existing.peek(), pending) {
                (None, None) => break,
                (Some(_), None) => existing.next().unwrap().0.clone(),
                (Some(e), Some((k, _))) if e.0 < *k => existing.next().unwrap().0.clone(),
                (_, Some(_)) => {
                    let (k, stamp) = change.take().unwrap();
                    *change = next()?;
                    let present = existing.next_if(|e| e.0 == k).is_some();
                    if stamp & 1 == 0 {
                        self.removed += u64::from(present);
                        continue;
                    }
                    self.added += u64::from(!present);
                    k
                }
            };
            let size = key.len() + 8;
            if !rows.is_empty()
                && (rows.len() == 2 * kind.capacity(0) || bytes + size > 2 * PAGE_TARGET)
            {
                for leaf in self.split(kind, 0, &rows, true)? {
                    emit(self, leaf)?;
                }
                flushed = true;
                rows.clear();
                bytes = 0;
            }
            bytes += size;
            rows.push((key, Bytes::new()));
        }
        if !old.is_empty() && !flushed && rows == old {
            return emit(self, self.reference(kind, page.unwrap(), &old)?);
        }
        for leaf in self.split(kind, 0, &rows, append)? {
            emit(self, leaf)?;
        }
        Ok(())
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
        self.roots.pages[k.slot()] = self.edit_root(k, self.roots.get(k), changes, cut.as_ref())?;
        Ok(())
    }

    pub(super) fn edit_root(
        &mut self,
        k: Kind,
        page: Option<Page>,
        changes: Changes,
        cut: Option<&Bytes>,
    ) -> Result<Option<Page>> {
        let children = self.edit(k, page, changes, cut)?;
        self.root_of(k, children)
    }

    fn root_of(&mut self, k: Kind, mut children: Children) -> Result<Option<Page>> {
        while children.len() > 1 {
            let level = Page::read(&mut children[0].1.as_ref())?.level + 1;
            children = self.split(k, level, &children, true)?;
        }
        children
            .first()
            .map(|e| Page::read(&mut e.1.as_ref()))
            .transpose()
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

#[cfg(test)]
mod gc_tests {
    use super::*;
    #[test]
    fn membership_leaves_are_marked_without_loading_their_pack() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = crate::tx::Database::local(dir.path())?;
        let page = Page {
            id: [55; 16],
            total: 128,
            start: 40,
            size: 88,
            digest: [3; 32],
            level: 0,
        };
        let mut seen = HashSet::new();
        let mut cache = Cache::default();
        cache.mark_members(&db.0, page, &mut seen)?;
        assert!(seen.contains(&page));
        assert_eq!(db.io().reads, 0);
        // An internal node cannot be skipped. Its children may live elsewhere.
        assert!(
            cache
                .mark_members(&db.0, Page { level: 1, ..page }, &mut seen)
                .is_err()
        );
        Ok(())
    }
}
