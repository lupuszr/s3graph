//! Compact snapshot catalog. All variable records use byte offsets. Validated
//! views share the original Bytes and never require aligned native loads.
mod index;
mod section;
pub(crate) mod table;
use crate::{
    format::{self, Catalog, Codec, MAX_CATALOG_BYTES, ObjectRange, take},
    predicates::{Postings, PredicateMode},
    writer::{self, Anchor},
};
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use index::Index;
#[cfg(feature = "lateral")]
use index::Statistics;
use section::Record;
pub use section::SectionRef;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ops::{Deref, DerefMut},
    str::from_utf8,
    sync::{Arc, OnceLock},
};
use table::Table;

pub const MAGIC: &[u8; 8] = b"R226CAT1";
pub(crate) const COMPRESSED: &[u8; 8] = b"R226ZST1";
pub(crate) const MAX_EXPANDED: usize = 64 << 20;

/// Keep small catalogs directly addressable. Pay for one decode only when
/// it saves at least one eighth of the object or the raw object is too large.
pub(crate) fn finish(b: Vec<u8>) -> Result<Vec<u8>> {
    if b.len() < 1024 {
        return Ok(b);
    }
    let framed = compress(&b)?;
    if b.len() <= MAX_CATALOG_BYTES && framed.len() > b.len() * 7 / 8 {
        return Ok(b);
    }
    stored(framed)
}
fn stored(bytes: Vec<u8>) -> Result<Vec<u8>> {
    ensure!(
        bytes.len() <= MAX_CATALOG_BYTES,
        "stored metadata budget exceeded"
    );
    Ok(bytes)
}
fn compress(b: &[u8]) -> Result<Vec<u8>> {
    ensure!(b.len() < MAX_EXPANDED, "expanded metadata budget exceeded");
    let mut out = Vec::with_capacity(12 + zstd::zstd_safe::compress_bound(b.len()));
    out.extend(COMPRESSED);
    table::put(&mut out, b.len())?;
    let mut encoder = zstd::stream::write::Encoder::new(out, 1)?;
    std::io::Write::write_all(&mut encoder, b)?;
    Ok(encoder.finish()?)
}
pub(crate) fn unpack(b: Bytes) -> Result<Bytes> {
    ensure!(
        b.len() <= MAX_CATALOG_BYTES,
        "stored metadata budget exceeded"
    );
    if !b.starts_with(COMPRESSED) {
        return Ok(b);
    }
    let mut src = &b[8..];
    let n = table::number(&mut src)?;
    ensure!(
        n > 0 && n < MAX_EXPANDED,
        "expanded metadata budget exceeded"
    );
    ensure!(
        zstd::zstd_safe::find_frame_compressed_size(src).ok() == Some(src.len()),
        "invalid metadata frame"
    );
    let mut decoder = zstd::bulk::Decompressor::new()?;
    decoder.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(26))?;
    let out = decoder.decompress(src, n)?;
    ensure!(out.len() == n, "wrong metadata length");
    Ok(Bytes::from(out))
}
/// Encode a standalone catalog, excluding the external trust anchor.
pub fn encode(c: &Catalog) -> Result<Vec<u8>> {
    finish(encode_raw(c)?)
}
/// Raw CAT1 bytes, before applying the stored-object budget.
pub fn encode_raw(c: &Catalog) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_body(&mut out, c)?;
    Ok(out)
}
/// Force a single Zstd frame, including on small catalogs.
pub fn encode_zstd(c: &Catalog) -> Result<Vec<u8>> {
    stored(compress(&encode_raw(c)?)?)
}
pub(crate) fn write_body(out: &mut Vec<u8>, c: &Catalog) -> Result<()> {
    writer::validate_catalog(c)?;
    out.extend(MAGIC);
    out.push(u8::from(c.format == format::PACKED_CATALOG));
    out.push(match c.codec {
        Codec::Raw => 0,
        Codec::PackedV1 => 1,
        Codec::AdaptiveV1 => 2,
    });
    out.push(c.alignment);
    let flag = if c
        .predicate_index
        .as_ref()
        .is_some_and(|v| !v.values.is_empty())
    {
        128
    } else {
        0
    };
    let compact = c.predicate_index.as_ref().is_some_and(index::compact);
    out.push(
        flag | if compact { 32 } else { 0 }
            | if c.ibf.is_empty() { 0 } else { 64 }
            | match c.predicate_index.as_ref().map(|idx| idx.mode) {
                None => 0,
                Some(PredicateMode::Presence) => 1,
                Some(PredicateMode::Local) => 2,
                Some(PredicateMode::Frequent) => 3,
                Some(PredicateMode::BloomV1) => 4,
                Some(PredicateMode::Off) => bail!("invalid index mode"),
            },
    );
    table::write(out, c.graphs.iter(), |out, g| {
        out.extend(g.as_bytes());
        Ok(())
    })?;
    table::put(out, c.objects.len())?;
    for n in &c.objects {
        out.extend(n.to_le_bytes());
    }
    table::write(out, c.segments.iter(), section::write)?;
    if let Some(idx) = &c.predicate_index {
        index::write(out, idx, compact)?;
    }
    if !c.ibf.is_empty() {
        table::put_block(out, &c.ibf)?;
    }
    ensure!(out.len() < MAX_EXPANDED, "expanded catalog budget exceeded");
    Ok(())
}

struct Binary {
    ibf: Bytes,
    packed: bool,
    codec: Codec,
    alignment: u8,
    graphs: Table,
    objects: Bytes,
    segments: Table,
    index: Option<Index>,
    len: usize,
}
impl Binary {
    fn parse(b: Bytes) -> Result<Self> {
        ensure!(
            b.len() < MAX_EXPANDED && b.starts_with(MAGIC),
            "invalid catalog header"
        );
        let mut src = &b[8..];
        let [layout, codec, alignment, mode] = take(&mut src)?;
        ensure!(layout <= 1 && matches!(alignment, 1 | 8), "invalid layout");
        let codec = match codec {
            0 => Codec::Raw,
            1 => Codec::PackedV1,
            2 => Codec::AdaptiveV1,
            _ => bail!("invalid codec"),
        };
        let graphs = Table::read(&b, &mut src)?;
        let mut names = HashSet::new();
        for g in graphs.rows().iter() {
            ensure!(
                names.insert(oxrdf::NamedNodeRef::new(from_utf8(g)?)?),
                "duplicate graph"
            );
        }
        drop(names);
        let count = table::number(&mut src)?;
        ensure!(layout == 1 || count == 0, "unexpected object table");
        let objects = b.slice_ref(
            src.split_off(..count.checked_mul(8).context("object overflow")?)
                .context("short object table")?,
        );
        let segments = Table::read(&b, &mut src)?;
        let mut cat = Self {
            ibf: Bytes::new(),
            packed: layout == 1,
            codec,
            alignment,
            graphs,
            objects,
            segments,
            index: None,
            len: b.len(),
        };
        let (mut id, mut offset, mut total) = (0, 0, 0usize);
        for row in cat.segments.rows().iter() {
            let seg = Record::read(row, cat.packed)?;
            ensure!(
                seg.graph.is_none_or(|g| (g as usize) < cat.graphs.len()),
                "invalid graph ID"
            );
            seg.validate()?;
            total = total
                .checked_add(seg.sections.len())
                .context("section overflow")?;
            if let Some(p) = seg.placement {
                ensure!(
                    (p.object_id as usize) == id && p.offset == offset && id < count,
                    "invalid placement"
                );
                offset = offset.checked_add(seg.bytes).context("object overflow")?;
                let len = cat.object_len(id);
                ensure!(offset <= len, "segment exceeds object");
                if offset == len {
                    id += 1;
                    offset = 0;
                }
            }
        }
        ensure!(offset == 0 && id == count, "incomplete object coverage");
        if mode & !64 != 0 {
            let values = mode & 128 != 0;
            let compact = mode & 32 != 0;
            let mode = match mode & 31 {
                1 => PredicateMode::Presence,
                2 => PredicateMode::Local,
                3 => PredicateMode::Frequent,
                4 => PredicateMode::BloomV1,
                _ => bail!("invalid predicate mode"),
            };
            cat.index = Some(Index::read(&b, &mut src, mode, total, values, compact)?);
        }
        if mode & 64 != 0 {
            cat.ibf = b.slice_ref(table::block(&mut src)?);
            ensure!(!cat.ibf.is_empty(), "empty IBF directory");
        }
        ensure!(src.is_empty(), "trailing catalog bytes");
        Ok(cat)
    }
    fn object_len(&self, i: usize) -> u64 {
        u64::from_le_bytes(self.objects.as_chunks::<8>().0[i])
    }
    fn segment(&self, i: usize) -> Record<'_> {
        Record::read(self.segments.at(i), self.packed).expect("validated segment")
    }
    fn owned(&self) -> Catalog {
        let mut c = Catalog::new(self.codec, self.alignment == 8);
        c.ibf = self.ibf.clone();
        if self.packed {
            c.format = format::PACKED_CATALOG.to_owned();
        }
        c.objects = self
            .objects
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| u64::from_le_bytes(*b))
            .collect();
        c.graphs = self
            .graphs
            .rows()
            .iter()
            .map(|g| from_utf8(g).unwrap().to_owned())
            .collect();
        c.segments = (0..self.segments.len())
            .map(|i| self.segment(i).owned())
            .collect();
        c.predicate_index = self.index.as_ref().map(Index::owned);
        c
    }
}

/// A transaction can expose only some segments of each physical object.
#[derive(Default)]
pub(crate) struct Layout {
    pub placements: Vec<format::Placement>,
    pub sizes: Vec<u64>,
}
impl Layout {
    pub(crate) fn apply(&self, c: &mut Catalog) {
        c.format = format::PACKED_CATALOG.to_owned();
        c.objects.clone_from(&self.sizes);
        for (s, p) in c.segments.iter_mut().zip(&self.placements) {
            s.placement = Some(*p);
        }
    }
}

/// A tree snapshot borrows each segment catalog directly from its leaf.
/// Wire graph IDs are local to the leaf. The numeric routing directory is
/// private to this reader, so removing a graph never renumbers old leaves.
pub(crate) struct Shards {
    graphs: Vec<Bytes>,
    parts: Vec<(Option<u32>, Binary)>,
    layout: Option<Layout>,
    routes: OnceLock<Arc<crate::routing::GraphIndex>>,
    ibf_checks: Option<IbfChecks>,
}
// Shared only by clones of these exact immutable catalog shards. DerefMut
// detaches the shards. Section ordinals in other snapshots never alias.
struct IbfChecks {
    first: Box<[usize]>,
    cells: Box<[crate::reader::persistent::LocalCheck]>,
}
impl Shards {
    pub(crate) fn posting(&self, key: &str, i: usize) -> crate::predicates::Match {
        self.parts[i]
            .1
            .index
            .as_ref()
            .and_then(|index| index.lookup(key))
            .map_or(crate::predicates::Match::Maybe, |p| p.section(0))
    }
    #[cfg(feature = "lateral")]
    fn frequency(&self, key: &str, i: usize) -> Option<crate::predicates::Frequency> {
        let mut f = self.parts[i].1.index.as_ref()?.stats(key)?.find(0)?;
        f.0 = i as u32;
        Some(f)
    }
    fn owned(&self) -> Catalog {
        let mut c = Catalog::new(Codec::AdaptiveV1, false);
        c.graphs = self
            .graphs
            .iter()
            .map(|b| from_utf8(b).unwrap().to_owned())
            .collect();
        let mut indexes = Vec::new();
        for (graph, b) in &self.parts {
            let mut segment = b.segment(0).owned();
            segment.graph_id = *graph;
            c.segments.push(segment);
            indexes.push(b.index.as_ref().map(Index::owned));
        }
        c.predicate_index = crate::predicates::merge(indexes.iter().map(Option::as_ref));
        if let Some(layout) = &self.layout {
            layout.apply(&mut c);
        }
        c
    }
}
/// Use the accessors to keep the zero-copy view. Direct access to fields
/// through Deref lazily builds the editable Catalog for existing callers.
pub struct CatalogView {
    binary: Option<Binary>,
    shards: Option<Arc<Shards>>,
    owned: OnceLock<Catalog>,
}
impl From<Catalog> for CatalogView {
    fn from(c: Catalog) -> Self {
        Self {
            binary: None,
            shards: None,
            owned: OnceLock::from(c),
        }
    }
}
impl Deref for CatalogView {
    type Target = Catalog;
    fn deref(&self) -> &Catalog {
        self.owned.get_or_init(|| self.materialize())
    }
}
impl DerefMut for CatalogView {
    fn deref_mut(&mut self) -> &mut Catalog {
        let _ = Self::deref(self);
        self.binary = None;
        self.shards = None;
        self.owned.get_mut().unwrap()
    }
}
impl CatalogView {
    pub fn open(bytes: Bytes, anchor: &Anchor) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_CATALOG_BYTES
                && bytes.len() as u64 == anchor.bytes
                && hex::encode(Sha256::digest(&bytes)) == anchor.sha256,
            "bad catalog pin"
        );
        if bytes.starts_with(MAGIC) || bytes.starts_with(COMPRESSED) {
            Self::parse(unpack(bytes)?)
        } else {
            Ok(writer::legacy_catalog(&bytes)?.into())
        }
    }
    pub(crate) fn parse(bytes: Bytes) -> Result<Self> {
        Ok(Self {
            binary: Some(Binary::parse(bytes)?),
            shards: None,
            owned: OnceLock::new(),
        })
    }
    pub(crate) fn transaction_layout(&self) -> bool {
        self.binary.as_ref().is_some_and(|b| {
            !b.packed
                && b.codec == Codec::AdaptiveV1
                && b.alignment == 1
                && b.index
                    .as_ref()
                    .is_none_or(|i| i.mode == PredicateMode::Local)
        })
    }
    pub fn is_materialized(&self) -> bool {
        self.owned.get().is_some()
    }
    pub fn decoded_len(&self) -> Option<usize> {
        self.binary.as_ref().map(|b| b.len)
    }
    fn materialize(&self) -> Catalog {
        if let Some(parts) = &self.shards {
            parts.owned()
        } else {
            self.binary.as_ref().unwrap().owned()
        }
    }
    pub fn into_owned(mut self) -> Catalog {
        self.owned.take().unwrap_or_else(|| self.materialize())
    }
    pub(crate) fn assemble(
        graphs: Vec<Bytes>,
        catalogs: Vec<Self>,
        layout: Option<Layout>,
        verify_ibf_once: bool,
    ) -> Result<Self> {
        let mut parts = Vec::with_capacity(catalogs.len());
        for c in catalogs {
            ensure!(
                c.transaction_layout() && c.segment_count() == 1,
                "invalid segment catalog"
            );
            let b = c.binary.unwrap();
            let id = match b.segment(0).graph {
                Some(0) if b.graphs.len() == 1 => Some(
                    graphs
                        .binary_search_by(|x| x.as_ref().cmp(b.graphs.at(0)))
                        .ok()
                        .context("unregistered graph")? as u32,
                ),
                None if b.graphs.len() == 0 => None,
                _ => bail!("invalid local graph ID"),
            };
            parts.push((id, b));
        }
        let ibf_checks = verify_ibf_once.then(|| {
            let mut count = 0;
            let first = parts
                .iter()
                .map(|(_, b)| {
                    let start = count;
                    count += b.segment(0).sections.len();
                    start
                })
                .collect();
            let cells = (0..count).map(|_| Default::default()).collect();
            IbfChecks { first, cells }
        });
        Ok(Self {
            shards: Some(Arc::new(Shards {
                ibf_checks,
                graphs,
                parts,
                layout,
                routes: OnceLock::new(),
            })),
            binary: None,
            owned: OnceLock::new(),
        })
    }
    pub(crate) fn ibf_check(
        &self,
        i: usize,
        j: usize,
    ) -> Option<&crate::reader::persistent::LocalCheck> {
        let checks = self.shards.as_ref()?.ibf_checks.as_ref()?;
        Some(&checks.cells[checks.first[i] + j])
    }
    pub(crate) fn graph_index(&self) -> Arc<crate::routing::GraphIndex> {
        let build = || Arc::new(crate::routing::GraphIndex::new(self));
        match &self.shards {
            Some(s) => s.routes.get_or_init(build).clone(),
            None => build(),
        }
    }
    /// Only immutable assembled tree views can be shared. Each reader has
    /// its own lazy editable catalog, even after a caller uses DerefMut.
    pub(crate) fn share_parts(&self) -> Self {
        Self {
            shards: Some(self.shards.as_ref().expect("assembled catalog").clone()),
            binary: None,
            owned: OnceLock::new(),
        }
    }
    /// The decoded leaf buffers are accounted separately by the traversal.
    pub(crate) fn directory_bytes(&self) -> usize {
        let s = self.shards.as_ref().expect("assembled catalog");
        let layout = s.layout.as_ref().map_or(0, |l| {
            l.placements.capacity() * size_of::<format::Placement>()
                + l.sizes.capacity() * size_of::<u64>()
        });
        size_of::<Shards>()
            + s.ibf_checks.as_ref().map_or(0, |c| {
                size_of_val(c.first.as_ref()) + size_of_val(c.cells.as_ref())
            })
            + layout
            + s.graphs.capacity() * size_of::<Bytes>()
            + s.parts.capacity() * size_of::<(Option<u32>, Binary)>()
            + (2 * (s.graphs.len() + s.parts.len()) + 1) * size_of::<usize>()
    }
    pub(crate) fn part(
        &self,
        i: usize,
    ) -> (
        crate::format::Segment,
        Option<crate::predicates::PredicateIndex>,
    ) {
        let (id, b) = &self.shards.as_ref().expect("partitioned snapshot").parts[i];
        let mut segment = b.segment(0).owned();
        segment.graph_id = *id;
        (segment, b.index.as_ref().map(Index::owned))
    }
    pub fn graph_count(&self) -> usize {
        if let Some(s) = &self.shards {
            return s.graphs.len();
        }
        self.binary
            .as_ref()
            .map_or_else(|| self.graphs.len(), |b| b.graphs.len())
    }
    pub fn graph_name(&self, i: usize) -> &str {
        if let Some(s) = &self.shards {
            return from_utf8(&s.graphs[i]).unwrap();
        }
        match &self.binary {
            Some(b) => from_utf8(b.graphs.at(i)).unwrap(),
            None => &self.graphs[i],
        }
    }
    pub fn graph_names(&self) -> impl ExactSizeIterator<Item = &str> {
        (0..self.graph_count()).map(|i| self.graph_name(i))
    }
    pub(crate) fn ibf_directory(&self) -> &[u8] {
        if self.shards.is_some() {
            return &[];
        }
        self.binary
            .as_ref()
            .map_or_else(|| self.ibf.as_ref(), |b| b.ibf.as_ref())
    }
    pub fn segment_count(&self) -> usize {
        if let Some(s) = &self.shards {
            return s.parts.len();
        }
        self.binary
            .as_ref()
            .map_or_else(|| self.segments.len(), |b| b.segments.len())
    }
    pub fn segment_graph(&self, i: usize) -> Option<u32> {
        if let Some(s) = &self.shards {
            return s.parts[i].0;
        }
        match &self.binary {
            Some(b) => b.segment(i).graph,
            None => self.segments[i].graph_id,
        }
    }
    pub fn segment_bytes(&self, i: usize) -> u64 {
        if let Some(s) = &self.shards {
            return s.parts[i].1.segment(0).bytes;
        }
        match &self.binary {
            Some(b) => b.segment(i).bytes,
            None => self.segments[i].bytes,
        }
    }
    pub fn sections(&self, i: usize) -> impl ExactSizeIterator<Item = SectionRef<'_>> {
        let encoded = self
            .shards
            .as_ref()
            .map(|s| s.parts[i].1.segment(0).sections)
            .or_else(|| self.binary.as_ref().map(|b| b.segment(i).sections));
        let n = encoded.map_or_else(|| self.segments[i].sections.len(), |r| r.len());
        (0..n).map(move |j| match encoded {
            Some(rows) => SectionRef::parse(rows.at(j)).unwrap(),
            None => SectionRef::from(&self.segments[i].sections[j]),
        })
    }
    pub fn codec(&self) -> Codec {
        if self.shards.is_some() {
            return Codec::AdaptiveV1;
        }
        self.binary.as_ref().map_or_else(|| self.codec, |b| b.codec)
    }
    pub(crate) fn local_predicates(&self) -> Option<impl Iterator<Item = &str>> {
        let index = self.binary.as_ref()?.index.as_ref()?;
        (index.mode == PredicateMode::Local).then(|| index.terms())
    }
    pub fn predicate_summary(&self) -> Option<(PredicateMode, usize)> {
        if self.shards.is_some() {
            return self
                .deref()
                .predicate_index
                .as_ref()
                .map(|v| (v.mode, v.entries.len()));
        }
        match &self.binary {
            Some(b) => b.index.as_ref().map(|v| (v.mode, v.postings.len())),
            None => self
                .predicate_index
                .as_ref()
                .map(|v| (v.mode, v.entries.len())),
        }
    }
    pub(crate) fn lookup<'a>(&'a self, term: &'a str) -> Option<Postings<'a>> {
        if let Some(s) = &self.shards {
            return Some(Postings::Shards(s, term));
        }
        match &self.binary {
            Some(b) => b.index.as_ref()?.lookup(term),
            None => self.predicate_index.as_ref()?.lookup(term),
        }
    }
    #[cfg(feature = "lateral")]
    pub(crate) fn value_count(&self, i: usize, key: u64) -> Option<u64> {
        if let Some(s) = &self.shards {
            return s.parts[i].1.index.as_ref()?.value_count(0, key);
        }
        if let Some(b) = &self.binary {
            return b.index.as_ref()?.value_count(i as u32, key);
        }
        let values = &self.predicate_index.as_ref()?.values;
        let pos = values
            .binary_search_by_key(&(i as u32, key), |r| (r.0, r.1))
            .ok()?;
        Some(u64::from(values[pos].2))
    }
    #[cfg(feature = "lateral")]
    pub(crate) fn stats<'a>(&'a self, term: &'a str) -> Option<Statistics<'a>> {
        if let Some(s) = &self.shards {
            return Some(Statistics::Shards(s, term));
        }
        match &self.binary {
            Some(b) => b.index.as_ref()?.stats(term),
            None => Some(Statistics::Native(
                self.predicate_index.as_ref()?.frequencies.get(term)?,
            )),
        }
    }
    #[cfg(feature = "lateral")]
    pub(crate) fn has_stats(&self) -> bool {
        if let Some(s) = &self.shards {
            return s.parts.iter().any(|(_, p)| {
                p.index
                    .as_ref()
                    .is_some_and(|idx| idx.frequencies.len() > 0)
            });
        }
        match &self.binary {
            Some(b) => b.index.as_ref().is_some_and(|v| v.frequencies.len() > 0),
            None => self
                .predicate_index
                .as_ref()
                .is_some_and(|v| !v.frequencies.is_empty()),
        }
    }
    pub fn range(&self, i: usize, offset: u64, len: u64) -> Result<ObjectRange> {
        if let Some(s) = &self.shards {
            let p = &s.parts.get(i).context("unknown segment")?.1;
            let total = p.segment(0).bytes;
            ensure!(
                len > 0 && offset <= total && len <= total - offset,
                "range outside segment"
            );
            let (id, base, total) = if let Some(layout) = &s.layout {
                let placement = layout.placements[i];
                let id = placement.object_id as usize;
                (id, placement.offset, layout.sizes[id])
            } else {
                (i, 0, total)
            };
            return Ok(ObjectRange {
                id,
                start: base + offset,
                end: base + offset + len,
                total,
            });
        }
        let Some(b) = &self.binary else {
            return self.deref().range(i, offset, len);
        };
        ensure!(i < b.segments.len(), "unknown segment");
        let s = b.segment(i);
        ensure!(
            len > 0 && offset <= s.bytes && len <= s.bytes - offset,
            "range outside segment"
        );
        let (id, base, total) = match s.placement {
            Some(p) => (
                p.object_id as usize,
                p.offset,
                b.object_len(p.object_id as usize),
            ),
            None => (i, 0, s.bytes),
        };
        Ok(ObjectRange {
            id,
            start: base + offset,
            end: base + offset + len,
            total,
        })
    }
    pub fn object_count(&self) -> usize {
        if let Some(s) = &self.shards {
            return s.layout.as_ref().map_or(s.parts.len(), |l| l.sizes.len());
        }
        match &self.binary {
            Some(b) if b.packed => b.objects.len() / 8,
            Some(b) => b.segments.len(),
            None => self.object_sizes().len(),
        }
    }
}
