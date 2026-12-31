//! Catalog leaves use stable sequence numbers. Each carries one independent
//! R226CAT1 with a local graph table, local postings and original RDF pins.
use super::{
    HistoryError,
    backend::{Backend, DATA, Lease},
    manifest::{Blob, Head, Manifest, Origin, Part, Receipt},
    packing::{self, Extent},
    selective::Selection,
    tree::{Builder, Cache, Changes, Kind, MAGIC, Page, Roots},
    wire::{self, Loaded, Masks},
};
use crate::{
    catalog::{self, CatalogView},
    format::{Catalog, Codec},
    pack,
    reader::Reader,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use std::{
    collections::{BTreeSet, HashSet},
    str::from_utf8,
    sync::{Arc, Mutex},
};

fn version_key(version: u64, time: u64) -> Bytes {
    let mut b = Vec::with_capacity(16);
    b.extend(version.to_be_bytes());
    b.extend(time.to_be_bytes());
    b.into()
}
fn number(b: &[u8]) -> u64 {
    u64::from_be_bytes(b[..8].try_into().unwrap())
}
fn receipt_bytes(receipt: &Receipt) -> Result<Bytes> {
    let mut b = Vec::with_capacity(40);
    b.extend(receipt.version.to_le_bytes());
    b.extend(wire::raw::<32>(&receipt.intent)?);
    Ok(b.into())
}
// Bit 31 is outside the catalog budget. When set, two little-endian
// u32s precede the ordinary reference + mask block. No alignment bytes.
const PACKED: u32 = 1 << 31;
const MOVED: u32 = 1 << 30;
type Origins = std::collections::BTreeMap<usize, Arc<Origin>>;
struct ParsedPart {
    record: Bytes,
    catalog: CatalogView,
    extent: Option<Extent>,
    origin: Option<Arc<Origin>>,
}
fn part_bytes(p: &Part, names: &[String]) -> Result<Bytes> {
    let mut out = Vec::new();
    let n = u32::try_from(48 + 12 * p.deleted.len())?;
    ensure!(n < MOVED);
    let n = if p.origin.is_some() { n | MOVED } else { n };
    if let Some(extent) = p.extent {
        out.extend((PACKED | n).to_le_bytes());
        out.extend(extent.offset.to_le_bytes());
        out.extend(extent.total.to_le_bytes());
    } else {
        out.extend(n.to_le_bytes());
    }
    if let Some(origin) = &p.origin {
        out.extend(origin.occurrence);
        out.extend(u16::try_from(origin.graph.len())?.to_le_bytes());
        out.extend(origin.graph.as_bytes());
    }
    out.extend(wire::raw::<16>(
        p.blob.name.strip_prefix(DATA).context("bad part name")?,
    )?);
    out.extend(wire::raw::<32>(&p.blob.digest)?);
    for row in &p.deleted {
        for id in row {
            out.extend(id.to_le_bytes());
        }
    }
    let mut c = Catalog::new(Codec::AdaptiveV1, false);
    let mut segment = p.segment.clone();
    if let Some(id) = segment.graph_id {
        c.graphs
            .push(names.get(id as usize).context("unknown graph")?.clone());
        segment.graph_id = Some(0);
    }
    c.segments.push(segment);
    c.predicate_index = p.index.clone();
    catalog::write_body(&mut out, &c)?;
    Ok(out.into())
}
pub(super) fn parse_part(b: Bytes) -> Result<(Bytes, CatalogView, Option<Extent>)> {
    let p = parse_leaf(b)?;
    Ok((p.record, p.catalog, p.extent))
}
fn parse_leaf(b: Bytes) -> Result<ParsedPart> {
    let mut src = b.as_ref();
    let n = u32::from_le_bytes(crate::format::take(&mut src)?);
    let extent = if n & PACKED != 0 {
        Some(Extent {
            offset: u32::from_le_bytes(crate::format::take(&mut src)?),
            total: u32::from_le_bytes(crate::format::take(&mut src)?),
        })
    } else {
        None
    };
    let origin = if n & MOVED != 0 {
        let occurrence = crate::format::take(&mut src)?;
        let len = u16::from_le_bytes(crate::format::take(&mut src)?) as usize;
        let graph = from_utf8(src.split_off(..len).context("truncated MOVE origin")?)?;
        oxrdf::NamedNodeRef::new(graph)?;
        Some(Arc::new(Origin {
            graph: graph.into(),
            occurrence,
        }))
    } else {
        None
    };
    let p = src
        .split_off(..(n & !(PACKED | MOVED)) as usize)
        .context("short part")?;
    ensure!(
        p.len() >= 48 && (p.len() - 48).is_multiple_of(12),
        "bad part mask"
    );
    let c = CatalogView::parse(b.slice_ref(src))?;
    ensure!(
        c.transaction_layout() && c.segment_count() == 1,
        "bad part catalog"
    );
    let mut sections = c.sections(0);
    ensure!(
        sections.len() == 1 && wire::mask(p).len() as u64 <= sections.next().unwrap().triples,
        "bad section count"
    );
    drop(sections);
    ensure!(
        wire::mask(p)
            .windows(2)
            .all(|w| pack::row(&w[0]) < pack::row(&w[1])),
        "unordered deletion mask"
    );
    if let Some(extent) = extent {
        extent.validate(c.segment_bytes(0))?;
    }
    Ok(ParsedPart {
        record: b.slice_ref(p),
        catalog: c,
        extent,
        origin,
    })
}

struct Objects {
    lease: Arc<Lease>,
    records: Arc<Vec<Bytes>>,
    first: Option<Arc<Vec<usize>>>,
}
impl Store for Objects {
    fn get(&self, name: &str, start: u64, len: usize, total: u64) -> Result<Bytes> {
        Ok(self.get_range(name, start, len, total)?.into_bytes())
    }
    fn get_range(
        &self,
        name: &str,
        start: u64,
        len: usize,
        total: u64,
    ) -> Result<crate::store::ReadRange> {
        let i = super::manifest::object_index(name)?;
        let i = match &self.first {
            Some(indices) => *indices.get(i).context("unknown RDF object")?,
            None => i,
        };
        let p = self.records.get(i).context("unknown part")?;
        self.lease
            .backend
            .rdf_range(&wire::key(p), start, len, total)
    }
    fn remote(&self) -> bool {
        self.lease.backend.remote()
    }
}

struct Parts {
    origins: Origins,
    ids: Vec<u64>,
    records: Vec<Bytes>,
    extents: Vec<Option<Extent>>,
    first: Option<Vec<usize>>,
    catalog: CatalogView,
    packs: usize,
}
impl Parts {
    fn read(db: &Backend, cache: &mut Cache, roots: &Roots) -> Result<Self> {
        Self::select(db, cache, roots, None)
    }
    fn select(
        db: &Backend,
        cache: &mut Cache,
        roots: &Roots,
        filter: Option<&Selection>,
    ) -> Result<Self> {
        Self::select_inner(db, cache, roots, filter, false)
    }
    fn select_inner(
        db: &Backend,
        cache: &mut Cache,
        roots: &Roots,
        filter: Option<&Selection>,
        prune_update: bool,
    ) -> Result<Self> {
        let mut names = vec![];
        let mut pages = HashSet::new();
        let mut budget = catalog::MAX_EXPANDED;
        let requested = filter.and_then(|s| s.fixed_graphs());
        let mut register = |key: Bytes, _: Bytes| {
            let name = from_utf8(&key)?;
            if filter.is_some_and(|s| !s.includes_graph(name)) {
                return Ok(());
            }
            budget = budget
                .checked_sub(key.len() + 4)
                .context("graph directory budget")?;
            oxrdf::NamedNodeRef::new(name)?;
            names.push(key);
            Ok(())
        };
        if requested.is_none_or(|names| !names.is_empty()) {
            cache.visit_if(
                db,
                Kind::Graphs,
                roots.get(Kind::Graphs),
                &mut pages,
                filter,
                &mut register,
            )?;
        }
        // A missing name cannot have a live part. Don't follow Bloom false
        // positives for it, even when other graphs in this update do exist.
        let narrowed = if prune_update {
            filter
                .map(|s| s.existing_update_graphs(&names))
                .transpose()?
        } else {
            None
        };
        let part_root = if narrowed.as_ref().is_some_and(|s| !s.has_patterns()) {
            None
        } else {
            roots.get(Kind::Parts)
        };
        let filter = narrowed.as_ref().or(filter);
        let mut records = vec![];
        let mut origins = Origins::new();
        let mut catalogs = vec![];
        let mut extents = vec![];
        let mut ids = vec![];
        cache.visit_if(
            db,
            Kind::Parts,
            part_root,
            &mut pages,
            filter,
            &mut |key, b| {
                budget = budget
                    .checked_sub(b.len() + 8)
                    .context("catalog scan budget")?;
                let id = number(&key);
                ensure!(
                    (1..=roots.last_id).contains(&id) && ids.last().is_none_or(|n| *n < id),
                    "invalid part ID"
                );
                let ParsedPart {
                    record: p,
                    catalog: c,
                    extent,
                    origin,
                } = parse_leaf(b)?;
                if filter.is_some_and(|s| !s.matches(&c)) {
                    return Ok(());
                }
                if let Some(o) = origin {
                    origins.insert(records.len(), o);
                }
                records.push(p);
                extents.push(extent);
                catalogs.push(c);
                ids.push(id);
                Ok(())
            },
        )?;
        ensure!(
            filter.is_some() || catalog::MAX_EXPANDED - budget == roots.charge as usize,
            "wrong catalog charge"
        );
        let (layout, first) = if extents.iter().any(Option::is_some) {
            let (layout, first) = packing::directory(records.iter().enumerate().map(|(i, p)| {
                (
                    &p[..16],
                    &p[16..48],
                    catalogs[i].segment_bytes(0),
                    extents[i],
                )
            }))?;
            (Some(layout), Some(first))
        } else {
            (None, None)
        };
        Ok(Self {
            ids,
            origins,
            records,
            first,
            extents,
            catalog: CatalogView::assemble(names, catalogs, layout, db.reuse.verify_ibf_once)?,
            packs: pages
                .into_iter()
                .map(|p| p.id)
                .collect::<HashSet<_>>()
                .len(),
        })
    }
    fn into_view(self) -> CatalogParts {
        CatalogParts {
            origins: self.origins,
            records: Arc::new(self.records),
            first: self.first.map(Arc::new),
            catalog: self.catalog,
        }
    }
    fn reader(self, lease: Arc<Lease>) -> Result<Reader> {
        self.into_view().reader(lease)
    }
    fn materialize(self) -> Result<Manifest> {
        let names = self.catalog.graph_names().map(str::to_owned).collect();
        let mut parts = Vec::with_capacity(self.ids.len());
        for (i, (tree_id, b)) in self.ids.into_iter().zip(self.records).enumerate() {
            let (segment, index) = self.catalog.part(i);
            let blob = Blob {
                name: wire::key(&b),
                bytes: self.extents[i].map_or(segment.bytes, |e| u64::from(e.total)),
                digest: hex::encode(&b[16..48]),
            };
            parts.push(Part {
                origin: self.origins.get(&i).cloned(),
                tree_id: Some(tree_id),
                extent: self.extents[i],
                dirty: false,
                staged: false,
                segment,
                index,
                blob,
                deleted: wire::mask(&b).iter().map(|r| pack::row(r)).collect(),
            });
        }
        let m = Manifest {
            graphs: names,
            parts,
            ..Default::default()
        };
        m.validate_parts()?;
        Ok(m)
    }
}

// This data never owns the database, a lease, query results or mutable
// execution state. A new reader binds it to the caller's verified snapshot.
struct CatalogParts {
    origins: Origins,
    records: Arc<Vec<Bytes>>,
    first: Option<Arc<Vec<usize>>>,
    catalog: CatalogView,
}
impl CatalogParts {
    fn reader(&self, lease: Arc<Lease>) -> Result<Reader> {
        let backend = lease.backend.clone();
        let store = Objects {
            lease,
            records: self.records.clone(),
            first: self.first.clone(),
        };
        let mut rd = Reader::new(
            self.catalog.share_parts(),
            Box::new(store),
            Default::default(),
        )?;
        backend.configure_reader(&mut rd);
        rd.dictionary_graphs = self
            .origins
            .iter()
            .map(|(i, o)| (*i, o.graph.clone()))
            .collect();
        rd.deleted = Masks::Tree(self.records.clone());
        Ok(rd)
    }
    fn directory_bytes(&self) -> usize {
        self.records.capacity() * size_of::<Bytes>()
            + self
                .origins
                .values()
                .map(|o| o.graph.len() + 128)
                .sum::<usize>()
            + self
                .first
                .as_ref()
                .map_or(0, |f| f.capacity() * size_of::<usize>())
            + self.catalog.directory_bytes()
    }
}

struct Cached {
    roots: Roots,
    selection: Option<[u8; 32]>,
    parts: Arc<CatalogParts>,
    bytes: usize,
}
pub(super) struct PreparedCache {
    pub(super) budget: usize,
    last: Mutex<Option<Cached>>,
}
impl PreparedCache {
    pub fn new(options: super::Options) -> Self {
        Self {
            budget: if options.cache_bytes == 0 {
                0
            } else {
                super::DEFAULT_CATALOG_CACHE_MIB << 20
            },
            last: Mutex::new(None),
        }
    }
    pub fn clear(&self) {
        self.last.lock().unwrap().take();
    }
    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes;
        self.clear();
    }
    pub fn bytes(&self) -> usize {
        self.last.lock().unwrap().as_ref().map_or(0, |c| c.bytes)
    }
    fn select(
        &self,
        db: &Backend,
        cache: &mut Cache,
        roots: &Roots,
        filter: Option<&Selection>,
    ) -> Result<Arc<CatalogParts>> {
        let selection = filter
            .filter(|_| self.budget > 0)
            .map(Selection::fingerprint);
        if self.budget > 0 {
            let hit = self
                .last
                .lock()
                .unwrap()
                .as_ref()
                .filter(|c| c.roots == *roots && c.selection == selection)
                .map(|c| c.parts.clone());
            if let Some(parts) = hit {
                db.count(|io| io.catalog_hits += 1);
                return Ok(parts);
            }
            cache.track_leaves();
        }
        // No cache lock across I/O. Concurrent misses may build independent
        // views and each keeps its own validated roots and deletion masks.
        let parts = Arc::new(Parts::select(db, cache, roots, filter)?.into_view());
        if self.budget > 0 {
            let bytes = cache.leaf_bytes().saturating_add(
                size_of::<Cached>() + size_of::<CatalogParts>() + parts.directory_bytes(),
            );
            if bytes <= self.budget {
                let entry = Cached {
                    roots: roots.clone(),
                    selection,
                    parts: parts.clone(),
                    bytes,
                };
                let previous = self.last.lock().unwrap().replace(entry);
                drop(previous);
            }
        }
        Ok(parts)
    }
}

pub(super) enum Selected {
    Tree(Box<Roots>),
    Old(Loaded),
}
fn pinned_reader(parts: &CatalogParts, lease: Arc<Lease>, roots: &Roots) -> Result<Reader> {
    let db = lease.backend.clone();
    let projection_lease = lease.clone();
    let mut rd = parts.reader(lease)?;
    rd.projections =
        super::projection::Registry::open(&db, roots.get(Kind::Projections)).map(|registry| {
            let roots = roots.clone();
            registry.with_source(move |graphs| {
                let db = &projection_lease.backend;
                let names: BTreeSet<_> = graphs.iter().map(|&g| g.to_owned()).collect();
                let filter = super::selective::Selection::graphs(&names);
                Parts::select(db, &mut Cache::reader(db), &roots, filter.as_ref())?
                    .reader(projection_lease.clone())
            })
        });
    if rd.memory.options.indexed_counts
        && let Some(root) = roots.get(Kind::Activity)
    {
        rd.count_lookup = Some(Box::new(move |graph| {
            super::membership::cardinality(&db, root, graph)
        }));
    }
    Ok(rd)
}

impl Selected {
    pub fn filtered(
        self,
        lease: Arc<Lease>,
        cache: &mut Cache,
        filter: Option<&Selection>,
    ) -> Result<Reader> {
        match self {
            Self::Tree(roots) => {
                let parts = lease
                    .backend
                    .prepared
                    .select(&lease.backend, cache, &roots, filter)?;
                pinned_reader(&parts, lease, &roots)
            }
            Self::Old(m) => m.reader(lease),
        }
    }
    pub fn reader(self, lease: Arc<Lease>, cache: &mut Cache) -> Result<Reader> {
        match self {
            Self::Tree(roots) => pinned_reader(
                &Parts::read(&lease.backend, cache, &roots)?.into_view(),
                lease,
                &roots,
            ),
            Self::Old(m) => m.reader(lease),
        }
    }
}
#[derive(Clone, Copy)]
pub(super) enum Target {
    Version(u64),
    Time(u64),
    /// Like Time, but return the undated boundary so reports can flag it.
    Activity(u64),
}
pub(super) fn select(
    db: &Backend,
    head: &Head,
    target: Target,
    cache: &mut Cache,
) -> Result<(u64, Option<u64>, Selected)> {
    let empty = || Ok((0, None, Selected::Old(Loaded::Owned(Manifest::default()))));
    if let Target::Version(v) = target {
        ensure!(v <= head.version, HistoryError::NotFound);
        ensure!(v >= head.oldest, HistoryError::Expired);
        if v == 0 {
            return empty();
        }
    }
    let Some(blob) = &head.root else {
        return empty();
    };
    let b = cache.load(db, blob)?;
    if !b.starts_with(MAGIC) {
        let v = match target {
            Target::Version(v) => v,
            Target::Activity(_) => head.version,
            Target::Time(_) => anyhow::bail!(HistoryError::Undated),
        };
        let mut m = Loaded::decode(b, head.version)?;
        for n in (v..head.version).rev() {
            m = Loaded::load(db, &m.parent().context("broken history")?, n)?;
        }
        return Ok((v, None, Selected::Old(m)));
    }
    let latest = Roots::read(&b, blob, head.version)?;
    let history = latest.get(Kind::History);
    let found = match target {
        Target::Version(v) if v < head.version => {
            let entry = cache
                .floor(db, Kind::History, history, &version_key(v, u64::MAX), false)?
                .context("missing version")?;
            ensure!(number(&entry.0) == v, "missing version");
            Some(entry)
        }
        Target::Time(t) | Target::Activity(t) if t < latest.time => {
            let Some(entry) = cache.floor(db, Kind::History, history, &t.to_be_bytes(), true)?
            else {
                ensure!(
                    head.oldest == 0 && (head.version == 1 || history.is_some()),
                    HistoryError::Expired
                );
                return empty();
            };
            ensure!(
                number(&entry.0[8..]) != 0 || matches!(target, Target::Activity(_)),
                HistoryError::Undated
            );
            Some(entry)
        }
        _ => None,
    };
    let Some((key, reference)) = found else {
        return Ok((
            head.version,
            Some(latest.time),
            Selected::Tree(Box::new(latest)),
        ));
    };
    let version = number(&key);
    let time = number(&key[8..]);
    ensure!(version >= head.oldest, HistoryError::Expired);
    ensure!(
        version > 0 && version < head.version && time < latest.time,
        "inconsistent history entry"
    );
    let blob = wire::read_ref(&mut reference.as_ref())?;
    let b = cache.load(db, &blob)?;
    if time == 0 {
        return Ok((version, None, Selected::Old(Loaded::decode(b, version)?)));
    }
    let roots = Roots::read(&b, &blob, version)?;
    ensure!(roots.time == time, "inconsistent timestamp");
    Ok((version, Some(time), Selected::Tree(Box::new(roots))))
}

/// Resolve a lost publication acknowledgement by immutable root identity.
pub(super) fn published(db: &Backend, expected: &Head) -> Result<bool> {
    let (head, _) = Head::read(db)?;
    if head.version == expected.version {
        return Ok(head.root == expected.root);
    }
    if !(head.oldest..head.version).contains(&expected.version) {
        return Ok(false);
    }
    let mut cache = Cache::default();
    let root = head.root.as_ref().context("missing root")?;
    let roots = Roots::read(&cache.load(db, root)?, root, head.version)?;
    let Some((key, r)) = cache.floor(
        db,
        Kind::History,
        roots.get(Kind::History),
        &version_key(expected.version, u64::MAX),
        false,
    )?
    else {
        return Ok(false);
    };
    Ok(number(&key) == expected.version && Some(wire::read_ref(&mut r.as_ref())?) == expected.root)
}

/// Blind inserts only fetch the receipt path, touched graph keys and the
/// rightmost catalog path. A read-dependent transaction expands the old view
/// once, immediately before its first read or destructive operation.
#[derive(Default)]
pub(super) struct State {
    cache: Cache,
    roots: Roots,
    loaded: bool,
    partial: bool,
    packs: usize,
    repack: bool,
    old_graphs: BTreeSet<String>,
    old_ids: BTreeSet<u64>,
    migrate: bool,
    #[cfg(test)]
    pub full_control: bool,
    restore: Option<Roots>,
    pub(super) projections: Changes,
}
pub(super) fn seed_view(
    db: &Backend,
    roots: &Roots,
    scope: Option<&Selection>,
    update: bool,
) -> Result<Manifest> {
    let mut cache = Cache::reader(db);
    let mut m = Parts::select_inner(db, &mut cache, roots, scope, update)?.materialize()?;
    for part in &mut m.parts {
        part.tree_id = None;
        part.dirty = true;
    }
    Ok(m)
}
impl State {
    // Referenced member pages use absolute immutable pack addresses. A
    // graph branch only probes and edits the one graph that it owns.
    pub(super) fn fork_activity(&mut self, seed: &Roots) -> bool {
        let page = seed.get(Kind::Activity);
        self.roots.pages[Kind::Activity.slot()] = page;
        page.is_some()
    }

    pub(super) fn attach_projections(
        &self,
        reader: &mut Reader,
        lease: &Arc<Lease>,
        work: &Manifest,
    ) {
        reader.projections =
            super::projection::Registry::open(&lease.backend, self.roots.get(Kind::Projections))
                .map(|registry| {
                    let lease = lease.clone();
                    let work = work.clone();
                    registry.with_source(move |_| work.reader(lease.clone()))
                });
    }
    pub(super) fn projection_root(&self) -> Option<Page> {
        self.roots.get(Kind::Projections)
    }
    pub fn begin(db: &Backend, head: &Head, id: &str) -> Result<(Self, Manifest)> {
        Self::begin_with_cache(db, head, id, Cache::default())
    }
    pub fn into_cache(self) -> Cache {
        self.cache
    }
    pub fn begin_with_cache(
        db: &Backend,
        head: &Head,
        id: &str,
        cache: Cache,
    ) -> Result<(Self, Manifest)> {
        let mut s = Self {
            cache: cache.for_write(db),
            ..Self::default()
        };
        let mut m = Manifest::default();
        if let Some(root) = &head.root {
            let b = s.cache.load(db, root)?;
            if b.starts_with(MAGIC) {
                s.roots = Roots::read(&b, root, head.version)?;
                if let Some(r) = s.cache.find(
                    db,
                    Kind::Receipts,
                    s.roots.get(Kind::Receipts),
                    &wire::raw::<32>(id)?,
                )? {
                    let version = u64::from_le_bytes(r[..8].try_into()?);
                    ensure!((1..=head.version).contains(&version), "bad receipt version");
                    m.receipts.insert(
                        id.into(),
                        Receipt {
                            version,
                            intent: hex::encode(&r[8..]),
                        },
                    );
                }
            } else {
                m = Loaded::decode(b, head.version)?.into_manifest()?;
                s.migrate = true;
            }
        }
        s.loaded = s.roots.version == 0;
        Ok((s, m))
    }
    /// A blind append has no private edits yet. Narrow the membership read
    /// to incoming graphs while keeping this transaction's original roots.
    pub(super) fn insert_reader(
        &mut self,
        lease: Arc<Lease>,
        work: &mut Manifest,
        names: BTreeSet<String>,
    ) -> Result<Reader> {
        if self.loaded || !work.parts.is_empty() {
            self.expand(&lease.backend, work)?;
            return work.reader(lease);
        }
        let filter = super::selective::Selection::graphs(&names);
        Parts::select(
            &lease.backend,
            &mut self.cache,
            &self.roots,
            filter.as_ref(),
        )?
        .reader(lease)
    }
    pub(super) fn visit_existing(
        &mut self,
        db: &Backend,
        filter: Option<&super::selective::Selection>,
        mut inspect: impl FnMut(Bytes) -> Result<()>,
    ) -> Result<()> {
        if self.loaded {
            return Ok(());
        }
        self.cache.visit_if(
            db,
            Kind::Parts,
            self.roots.get(Kind::Parts),
            &mut HashSet::new(),
            filter,
            &mut |_, b| inspect(b),
        )
    }
    /// A scoped edit records only the graph keys and persistent part IDs
    /// it actually loaded. The normal copy-on-write diff leaves all other
    /// keys (including empty graph names and shared packs) untouched.
    pub(super) fn prepare_update<'a>(
        &mut self,
        db: &Backend,
        m: &mut Manifest,
        operations: impl IntoIterator<Item = &'a spargebra::GraphUpdateOperation>,
    ) -> Result<()> {
        if db.writes.selective
            && db.options.lazy
            && !self.loaded
            && m.parts.is_empty()
            && m.graphs.is_empty()
            && let Some(filter) = Selection::update(operations)
        {
            let parts = Parts::select_inner(
                db,
                &mut self.cache,
                &self.roots,
                Some(&filter),
                db.prune_missing_graphs,
            )?;
            let mut selected = parts.materialize()?;
            self.old_graphs = selected.graphs.iter().cloned().collect();
            self.old_ids = selected.parts.iter().filter_map(|p| p.tree_id).collect();
            selected.receipts = std::mem::take(&mut m.receipts);
            *m = selected;
            self.loaded = true;
            self.partial = true;
            return Ok(());
        }
        self.expand(db, m)
    }

    pub fn expand(&mut self, db: &Backend, m: &mut Manifest) -> Result<()> {
        if self.loaded && !self.partial {
            return Ok(());
        }
        let parts = Parts::read(db, &mut self.cache, &self.roots)?;
        self.packs = parts.packs;
        let mut base = parts.materialize()?;
        let old_graphs = base.graphs.iter().cloned().collect();
        let old_ids = base.parts.iter().filter_map(|p| p.tree_id).collect();
        if self.partial {
            // A subsequent Rust API call needs a wider view of the same
            // pinned root. Replace the original subset with its edited copy.
            base.parts
                .retain(|p| !p.tree_id.is_some_and(|id| self.old_ids.contains(&id)));
            let mut remap = Vec::with_capacity(base.graphs.len());
            let mut next = 0u32;
            base.graphs.retain(|g| {
                let keep = !self.old_graphs.contains(g);
                remap.push(next);
                next += u32::from(keep);
                keep
            });
            for p in &mut base.parts {
                if let Some(id) = &mut p.segment.graph_id {
                    *id = remap[*id as usize];
                }
            }
        }
        let remap = m
            .graphs
            .iter()
            .map(|name| base.graph(name))
            .collect::<Result<Vec<_>>>()?;
        for p in &mut m.parts {
            if let Some(id) = p.segment.graph_id {
                p.segment.graph_id = remap[id as usize];
            }
        }
        base.buffered = std::mem::take(&mut m.buffered);
        base.parts.append(&mut m.parts);
        if self.partial {
            // Restore extent order within packs. Staged parts stay last.
            base.parts.sort_by_key(|p| p.tree_id.unwrap_or(u64::MAX));
        }
        base.receipts = std::mem::take(&mut m.receipts);
        *m = base;
        self.old_graphs = old_graphs;
        self.old_ids = old_ids;
        self.loaded = true;
        self.partial = false;
        Ok(())
    }
    pub fn repack_if_fragmented(&mut self, threshold: u32) -> bool {
        self.repack |= threshold > 0 && self.packs >= threshold as usize;
        self.repack
    }
    pub fn restore(
        &mut self,
        db: &Backend,
        head: &Head,
        version: u64,
        m: &mut Manifest,
    ) -> Result<()> {
        let (_, _, snapshot) = select(db, head, Target::Version(version), &mut self.cache)?;
        match snapshot {
            Selected::Tree(r) => {
                // Check every referenced page before reusing this root.
                Parts::read(db, &mut self.cache, &r)?;
                super::projection::verify(db, r.get(Kind::Projections))?;
                self.restore = Some(*r);
            }
            Selected::Old(old) => {
                self.expand(db, m)?;
                self.roots.pages[Kind::Projections.slot()] = None;
                let src = old.into_manifest()?;
                m.parts = src.parts;
                m.graphs = src.graphs;
            }
        }
        Ok(())
    }
    pub(super) fn membership(&mut self) -> (&mut Cache, Option<Page>) {
        (&mut self.cache, self.roots.get(Kind::Activity))
    }
    pub fn indexed(&self) -> bool {
        self.roots.get(Kind::Activity).is_some()
    }
    pub fn needs_baseline(&self) -> bool {
        self.indexed()
            && self
                .restore
                .as_ref()
                .is_none_or(|r| r.get(Kind::Activity).is_none())
    }
    pub fn write(
        &mut self,
        db: &Backend,
        head: &Head,
        m: &Manifest,
        pending: &mut super::membership::Pending,
    ) -> Result<Blob> {
        #[cfg(test)]
        if self.full_control {
            ensure!(
                self.roots.version == 0,
                "cannot switch a persistent database to full manifests"
            );
            return m.store(db);
        }
        m.validate_parts()?;
        let mut roots = self.roots.clone();
        roots.version = m.version;
        roots.time = u64::try_from(chrono::Utc::now().timestamp_micros())?
            .max(roots.time.checked_add(1).context("timestamp overflow")?);
        let mut history = Changes::new();
        if let Some(mut parent) = head.root.clone() {
            for v in (head.oldest.max(1)..=head.version).rev() {
                let mut r = Vec::with_capacity(56);
                wire::reference(&mut r, &parent)?;
                history.insert(version_key(v, self.roots.time), Some(r.into()));
                if !self.migrate || v == head.oldest.max(1) {
                    break;
                }
                parent = Loaded::load(db, &parent, v)?
                    .parent()
                    .context("broken history")?;
            }
        }
        let mut graphs = Changes::new();
        let mut parts = Changes::new();
        if let Some(r) = &self.restore {
            roots.charge = r.charge;
            for kind in [Kind::Parts, Kind::Graphs, Kind::Activity, Kind::Projections] {
                roots.pages[kind.slot()] = r.get(kind)
            }
        } else {
            if self.repack {
                roots.pages[Kind::Parts as usize] = None;
                roots.pages[Kind::Graphs as usize] = None;
                roots.charge = 0;
            } else {
                for g in &self.old_graphs {
                    graphs.insert(Bytes::copy_from_slice(g.as_bytes()), None);
                }
            }
            for g in &m.graphs {
                let key = Bytes::copy_from_slice(g.as_bytes());
                if graphs.remove(&key).is_none() {
                    graphs.insert(key, Some(Bytes::new()));
                }
            }
            let mut removed = self.old_ids.clone();
            for p in &m.parts {
                let id = if let Some(id) = p.tree_id {
                    ensure!(removed.remove(&id), "invalid existing ID");
                    if !p.dirty && !self.repack {
                        continue;
                    }
                    id
                } else {
                    roots.last_id = roots.last_id.checked_add(1).context("part ID overflow")?;
                    roots.last_id
                };
                parts.insert(
                    Bytes::copy_from_slice(&id.to_be_bytes()),
                    Some(part_bytes(p, &m.graphs)?),
                );
            }
            for id in removed.into_iter().filter(|_| !self.repack) {
                parts.insert(Bytes::copy_from_slice(&id.to_be_bytes()), None);
            }
        }
        let mut receipts = Changes::new();
        for (id, r) in &m.receipts {
            receipts.insert(Bytes::from(hex::decode(id)?), Some(receipt_bytes(r)?));
        }
        if pending.baseline {
            roots.pages[Kind::Activity as usize] = None;
        }
        let mut writer = Builder::new(db, &mut self.cache, roots);
        // Membership can seal the current pack and rotate its ID. Write all
        // top-level roots after that boundary so relative page IDs stay valid.
        pending.write(&mut writer)?;
        writer.apply(
            Kind::Projections,
            std::mem::take(&mut self.projections),
            None,
        )?;
        writer.apply(Kind::Parts, parts, None)?;
        writer.apply(Kind::Graphs, graphs, None)?;
        writer.apply(Kind::Receipts, receipts, None)?;
        writer.apply(
            Kind::History,
            history,
            (head.oldest > 1).then(|| version_key(head.oldest, 0)),
        )?;
        writer.store()
    }
}

/// Mark physical pack keys, including pages shared with a retired version.
/// Old snapshot roots never keep their obsolete history or receipts alive.
pub(super) fn mark(db: &Backend, head: &Head, candidates: &mut HashSet<String>) -> Result<()> {
    let Some(root) = &head.root else {
        return Ok(());
    };
    candidates.remove(&root.name);
    let mut cache = Cache::default();
    let data = cache.load(db, root)?;
    let first = head.oldest.max(1);
    if !data.starts_with(MAGIC) {
        let mut m = Loaded::decode(data, head.version)?;
        m.keep(candidates);
        for version in (first..head.version).rev() {
            let blob = m.parent().context("broken history")?;
            candidates.remove(&blob.name);
            m = Loaded::load(db, &blob, version)?;
            m.keep(candidates);
        }
        return Ok(());
    }
    let roots = Roots::read(&data, root, head.version)?;
    let mut seen = HashSet::<Page>::new();
    let mut versions = Vec::new();
    cache.visit(
        db,
        Kind::History,
        roots.get(Kind::History),
        &mut seen,
        &mut |k, v| {
            let n = number(&k);
            if n >= first {
                ensure!(
                    n == first + versions.len() as u64 && n < head.version,
                    "non-contiguous history"
                );
                versions.push((n, number(&k[8..]), wire::read_ref(&mut v.as_ref())?));
            }
            Ok(())
        },
    )?;
    ensure!(
        versions.len() as u64 == head.version - first,
        "incomplete version index"
    );
    cache.visit(
        db,
        Kind::Receipts,
        roots.get(Kind::Receipts),
        &mut seen,
        &mut |_, _| Ok(()),
    )?;
    let mut mark_catalog =
        |cache: &mut Cache, r: &Roots, candidates: &mut HashSet<String>| -> Result<()> {
            super::membership::mark(db, cache, r.get(Kind::Activity), &mut seen)?;
            cache.visit(
                db,
                Kind::Projections,
                r.get(Kind::Projections),
                &mut seen,
                &mut |k, v| {
                    candidates.remove(&super::projection::object_name(&k, &v)?);
                    Ok(())
                },
            )?;
            cache.visit(
                db,
                Kind::Graphs,
                r.get(Kind::Graphs),
                &mut seen,
                &mut |_, _| Ok(()),
            )?;
            cache.visit(
                db,
                Kind::Parts,
                r.get(Kind::Parts),
                &mut seen,
                &mut |_, v| {
                    let (p, _, _) = parse_part(v)?;
                    candidates.remove(&wire::key(&p));
                    Ok(())
                },
            )
        };
    mark_catalog(&mut cache, &roots, candidates)?;
    for (n, t, blob) in versions {
        candidates.remove(&blob.name);
        let b = cache.load(db, &blob)?;
        if t == 0 {
            Loaded::decode(b, n)?.keep(candidates);
        } else {
            let r = Roots::read(&b, &blob, n)?;
            ensure!(r.time == t, "incorrect version timestamp");
            mark_catalog(&mut cache, &r, candidates)?;
        }
    }
    for page in seen {
        candidates.remove(&page.name());
    }
    Ok(())
}

#[cfg(test)]
mod packed_tests {
    use super::*;
    use crate::tx::Database;

    #[test]
    fn packed_offset_block_is_exact_and_rejects_corruption() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Database::local(temp.path())?;
        let mut tx = db.begin("stage")?;
        tx.apply("INSERT DATA { <urn:s> <urn:p> 1 }")?;
        tx.apply("INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1, 2 } }")?;
        let loose = part_bytes(&tx.work.parts[1], &tx.work.graphs)?;
        assert!(parse_part(loose.clone())?.2.is_none());
        assert!(tx.pack(4096)?);
        let packed = part_bytes(&tx.work.parts[1], &tx.work.graphs)?;
        assert_eq!(packed.len(), loose.len() + 8);
        assert_eq!(u32::from_le_bytes(packed[..4].try_into()?), PACKED | 48);
        let (pin, c, extent) = parse_part(packed.clone())?;
        let e = extent.unwrap();
        assert_eq!(u64::from(e.offset), tx.work.parts[0].segment.bytes);
        assert_eq!(u64::from(e.total - e.offset), c.segment_bytes(0));
        assert_eq!(pin.as_ptr(), packed[12..].as_ptr());
        assert_eq!(&packed[60..], &loose[52..]);
        for n in [0, 3, 4, 7, 8, 11, 12, 59, 60, packed.len() - 1] {
            assert!(parse_part(packed.slice(..n)).is_err());
        }
        for (i, n) in [
            (4, u32::MAX),
            (8, e.total - 1),
            (8, u32::MAX),
            (0, PACKED | 49),
        ] {
            let mut corrupted = packed.to_vec();
            corrupted[i..i + 4].copy_from_slice(&n.to_le_bytes());
            assert!(parse_part(corrupted.into()).is_err());
        }
        Ok(())
    }

    #[test]
    fn selective_pack_allows_gaps_but_rejects_overlaps_and_mixed_pins() {
        let part = |offset, total, hash: &'static [u8]| {
            (b"key".as_slice(), hash, 10, Some(Extent { offset, total }))
        };
        let first = part(1, 40, b"x");
        assert!(packing::directory([first, part(30, 40, b"x")].into_iter()).is_ok());
        for bad in [part(10, 40, b"x"), part(20, 41, b"x"), part(20, 40, b"y")] {
            assert!(packing::directory([first, bad].into_iter()).is_err());
        }
    }
}
