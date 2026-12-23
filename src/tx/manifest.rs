use super::{Masks, backend::*};
use crate::{
    format::{Catalog, Codec, Row, Segment, object},
    predicates::{PredicateBuilder, PredicateIndex, PredicateMode},
    reader::{Policy, Reader},
    store::Store,
    writer::{self, Writer},
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::Arc,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    pub(super) fn write(backend: &Backend, prefix: &str, bytes: &[u8]) -> Result<Self> {
        let blob = Self {
            name: unique(prefix),
            bytes: bytes.len() as u64,
            digest: sha(bytes),
        };
        ensure!(
            backend.put(&blob.name, bytes, None)?,
            "immutable key collision"
        );
        if prefix == VERSION {
            blob.load(backend, bytes.len())?;
        }
        Ok(blob)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Head {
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
            version: 0,
            oldest: 0,
            root: None,
            fence: unique(""),
        }
    }
}
impl Head {
    pub fn read(backend: &Backend) -> Result<(Self, Option<String>)> {
        let Some((body, tag)) = backend.read(HEAD, 4096)? else {
            return Ok((Self::default(), None));
        };
        let head = Self::decode(&body)?;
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
        Ok((head, Some(tag)))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub version: u64,
    pub intent: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Part {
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
}
impl Store for Objects {
    fn get(&self, name: &str, offset: u64, len: usize, total: u64) -> Result<Bytes> {
        let i = object_index(name)?;
        self.lease.backend.range(
            self.keys.get(i).context("unknown segment")?,
            offset,
            len,
            total,
        )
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
        Blob::write(backend, VERSION, &super::wire::encode(self)?)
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
        let mut rd = Reader::new(
            catalog,
            Box::new(Objects { lease, keys }),
            Policy::default(),
        )?;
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
    pub fn append(
        &mut self,
        backend: &Backend,
        graph: &str,
        triples: BTreeSet<[String; 3]>,
    ) -> Result<()> {
        let graph_id = self.graph(graph)?;
        if triples.is_empty() {
            return Ok(());
        }
        let terms: Vec<_> = triples
            .iter()
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        ensure!(
            terms.iter().all(|t| t.len() < 65535),
            "term exceeds dictionary contract"
        );
        let mut rows: Vec<_> = triples
            .into_iter()
            .map(|row| row.map(|t| terms.binary_search(&t).unwrap() as u32))
            .collect();
        let mut builder = PredicateBuilder::new(PredicateMode::Local);
        let mut data = Vec::new();
        let mut writer = Writer::new(&mut data, Default::default()).with_predicates(&mut builder);
        let section = writer.memory(graph, &terms, &mut rows)?;
        writer.finish()?;
        let segment = Segment {
            graph_id,
            placement: None,
            bytes: data.len() as u64,
            sections: vec![section],
        };
        let mut single = Catalog::new(Codec::AdaptiveV1, false);
        single.segments.push(segment.clone());
        builder.finish(&mut single)?;
        let blob = Blob::write(backend, DATA, &data)?;
        self.parts.push(Part {
            staged: true,
            extent: None,
            tree_id: None,
            dirty: true,
            blob,
            segment,
            index: single.predicate_index,
            deleted: BTreeSet::new(),
        });
        Ok(())
    }
}
