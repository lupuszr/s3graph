use super::{Masks, backend::*, batch::Batch, history::State};

use crate::{
    format::{Catalog, Codec, Row, Segment, object},
    predicates::{PredicateBuilder, PredicateIndex, PredicateMode},
    reader::{Policy, Reader},
    store::Store,
    writer::{self, Writer},
};
use anyhow::{Context, Result, ensure};
use bytes::{BufMut, Bytes, BytesMut};
use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::Arc,
};

pub(super) enum Dedup<'a> {
    Segments(std::collections::HashSet<[u8; 32]>),
    Indexed(&'a mut State),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Blob {
    pub name: String,
    pub bytes: u64,
    pub digest: String,
}
impl Blob {
    pub(super) fn validate(&self, prefix: &str) -> Result<()> {
        ensure!(
            matches_key(&self.name, prefix)
                && self.bytes > 0
                && self.digest.len() == 64
                && self.digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid immutable reference"
        );
        Ok(())
    }
    pub fn load(&self, backend: &Backend, limit: usize) -> Result<Bytes> {
        ensure!(self.bytes <= limit as u64);
        let (b, _) = backend
            .read(&self.name, self.bytes as usize)?
            .context("missing immutable object")?;
        ensure!(
            b.len() as u64 == self.bytes && sha(&b) == self.digest,
            "immutable object digest mismatch"
        );
        Ok(b)
    }
    fn prepare(prefix: &str, bytes: &[u8]) -> Self {
        Self {
            name: unique(prefix),
            bytes: bytes.len() as u64,
            digest: sha(bytes),
        }
    }
    pub(super) fn write(backend: &Backend, prefix: &str, bytes: Bytes) -> Result<Self> {
        let len = bytes.len();
        let blob = Self::prepare(prefix, &bytes);
        let verified = backend.put_immutable(&blob, bytes)?;
        if prefix == VERSION && !verified {
            blob.load(backend, len)?;
        }
        Ok(blob)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Head {
    #[serde(skip)]
    pub tail: super::head_log::Tail,
    pub format: String,
    pub version: u64,
    pub oldest: u64,
    pub root: Option<Blob>,
    pub fence: String,
}
impl Default for Head {
    fn default() -> Self {
        Self {
            format: "s3graph-head-1".to_owned(),
            tail: Default::default(),
            version: 0,
            oldest: 0,
            root: None,
            fence: unique(""),
        }
    }
}
impl Head {
    pub fn read(backend: &Backend) -> Result<(Self, Option<String>)> {
        let Some((body, tag)) = backend.read(HEAD, super::head_log::MAX_HEAD)? else {
            return Ok((Self::default(), None));
        };
        Ok((Self::validated(&body)?, Some(tag)))
    }
    pub(super) fn validated(body: &[u8]) -> Result<Self> {
        let head = Self::decode(body)?;
        ensure!(
            head.format == "s3graph-head-1"
                && head.oldest <= head.version
                && head.root.is_none() == (head.version == 0)
                && matches_key(&head.fence, ""),
            "invalid HEAD"
        );
        if let Some(blob) = &head.root {
            blob.validate(VERSION)?
        }
        Ok(head)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub version: u64,
    pub intent: String,
}
// The graph in a moved dictionary is immutable. Each move also creates
// a distinct occurrence so older observed removals cannot follow the blob.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Origin {
    pub graph: Arc<str>,
    pub occurrence: [u8; 16],
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Part {
    #[serde(skip)]
    pub origin: Option<Arc<Origin>>,
    #[serde(skip)]
    pub staged: bool,
    #[serde(skip)]
    pub tree_id: Option<u64>,
    #[serde(skip)]
    pub dirty: bool,
    #[serde(skip)]
    pub extent: Option<super::packing::Extent>,
    pub blob: Blob,
    pub segment: Segment,
    pub(super) index: Option<PredicateIndex>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub deleted: BTreeSet<Row>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Manifest {
    // Transaction-private buffers. Never serialized into a catalog.
    #[serde(skip)]
    pub buffered: BTreeMap<String, Bytes>,
    pub version: u64,
    pub parent: Option<Blob>,
    pub graphs: Vec<String>,
    pub parts: Vec<Part>,
    pub receipts: BTreeMap<String, Receipt>,
}

pub(super) fn object_index(name: &str) -> Result<usize> {
    let i = name
        .strip_suffix(".bin")
        .context("unknown segment")?
        .parse::<usize>()?;
    ensure!(name == object(i));
    Ok(i)
}
struct Objects {
    lease: Arc<Lease>,
    keys: Vec<String>,
    buffered: BTreeMap<String, Bytes>,
}
impl Store for Objects {
    fn get(&self, name: &str, offset: u64, len: usize, total: u64) -> Result<Bytes> {
        Ok(self.get_range(name, offset, len, total)?.into_bytes())
    }
    fn get_range(
        &self,
        name: &str,
        offset: u64,
        len: usize,
        total: u64,
    ) -> Result<crate::store::ReadRange> {
        let i = object_index(name)?;
        let key = self.keys.get(i).context("unknown segment")?;
        if let Some(bytes) = self.buffered.get(key) {
            ensure!(total == bytes.len() as u64);
            crate::store::validate(offset, len, total)?;
            let start = usize::try_from(offset)?;
            return Ok(bytes.slice(start..start + len).into());
        }
        self.lease.backend.rdf_range(key, offset, len, total)
    }
    fn cached_subrange(
        &self,
        name: &str,
        offset: u64,
        n: usize,
        total: u64,
    ) -> Option<crate::store::ReadRange> {
        let key = self.keys.get(object_index(name).ok()?)?;
        if self.buffered.contains_key(key) {
            return None;
        }
        self.lease.backend.cached_subrange(key, offset, n, total)
    }
    fn remote(&self) -> bool {
        self.lease.backend.remote()
    }
}

impl Manifest {
    pub(super) fn legacy(b: &[u8], version: u64) -> Result<Self> {
        let mut decoder = ZlibDecoder::new(b);
        let mut buf = Vec::new();
        decoder.by_ref().take(64 << 20).read_to_end(&mut buf)?;
        ensure!(
            buf.len() < 64 << 20 && decoder.total_in() == b.len() as u64,
            "invalid version length"
        );
        let m: Self = serde_json::from_slice(&buf)?;
        ensure!(
            version > 0 && m.version == version && m.parent.is_some() == (version > 1),
            "broken history"
        );
        if let Some(p) = &m.parent {
            p.validate(VERSION)?
        }
        m.validate_parts()?;
        writer::validate_catalog(&m.catalog())?;
        Ok(m)
    }
    #[cfg(test)]
    pub fn store(&self, backend: &Backend) -> Result<Blob> {
        Blob::write(backend, VERSION, super::wire::encode(self)?.into())
    }
    pub(super) fn validate_parts(&self) -> Result<()> {
        let mut expanded = crate::catalog::MAX_EXPANDED;
        for p in &self.parts {
            p.blob.validate(DATA)?;
            if let Some(extent) = p.extent {
                extent.validate(p.segment.bytes)?;
                ensure!(u64::from(extent.total) == p.blob.bytes, "bad pack size");
            } else {
                ensure!(p.segment.bytes == p.blob.bytes, "bad loose segment size");
            }
            ensure!(
                p.segment.sections.len() == 1
                    && p.segment.placement.is_none()
                    && p.deleted.len() as u64 <= p.segment.sections[0].triples,
                "invalid part"
            );
            if let Some(index) = &p.index {
                ensure!(index.mode == PredicateMode::Local);
                index.validate(1)?;
                // A version must fit the writer's per-part expansion budget
                // on reopen, including strings shared by multiple postings.
                for (key, _) in &index.entries {
                    expanded = expanded
                        .checked_sub(key.len() + 8)
                        .context("predicate expansion budget")?;
                }
                for key in index.frequencies.keys() {
                    expanded = expanded
                        .checked_sub(key.len() + 36)
                        .context("statistics expansion budget")?;
                }
            }
        }
        Ok(())
    }
    pub fn graph(&mut self, iri: &str) -> Result<Option<u32>> {
        if iri.is_empty() {
            return Ok(None);
        }
        if let Some(i) = self.graphs.iter().position(|g| g == iri) {
            return Ok(Some(i.try_into()?));
        }
        let id = self.graphs.len().try_into()?;
        self.graphs.push(iri.to_owned());
        Ok(Some(id))
    }
    pub fn catalog(&self) -> Catalog {
        let mut catalog = Catalog::new(Codec::AdaptiveV1, false);
        catalog.graphs.clone_from(&self.graphs);
        catalog.segments = self.parts.iter().map(|p| p.segment.clone()).collect();
        // A removed graph can change all ordinals. Merge section-local
        // postings only after establishing this version's logical order.
        catalog.predicate_index =
            crate::predicates::merge(self.parts.iter().map(|p| p.index.as_ref()));
        catalog
    }
    pub fn reader(&self, lease: Arc<Lease>) -> Result<Reader> {
        let mut catalog = self.catalog();
        let keys = if self.parts.iter().any(|p| p.extent.is_some()) {
            let (layout, first) = super::packing::directory(self.parts.iter().map(|p| {
                (
                    p.blob.name.as_bytes(),
                    p.blob.digest.as_bytes(),
                    p.segment.bytes,
                    p.extent,
                )
            }))?;
            layout.apply(&mut catalog);
            first
                .into_iter()
                .map(|i| self.parts[i].blob.name.clone())
                .collect()
        } else {
            self.parts.iter().map(|p| p.blob.name.clone()).collect()
        };
        let backend = lease.backend.clone();
        let mut rd = Reader::new(
            catalog,
            Box::new(Objects {
                lease,
                keys,
                buffered: self.buffered.clone(),
            }),
            Policy::default(),
        )?;
        backend.configure_reader(&mut rd);
        for (i, part) in self.parts.iter().enumerate() {
            if let Some(origin) = &part.origin {
                rd.dictionary_graphs.insert(i, origin.graph.clone());
            }
        }
        rd.deleted = Masks::Owned(
            self.parts
                .iter()
                .enumerate()
                .filter(|(_, p)| !p.deleted.is_empty())
                .map(|(i, p)| ((i, 0), p.deleted.clone()))
                .collect(),
        );
        Ok(rd)
    }
    /// Encode graph-local sections directly into the uncommitted object's
    /// buffer. A fresh Writer per graph keeps every pin segment-relative.
    pub fn append<G: AsRef<str>, T: AsRef<str> + Ord + std::hash::Hash>(
        &mut self,
        backend: &Backend,
        groups: impl IntoIterator<Item = (G, Batch<T>)>,
        target: u32,
        dedup: Dedup<'_>,
        activity: &mut super::membership::Pending,
    ) -> Result<(u64, u64)> {
        self.append_sorted(
            backend,
            groups.into_iter().map(|(graph, batch)| {
                let (terms, rows) = batch.finish();
                Ok((graph, terms, rows))
            }),
            target,
            dedup,
            activity,
        )
    }

    pub fn append_sorted<G: AsRef<str>, T: AsRef<str>>(
        &mut self,
        backend: &Backend,
        groups: impl IntoIterator<Item = Result<(G, Vec<T>, Vec<Row>)>>,
        target: u32,
        mut dedup: Dedup<'_>,
        activity: &mut super::membership::Pending,
    ) -> Result<(u64, u64)> {
        let mut skipped = 0;
        let mut filtered = 0;
        let mut data = BytesMut::new();
        let mut pending = Vec::new();
        for group in groups {
            let (graph, mut terms, mut rows) = group?;
            if rows.is_empty() {
                continue;
            }
            let graph = graph.as_ref();
            if let Dedup::Indexed(state) = &mut dedup {
                filtered +=
                    activity.filter(backend, state.membership(), graph, &mut terms, &mut rows)?;
                if rows.is_empty() {
                    continue;
                }
            }
            let graph_id = self.graph(graph)?;
            let start = data.len();
            let mut builder = PredicateBuilder::new(PredicateMode::Local);
            let mut writer = Writer::new((&mut data).writer(), Default::default())
                .with_local_ibf()
                .with_predicates(&mut builder);
            let section = writer.write_sorted(graph, &terms, &mut rows)?;
            let bytes = writer.finish()?.objects_bytes;
            ensure!(bytes == (data.len() - start) as u64, "bad segment size");
            if let Dedup::Segments(existing) = &dedup
                && !existing.is_empty()
                && existing.contains(&super::dedup::identity(graph, bytes, (&section).into()))
            {
                data.truncate(start);
                skipped += bytes;
                continue;
            }
            // write_sorted restores SPO orientation even though it sorts each
            // index in turn. Reuse canonical terms before dropping the batch.
            if !activity.physical_only {
                activity.section(graph, &terms, rows, true)?;
            }
            let mut single = Catalog::new(Codec::AdaptiveV1, false);
            single.segments.push(Segment {
                graph_id,
                placement: None,
                bytes,
                sections: vec![section],
            });
            builder.finish(&mut single)?;
            // Compressed size is only known now. Split off the preceding
            // whole segments without copying or re-encoding the last one.
            if start > 0 && data.len() > target as usize {
                self.stage(backend, data.split_to(start).freeze(), &mut pending)?;
            }
            pending.push((single.segments.pop().unwrap(), single.predicate_index));
            if data.len() >= target as usize {
                self.stage(backend, data.split().freeze(), &mut pending)?;
            }
        }
        if !pending.is_empty() {
            self.stage(backend, data.freeze(), &mut pending)?;
        }
        Ok((skipped, filtered))
    }
    fn stage(
        &mut self,
        backend: &Backend,
        data: Bytes,
        pending: &mut Vec<(Segment, Option<PredicateIndex>)>,
    ) -> Result<()> {
        let packed = pending.len() > 1;
        let blob = Blob::prepare(DATA, &data);
        // Bound deferred payloads even for long multi-operation requests.
        let staged = if backend.publication.parallel_uploads
            // A short prefix split off a much larger encoding still owns
            // its backing allocation. Do not retain those shared slices.
            && data.is_unique()
            && self.buffered.len() < 8
            && data.len() + self.buffered.values().map(Bytes::len).sum::<usize>() <= 8 << 20
        {
            self.buffered.insert(blob.name.clone(), data);
            false
        } else {
            !backend.put_immutable(&blob, data)?
        };
        let mut offset = 0u64;
        for (segment, index) in pending.drain(..) {
            let extent = if packed {
                Some(super::packing::Extent {
                    offset: offset.try_into()?,
                    total: blob.bytes.try_into()?,
                })
            } else {
                None
            };
            offset += segment.bytes;
            self.parts.push(Part {
                origin: None,
                staged,
                extent,
                tree_id: None,
                dirty: true,
                blob: blob.clone(),
                segment,
                index,
                deleted: BTreeSet::new(),
            });
        }
        ensure!(offset == blob.bytes, "bad object size");
        Ok(())
    }
}
