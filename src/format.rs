//! Wire types. Arrays contain little-endian bytes, never native integers or
//! pointers. Binary catalogs and segments use explicit wire encodings.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAGIC: &[u8; 8] = b"R226DIC1";
pub const CATALOG: &str = "rfc226-graphs-1";
pub const PACKED_CATALOG: &str = "rfc226-graphs-2";
pub const ROWS: usize = 2730;
pub const FANOUT: usize = 128;
pub const TERMS: usize = 512;
pub const RESTART: usize = 16;
pub const MAX_METADATA_BYTES: usize = 4 << 20;
pub const MAX_CATALOG_BYTES: usize = 16 << 20;
pub const PREFIX: u8 = 1;
pub const FRONT: u8 = 2;
pub const ZSTD: u8 = 4;
/// Section-local option for extended dictionary cells and sparse separators.
pub const WIDE: u8 = 0x40;
/// Optional sparse frame directory after the ordinary dictionary page pins.
pub const FRAME_PINS: u8 = 0x80;
/// One u32 per restart, one u16 cell per word, and an optional common
/// length byte on non-restarts. A prefix tag is already inside the cell.
pub const fn dictionary_bound(count: usize, flags: u8) -> usize {
    if flags & WIDE != 0 {
        // Larger individual cells still share the original page budget.
        return MAX_DECODED_BYTES;
    }
    let restarts = count.div_ceil(RESTART);
    4 * restarts
        + count * (2 + u16::MAX as usize)
        + if flags & FRONT != 0 {
            count - restarts
        } else {
            0
        }
}
pub const MAX_DECODED_BYTES: usize =
    4 * (TERMS / RESTART) + TERMS * (3 + u16::MAX as usize) - TERMS / RESTART;
pub fn max_stored_bytes() -> usize {
    crate::frames::stored_bound(MAX_DECODED_BYTES, TERMS / RESTART)
}
pub type Row = [u32; 3];
pub type Le16 = [u8; 2];
pub type Le32 = [u8; 4];
pub type Le64 = [u8; 8];

/// Raw index leaf record. Column order follows SPO, POS or OSP.
#[repr(C)]
pub struct RawRow(pub [Le32; 3]);

#[repr(C)]
pub struct PageRef {
    pub offset: Le64,
    pub stored: Le32,
    pub decoded: Le32,
    pub sha256: [u8; 32],
}
#[repr(C)]
pub struct IndexEntry {
    pub first: RawRow,
    pub page: PageRef,
}
/// Followed by graph_len bytes (zero for default), u8 prefix count,
/// that many cells, then ceil(terms/512) pairs (cell, PageRef).
#[repr(C)]
pub struct DictionaryHeader {
    pub magic: [u8; 8],
    pub flags: u8,
    pub terms: Le32,
    pub graph_len: Le16,
}
/// Only present for packed pages (stored < decoded). Three consecutive
/// LSB-first column streams follow this header. No alignment between them.
#[repr(C)]
pub struct PackedHeader {
    pub rows: Le16,
    pub mode: [u8; 3],
    pub width: [u8; 3],
    pub base: [Le32; 3],
}
#[repr(u8)]
pub enum Mode {
    Frame = 0,
    Delta = 1,
    Bitmap = 2,
    ZigZag = 3,
}
const _: () = {
    assert!(size_of::<RawRow>() == 12);
    assert!(size_of::<PageRef>() == 48);
    assert!(size_of::<IndexEntry>() == 60);
    assert!(size_of::<DictionaryHeader>() == 15);
    assert!(size_of::<PackedHeader>() == 20);
    assert!(align_of::<IndexEntry>() == 1 && align_of::<PackedHeader>() == 1);
};

/// Digest bytes stay binary in memory and on disk. External JSON pins use hex.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pin(
    pub u64,
    pub u32,
    pub u32,
    #[serde(with = "digest_hex")] pub [u8; 32],
);

mod digest_hex {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(bytes: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(bytes))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(d)?;
        let mut bytes = [0; 32];
        hex::decode_to_slice(text, &mut bytes).map_err(D::Error::custom)?;
        Ok(bytes)
    }
}
impl Pin {
    pub fn new(off: u64, b: &[u8], decoded: usize) -> Result<Self> {
        ensure!(
            !b.is_empty()
                && b.len() <= max_stored_bytes()
                && (1..=MAX_DECODED_BYTES).contains(&decoded),
            "invalid page length"
        );
        Ok(Self(
            off,
            b.len() as u32,
            decoded as u32,
            Sha256::digest(b).into(),
        ))
    }
    pub fn end(&self) -> Result<u64> {
        self.0
            .checked_add(self.1.into())
            .ok_or_else(|| anyhow::anyhow!("offset overflow"))
    }
    pub fn check(&self, lo: u64, hi: u64) -> Result<()> {
        ensure!(
            self.0 >= lo
                && self.end()? <= hi
                && (1..=max_stored_bytes()).contains(&(self.1 as usize))
                && (1..=MAX_DECODED_BYTES).contains(&(self.2 as usize)),
            "bad page bounds"
        );
        Ok(())
    }
    pub fn check_metadata(&self, lo: u64, hi: u64) -> Result<()> {
        self.check(lo, hi)?;
        ensure!(
            self.1.max(self.2) as usize <= MAX_METADATA_BYTES,
            "oversize directory"
        );
        Ok(())
    }
    pub fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        out.extend(self.0.to_le_bytes());
        out.extend(self.1.to_le_bytes());
        out.extend(self.2.to_le_bytes());
        out.extend(self.3);
        Ok(())
    }
    pub fn read(d: &mut &[u8]) -> Result<Self> {
        Ok(Self(
            u64::from_le_bytes(take(d)?),
            u32::from_le_bytes(take(d)?),
            u32::from_le_bytes(take(d)?),
            take(d)?,
        ))
    }
    pub fn verify(&self, data: &[u8]) -> Result<()> {
        ensure!(
            data.len() == self.1 as usize && Sha256::digest(data).as_slice() == self.3,
            "page length or digest mismatch"
        );
        Ok(())
    }
}
pub fn take<const N: usize>(b: &mut &[u8]) -> Result<[u8; N]> {
    Ok(b.split_off(..N)
        .ok_or_else(|| anyhow::anyhow!("short field"))?
        .try_into()?)
}
pub fn cell<'a>(b: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = u16::from_le_bytes(take(b)?) as usize;
    b.split_off(..n)
        .ok_or_else(|| anyhow::anyhow!("short cell"))
}
pub fn put_cell(out: &mut Vec<u8>, b: &[u8]) -> Result<()> {
    out.extend(u16::try_from(b.len())?.to_le_bytes());
    out.extend(b);
    Ok(())
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Codec {
    Raw,
    PackedV1,
    #[default]
    AdaptiveV1,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Section {
    /// Section-local immutable routing metadata for versioned segments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ibf: Vec<u8>,
    pub start: u64,
    pub root: Pin,
    pub indexes: [Pin; 3],
    pub triples: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub predicates: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subjects: Option<[String; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<String>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Placement {
    pub object_id: u32,
    pub offset: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<Placement>,
    pub graph_id: Option<u32>,
    pub bytes: u64,
    pub sections: Vec<Section>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    /// Optional directory for a standalone snapshot's interleaved index.
    #[serde(skip)]
    pub(crate) ibf: bytes::Bytes,
    pub format: String,
    pub layout: String,
    pub codec: Codec,
    pub alignment: u8,
    pub graphs: Vec<String>,
    /// Physical object lengths, in numeric key order. Implicit in v1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate_index: Option<crate::predicates::PredicateIndex>,
    pub segments: Vec<Segment>,
}
impl Catalog {
    pub fn new(codec: Codec, aligned: bool) -> Self {
        Self {
            ibf: Default::default(),
            format: CATALOG.into(),
            layout: "r226dic1-v1".into(),
            codec,
            alignment: if aligned { 8 } else { 1 },
            graphs: vec![],
            objects: vec![],
            predicate_index: None,
            segments: vec![],
        }
    }
    pub fn object_sizes(&self) -> impl ExactSizeIterator<Item = u64> + '_ {
        let packed = self.format == PACKED_CATALOG;
        let n = if packed {
            self.objects.len()
        } else {
            self.segments.len()
        };
        (0..n).map(move |i| {
            if packed {
                self.objects[i]
            } else {
                self.segments[i].bytes
            }
        })
    }
    /// Translate segment-relative coordinates once, at the storage boundary.
    pub fn range(&self, i: usize, offset: u64, len: u64) -> Result<ObjectRange> {
        let seg = self
            .segments
            .get(i)
            .ok_or_else(|| anyhow::anyhow!("unknown segment"))?;
        ensure!(
            len > 0 && offset <= seg.bytes && len <= seg.bytes - offset,
            "range outside segment"
        );
        let (id, base, total) = match seg.placement {
            Some(p) => {
                let id = p.object_id as usize;
                let size = self
                    .objects
                    .get(id)
                    .ok_or_else(|| anyhow::anyhow!("unknown object"))?;
                (id, p.offset, *size)
            }
            None => (i, 0, seg.bytes),
        };
        ensure!(
            base <= total && seg.bytes <= total - base,
            "segment outside object"
        );
        Ok(ObjectRange {
            id,
            start: base + offset,
            end: base + offset + len,
            total,
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub struct ObjectRange {
    pub id: usize,
    pub start: u64,
    pub end: u64,
    pub total: u64,
}
pub fn object(i: usize) -> String {
    format!("{i:05}.bin")
}
