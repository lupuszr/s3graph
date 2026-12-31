//! Binary transaction metadata. A version ends in the same catalog used by
//! standalone reads. Only writers expand it into a mutable Manifest.
use super::{backend::*, manifest::*};
use crate::{
    catalog::{
        self, CatalogView,
        table::{self, Table},
    },
    format::{MAX_CATALOG_BYTES, Row, take},
    pack,
    predicates::{PredicateIndex, PredicateMode},
    reader::Reader,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::Arc,
};

const HEAD_MAGIC: &[u8; 8] = b"R226HDR1";
const VERSION_MAGIC: &[u8; 8] = b"R226TXN1";
const PART: usize = 16 + 32;
const RECEIPT: usize = 32 + 8 + 32;

pub(super) fn restore_indexes(parts: &mut [Part], index: Option<PredicateIndex>) -> Result<()> {
    // Restore section-local IDs only on the mutation path. Keep expansion
    // bounded when a long predicate key occurs in many segments.
    if let Some(idx) = index {
        ensure!(idx.mode == PredicateMode::Local);
        for p in parts.iter_mut() {
            p.index = Some(PredicateIndex {
                mode: PredicateMode::Local,
                entries: vec![],
                rare: None,
                frequencies: BTreeMap::new(),
                values: vec![],
            });
        }
        let mut budget = catalog::MAX_EXPANDED;
        for (term, list) in idx.entries {
            for pair in list.chunks_exact(2) {
                budget = budget
                    .checked_sub(term.len() + 8)
                    .context("predicate expansion budget")?;
                let index = parts[pair[0] as usize].index.as_mut().unwrap();
                index.entries.push((term.clone(), vec![0, pair[1]]));
            }
        }
        for (i, k, n) in idx.values {
            budget = budget
                .checked_sub(16)
                .context("statistics expansion budget")?;
            parts[i as usize]
                .index
                .as_mut()
                .unwrap()
                .values
                .push((0, k, n));
        }
        for (term, records) in idx.frequencies {
            for mut f in records {
                budget = budget
                    .checked_sub(term.len() + 36)
                    .context("statistics expansion budget")?;
                let index = parts[f.0 as usize].index.as_mut().unwrap();
                f.0 = 0;
                index.frequencies.insert(term.clone(), vec![f]);
            }
        }
    }
    Ok(())
}

pub(super) fn raw<const N: usize>(s: &str) -> Result<[u8; N]> {
    let mut b = [0; N];
    hex::decode_to_slice(s, &mut b)?;
    Ok(b)
}
pub(super) fn reference(out: &mut Vec<u8>, blob: &Blob) -> Result<()> {
    out.extend(raw::<16>(
        blob.name.strip_prefix(VERSION).context("bad version key")?,
    )?);
    out.extend(blob.bytes.to_le_bytes());
    out.extend(raw::<32>(&blob.digest)?);
    Ok(())
}
pub(super) fn read_ref(src: &mut &[u8]) -> Result<Blob> {
    let name = format!("{VERSION}{}", hex::encode(take::<16>(src)?));
    let bytes = u64::from_le_bytes(take(src)?);
    ensure!(
        bytes > 0 && bytes <= MAX_CATALOG_BYTES as u64,
        "invalid version size"
    );
    Ok(Blob {
        name,
        bytes,
        digest: hex::encode(take::<32>(src)?),
    })
}
impl Head {
    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        let mut b = HEAD_MAGIC.to_vec();
        b.extend(self.version.to_le_bytes());
        b.extend(self.oldest.to_le_bytes());
        b.extend(raw::<16>(&self.fence)?);
        if let Some(root) = &self.root {
            reference(&mut b, root)?;
        }
        self.tail.encode(b)
    }
    pub(super) fn decode(body: &[u8]) -> Result<Self> {
        let Some(mut src) = body.strip_prefix(HEAD_MAGIC) else {
            return Ok(serde_json::from_slice(body)?);
        };
        let version = u64::from_le_bytes(take(&mut src)?);
        let oldest = u64::from_le_bytes(take(&mut src)?);
        let fence = hex::encode(take::<16>(&mut src)?);
        let root = if version == 0 {
            None
        } else {
            Some(read_ref(&mut src)?)
        };
        ensure!(src.is_empty(), "trailing HEAD bytes");
        Ok(Self {
            version,
            oldest,
            fence,
            root,
            ..Default::default()
        })
    }
}

#[cfg(test)]
pub(super) fn encode(m: &Manifest) -> Result<Vec<u8>> {
    ensure!(
        m.version > 0
            && m.receipts.len() as u64 == m.version
            && m.parent.is_some() == (m.version > 1),
        "broken manifest chain"
    );
    m.validate_parts()?;
    let mut b = VERSION_MAGIC.to_vec();
    b.extend(m.version.to_le_bytes());
    if let Some(parent) = &m.parent {
        reference(&mut b, parent)?;
    }
    table::put(&mut b, m.receipts.len())?;
    for (id, r) in &m.receipts {
        ensure!((1..=m.version).contains(&r.version), "invalid receipt");
        b.extend(raw::<32>(id)?);
        b.extend(r.version.to_le_bytes());
        b.extend(raw::<32>(&r.intent)?);
    }
    table::write(&mut b, m.parts.iter(), |b, p| {
        b.extend(raw::<16>(
            p.blob.name.strip_prefix(DATA).context("bad data key")?,
        )?);
        b.extend(raw::<32>(&p.blob.digest)?);
        for row in &p.deleted {
            for x in row {
                b.extend(x.to_le_bytes());
            }
        }
        Ok(())
    })?;
    catalog::write_body(&mut b, &m.catalog())?;
    catalog::finish(b)
}

pub(super) fn key(part: &[u8]) -> String {
    format!("{DATA}{}", hex::encode(&part[..16]))
}
pub(super) fn mask(part: &[u8]) -> &[[u8; 12]] {
    part[PART..].as_chunks().0
}
fn receipt_version(b: &[u8; RECEIPT]) -> u64 {
    u64::from_le_bytes(b[32..40].try_into().unwrap())
}

pub(super) struct BinaryVersion {
    version: u64,
    parent: Option<Blob>,
    receipts: Bytes,
    parts: Table,
    catalog: CatalogView,
}
impl BinaryVersion {
    fn parse(bytes: Bytes, version: u64) -> Result<Self> {
        let mut src = bytes
            .strip_prefix(VERSION_MAGIC)
            .context("invalid manifest header")?;
        ensure!(
            version > 0 && u64::from_le_bytes(take(&mut src)?) == version,
            "broken manifest chain"
        );
        let parent = if version > 1 {
            Some(read_ref(&mut src)?)
        } else {
            None
        };
        let size = table::number(&mut src)?
            .checked_mul(RECEIPT)
            .context("receipt size overflow")?;
        let receipts = bytes.slice_ref(src.split_off(..size).context("short receipt list")?);
        let rows = receipts.as_chunks::<RECEIPT>().0;
        ensure!(
            rows.len() as u64 == version
                && rows.windows(2).all(|w| w[0][..32] < w[1][..32])
                && rows
                    .iter()
                    .all(|r| (1..=version).contains(&receipt_version(r))),
            "invalid receipts"
        );
        let parts = Table::read(&bytes, &mut src)?;
        let catalog = CatalogView::parse(bytes.slice_ref(src))?;
        ensure!(
            catalog.transaction_layout() && catalog.segment_count() == parts.len(),
            "unexpected transaction layout"
        );
        for (i, p) in parts.rows().iter().enumerate() {
            ensure!(
                p.len() >= PART && (p.len() - PART).is_multiple_of(12),
                "bad mask length"
            );
            let mut sections = catalog.sections(i);
            ensure!(
                sections.len() == 1 && mask(p).len() as u64 <= sections.next().unwrap().triples,
                "invalid part"
            );
            ensure!(
                mask(p)
                    .windows(2)
                    .all(|w| pack::row(&w[0]) < pack::row(&w[1])),
                "unordered mask"
            );
        }
        Ok(Self {
            version,
            parent,
            receipts,
            parts,
            catalog,
        })
    }
    fn into_manifest(self) -> Result<Manifest> {
        let mut c = self.catalog.into_owned();
        let mut parts: Vec<_> = c
            .segments
            .into_iter()
            .enumerate()
            .map(|(i, segment)| {
                let record = self.parts.at(i);
                Part {
                    origin: None,
                    staged: false,
                    extent: None,
                    tree_id: None,
                    dirty: false,
                    blob: Blob {
                        name: key(record),
                        bytes: segment.bytes,
                        digest: hex::encode(&record[16..PART]),
                    },
                    segment,
                    index: None,
                    deleted: mask(record).iter().map(|r| pack::row(r)).collect(),
                }
            })
            .collect();
        restore_indexes(&mut parts, c.predicate_index.take())?;
        let receipts = self
            .receipts
            .as_chunks::<RECEIPT>()
            .0
            .iter()
            .map(|r| {
                (
                    hex::encode(&r[..32]),
                    Receipt {
                        version: receipt_version(r),
                        intent: hex::encode(&r[40..]),
                    },
                )
            })
            .collect();
        let m = Manifest {
            buffered: Default::default(),
            version: self.version,
            parent: self.parent,
            graphs: c.graphs,
            parts,
            receipts,
        };
        m.validate_parts()?;
        Ok(m)
    }
}
pub(super) enum Loaded {
    Owned(Manifest),
    Binary(Box<BinaryVersion>),
}
impl Loaded {
    pub fn load(backend: &Backend, blob: &Blob, version: u64) -> Result<Self> {
        blob.validate(VERSION)?;
        Self::decode(blob.load(backend, MAX_CATALOG_BYTES)?, version)
    }
    pub fn decode(b: Bytes, version: u64) -> Result<Self> {
        let bytes = catalog::unpack(b)?;
        if bytes.starts_with(VERSION_MAGIC) {
            Ok(Self::Binary(Box::new(BinaryVersion::parse(
                bytes, version,
            )?)))
        } else {
            Ok(Self::Owned(Manifest::legacy(&bytes, version)?))
        }
    }
    pub fn parent(&self) -> Option<Blob> {
        match self {
            Self::Owned(m) => m.parent.clone(),
            Self::Binary(m) => m.parent.clone(),
        }
    }
    pub fn keep(&self, candidates: &mut HashSet<String>) {
        match self {
            Self::Owned(m) => {
                for p in &m.parts {
                    candidates.remove(&p.blob.name);
                }
            }
            Self::Binary(m) => {
                for p in m.parts.rows().iter() {
                    candidates.remove(&key(p));
                }
            }
        }
    }
    pub fn into_manifest(self) -> Result<Manifest> {
        match self {
            Self::Owned(m) => Ok(m),
            Self::Binary(m) => m.into_manifest(),
        }
    }
    pub fn reader(self, lease: Arc<Lease>) -> Result<Reader> {
        match self {
            Self::Owned(m) => m.reader(lease),
            Self::Binary(m) => {
                let backend = lease.backend.clone();
                let store = BinaryStore {
                    lease,
                    parts: m.parts.clone(),
                };
                let mut rd = Reader::new(m.catalog, Box::new(store), Default::default())?;
                backend.configure_reader(&mut rd);
                rd.deleted = Masks::Binary(m.parts);
                Ok(rd)
            }
        }
    }
}

struct BinaryStore {
    lease: Arc<Lease>,
    parts: Table,
}
impl Store for BinaryStore {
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
        ensure!(i < self.parts.len(), "unknown part");
        self.lease
            .backend
            .rdf_range(&key(self.parts.at(i)), start, len, total)
    }
    fn remote(&self) -> bool {
        self.lease.backend.remote()
    }
}
#[derive(Default)]
pub(crate) enum Masks {
    #[default]
    Empty,
    Owned(BTreeMap<(usize, u64), BTreeSet<Row>>),
    Binary(Table),
    Tree(Arc<Vec<Bytes>>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mask<'a> {
    Owned(&'a BTreeSet<Row>),
    Binary(&'a [[u8; 12]]),
}
impl Masks {
    pub fn get(&self, i: usize, start: u64) -> Option<Mask<'_>> {
        match self {
            Self::Empty => None,
            Self::Owned(m) => m.get(&(i, start)).map(Mask::Owned),
            Self::Tree(t) => {
                let rows = mask(&t[i]);
                (!rows.is_empty()).then_some(Mask::Binary(rows))
            }
            Self::Binary(t) => {
                let rows = mask(t.at(i));
                (!rows.is_empty()).then_some(Mask::Binary(rows))
            }
        }
    }
}
impl Mask<'_> {
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Owned(set) => set.len(),
            Self::Binary(rows) => rows.len(),
        }
    }

    pub fn contains(self, row: &Row) -> bool {
        match self {
            Self::Owned(set) => set.contains(row),
            Self::Binary(rows) => rows.binary_search_by_key(row, |v| pack::row(v)).is_ok(),
        }
    }
}
