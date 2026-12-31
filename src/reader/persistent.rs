//! Immutable, hash-partitioned interleaved Bloom filters.
//! The catalog authenticates the directory. Each independent range is checked
//! before a negative probe can skip any RDF data.
use super::{
    Reader, SectionRef,
    interleaved::{Planes, positions, words},
};
use crate::format::{Row, take};
use anyhow::{Context, Result, ensure};

use sha2::{Digest, Sha256};
use std::io::Write;

mod batch;
mod build;
mod grouped;
mod read;
pub(crate) use build::{Builder, local, seal};
pub use build::{reindex, reindex_with_target};
pub(crate) use grouped::FilterGroups;
pub(super) use read::Routing;

pub const OBJECT: &str = "ibf.bin";
const MAGIC: &[u8; 8] = b"S3IBFP01";
const HEADER: usize = 49;
const ENTRY: usize = 40;
const EXTERNAL: u8 = 0;
const INLINE: u8 = 1;
const PREFIX: u8 = 2;
const GROUPED: u8 = 3;
const MAX_BUCKETS: usize = 65536;

// Eligibility hint only. Directory::local still validates the section binding
// and page bounds before a negative probe can exclude a section.
pub(super) fn has_inline_filter(section: SectionRef<'_>) -> bool {
    section.ibf().get(MAGIC.len()) == Some(&INLINE)
}

// Hash independently of Rust's Hash/DefaultHasher implementation. The high
// bits select the range. Mix before computing the seven in-range positions.
fn hash(term: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(term)
}
fn bucket(h: u64, n: usize) -> usize {
    ((h as u128 * n as u128) >> 64) as usize
}
fn inner(h: u64) -> u64 {
    h.wrapping_mul(0x9e3779b97f4a7c15).rotate_left(19)
}

fn bind(digest: &mut Sha256, section: SectionRef<'_>) {
    digest.update(section.root().3);
    digest.update(section.index(0).3);
    digest.update(section.triples.to_le_bytes());
}

type Column = (usize, Vec<u64>);

// Sort columns of similar cardinality together. A power-of-two tail stores
// only the lanes in use. Empty buckets need no entry on the data object.
fn encode(mut columns: Vec<Column>) -> Result<Vec<u8>> {
    columns.sort_unstable_by_key(|(i, col)| (col.len(), *i));
    let mut out = Vec::new();
    for group in columns.chunk_by(|a, b| a.1.len() == b.1.len()) {
        let mut rest = group;
        while !rest.is_empty() {
            let n = 1usize << rest.len().min(64).ilog2();
            let (chunk, tail) = rest.split_at(n);
            out.push(n as u8);
            out.extend(u32::try_from(chunk[0].1.len())?.to_le_bytes());
            for (ordinal, _) in chunk {
                out.extend(u32::try_from(*ordinal)?.to_le_bytes());
            }
            for word in Planes::transpose(chunk).bits {
                out.extend(word.to_le_bytes());
            }
            rest = tail;
        }
    }
    Ok(out)
}

/// Once per section of one immutable catalog. A failed check can never
/// produce a usable directory. No page data or query-specific hits are kept.
#[derive(Default)]
pub(crate) struct LocalCheck(std::sync::OnceLock<Option<(u8, u32)>>);

struct Directory<'a> {
    count: usize,
    buckets: usize,
    mode: u8,
    entries: &'a [u8],
    inline: &'a [u8],
}
impl<'a> Directory<'a> {
    fn local(s: SectionRef<'a>, proof: Option<&LocalCheck>) -> Result<Self> {
        let data = s.ibf();
        let validate = || {
            let mut digest = Sha256::new();
            bind(&mut digest, s);
            Self::parse(data, 1, digest.finalize().into(), false)
        };
        let Some(proof) = proof else {
            return validate();
        };
        let (mode, buckets) = proof
            .0
            .get_or_init(|| validate().ok().map(|d| (d.mode, d.buckets as u32)))
            .context("invalid local IBF layout or bounds")?;
        let buckets = buckets as usize;
        let (entries, inline) = data[HEADER..].split_at(2 * buckets * ENTRY);
        Ok(Self {
            count: 1,
            mode,
            buckets,
            entries,
            inline,
        })
    }
    fn open(data: &'a [u8], count: usize, layout: [u8; 32], external: bool) -> Result<Self> {
        let mut src = data.strip_prefix(MAGIC).context("invalid IBF version")?;
        let [mode] = take(&mut src)?;
        ensure!(
            if external {
                mode == EXTERNAL
            } else {
                matches!(mode, INLINE | PREFIX | GROUPED)
            },
            "wrong IBF location"
        );
        let buckets = u32::from_le_bytes(take(&mut src)?) as usize;
        ensure!(buckets.is_power_of_two() && buckets <= MAX_BUCKETS);
        ensure!(
            u32::from_le_bytes(take(&mut src)?) as usize == count
                && take::<32>(&mut src)? == layout,
            "IBF layout mismatch"
        );
        let entries = src
            .split_off(..2 * buckets * ENTRY)
            .context("short IBF directory")?;
        Ok(Self {
            count,
            buckets,
            mode,
            entries,
            inline: src,
        })
    }
    fn parse(data: &'a [u8], count: usize, layout: [u8; 32], external: bool) -> Result<Self> {
        let dir = Self::open(data, count, layout, external)?;
        let Self {
            buckets,
            mode,
            inline: src,
            ..
        } = dir;
        if mode == GROUPED {
            ensure!(src.is_empty(), "trailing grouped IBF bytes");
            for i in 0..2 * buckets {
                let (_, n) = dir.grouped_page(i);
                ensure!(
                    n <= crate::format::max_stored_bytes(),
                    "invalid grouped IBF length"
                );
            }
            return Ok(dir);
        }
        let mut start = 0;
        for i in 0..2 * buckets {
            let end = dir.end(i);
            ensure!(
                end >= start && end - start <= crate::format::max_stored_bytes() as u64,
                "invalid IBF bounds"
            );
            start = end;
        }
        ensure!(
            if mode == INLINE {
                start == src.len() as u64
            } else {
                src.is_empty()
            },
            "invalid IBF length"
        );
        Ok(dir)
    }
    fn end(&self, i: usize) -> u64 {
        u64::from_le_bytes(self.entries[i * ENTRY..i * ENTRY + 8].try_into().unwrap())
    }
    fn len(&self) -> u64 {
        debug_assert_ne!(self.mode, GROUPED);
        self.end(2 * self.buckets - 1)
    }
    fn grouped_page(&self, i: usize) -> (u64, usize) {
        let pair = self.end(i);
        (pair & 0xffff_ffff, (pair >> 32) as usize)
    }
    fn range(&self, role: usize, h: u64) -> (u64, usize, &[u8]) {
        let i = role * self.buckets + bucket(h, self.buckets);
        if self.mode == GROUPED {
            let (start, len) = self.grouped_page(i);
            return (start, len, &self.entries[i * ENTRY + 8..(i + 1) * ENTRY]);
        }
        let start = if i == 0 { 0 } else { self.end(i - 1) };
        (
            start,
            (self.end(i) - start) as usize,
            &self.entries[i * ENTRY + 8..(i + 1) * ENTRY],
        )
    }
}

fn probe(mut src: &[u8], count: usize, h: u64, mut hit: impl FnMut(usize)) -> Result<()> {
    // Each group is little-endian. Borrow the bit planes, read only selected
    // words, and use no native pointer casts or alignment padding.
    while !src.is_empty() {
        let lanes = take::<1>(&mut src)?[0] as usize;
        let width = u32::from_le_bytes(take(&mut src)?) as usize;
        ensure!(
            lanes.is_power_of_two() && lanes <= 64 && width > 0 && width <= src.len() / 8 / lanes,
            "invalid IBF group"
        );
        let ids = src.split_off(..4 * lanes).context("short IBF lanes")?;
        let bits = src
            .split_off(..8 * width * lanes)
            .context("short IBF planes")?;
        let mut mask = u64::MAX >> (64 - lanes);
        for pos in positions(inner(h), width * 64) {
            let offset = pos * lanes;
            let i = offset / 64 * 8;
            mask &= u64::from_le_bytes(bits[i..i + 8].try_into().unwrap()) >> (offset % 64);
            if mask == 0 {
                break;
            }
        }
        while mask != 0 {
            let i = mask.trailing_zeros() as usize * 4;
            let id = u32::from_le_bytes(ids[i..i + 4].try_into().unwrap()) as usize;
            ensure!(id < count, "invalid IBF ordinal");
            hit(id);
            mask &= mask - 1;
        }
    }
    Ok(())
}

type Hit = (usize, usize, usize);

#[cfg(test)]
mod local_checks {
    use super::*;
    use crate::format::{Pin, Section};

    #[test]
    fn immutable_section_check_is_reused_and_invalid_layouts_fail_closed() -> Result<()> {
        let mut section = Section {
            ibf: Vec::new(),
            start: 0,
            root: Pin(0, 10, 0, [1; 32]),
            indexes: std::array::from_fn(|_| Pin(0, 10, 0, [2; 32])),
            triples: 1,
            predicates: vec![],
            subjects: None,
            objects: vec![],
        };
        let mut digest = Sha256::new();
        bind(&mut digest, (&section).into());
        section.ibf.extend(MAGIC);
        section.ibf.push(INLINE);
        section.ibf.extend(1u32.to_le_bytes());
        section.ibf.extend(1u32.to_le_bytes());
        section.ibf.extend(digest.finalize());
        section.ibf.resize(HEADER + 2 * ENTRY, 0);

        let check = LocalCheck::default();
        for _ in 0..2 {
            let dir = Directory::local((&section).into(), Some(&check))?;
            assert_eq!(dir.buckets, 1);
            assert_eq!(dir.len(), 0);
        }
        assert_eq!(check.0.get(), Some(&Some((INLINE, 1))));
        section.triples += 1;
        let mismatched = LocalCheck::default();
        assert!(Directory::local((&section).into(), Some(&mismatched)).is_err());
        section.triples -= 1;
        section.ibf[HEADER] = 1;
        let corrupt = LocalCheck::default();
        for _ in 0..2 {
            assert!(Directory::local((&section).into(), Some(&corrupt)).is_err());
        }
        assert!(Directory::local((&section).into(), None).is_err());
        Ok(())
    }
}
