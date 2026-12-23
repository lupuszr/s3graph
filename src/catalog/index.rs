//! Binary search directly on little-endian, potentially unaligned records.
use super::table::{self, Table};
use crate::predicates::{Bloom, Frequency, Postings, PredicateIndex, PredicateMode};
use anyhow::{Result, ensure};
use bytes::Bytes;
use std::str::from_utf8;

pub(super) fn write(out: &mut Vec<u8>, index: &PredicateIndex) -> Result<()> {
    table::write(out, index.entries.iter(), |out, (key, list)| {
        table::put_block(out, key.as_bytes())?;
        for id in list {
            out.extend(id.to_le_bytes());
        }
        Ok(())
    })?;
    if let Some(bloom) = &index.rare {
        table::put_block(out, &bloom.0)?;
    }
    table::write(out, index.frequencies.iter(), |out, (key, records)| {
        table::put_block(out, key.as_bytes())?;
        for &Frequency(i, n, s, o, b) in records {
            out.extend(i.to_le_bytes());
            for v in [n, s, o, b] {
                out.extend(v.to_le_bytes());
            }
        }
        Ok(())
    })
}

fn ordinal(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn frequency(b: &[u8; 36]) -> Frequency {
    let read = |at| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    Frequency(ordinal(b), read(4), read(12), read(20), read(28))
}
#[cfg(feature = "lateral")]
pub(crate) enum Statistics<'a> {
    Shards(&'a super::Shards, &'a str),
    Borrowed(&'a [[u8; 36]]),
    Native(&'a [Frequency]),
}
#[cfg(feature = "lateral")]
impl Statistics<'_> {
    pub(crate) fn find(&self, id: u32) -> Option<Frequency> {
        match self {
            Self::Shards(s, key) => s.frequency(key, id as usize),
            Self::Borrowed(rows) => rows
                .binary_search_by_key(&id, |r| ordinal(r))
                .ok()
                .map(|i| frequency(&rows[i])),
            Self::Native(rows) => rows
                .binary_search_by_key(&id, |f| f.0)
                .ok()
                .map(|i| rows[i]),
        }
    }
}
pub(super) struct Index {
    pub mode: PredicateMode,
    pub postings: Table,
    pub frequencies: Table,
    bloom: Bytes,
}
fn split(mut row: &[u8]) -> (&str, &[u8]) {
    let key = table::block(&mut row).unwrap();
    (from_utf8(key).unwrap(), row)
}
fn search<'a>(table: &'a Table, key: &str) -> Option<&'a [u8]> {
    let (mut lo, mut hi) = (0, table.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (k, b) = split(table.at(mid));
        match k.cmp(key) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Some(b),
        }
    }
    None
}
impl Index {
    pub(super) fn terms(&self) -> impl Iterator<Item = &str> {
        self.postings.rows().iter().map(|r| split(r).0)
    }
    pub fn read(
        owner: &Bytes,
        src: &mut &[u8],
        mode: PredicateMode,
        sections: usize,
    ) -> Result<Self> {
        let postings = Table::read(owner, src)?;
        let bloom = if mode == PredicateMode::BloomV1 {
            let b = table::block(src)?;
            ensure!(
                (8..=Bloom::MAX_BYTES).contains(&b.len()),
                "invalid Bloom length"
            );
            owner.slice_ref(b)
        } else {
            Bytes::new()
        };
        let frequencies = Table::read(owner, src)?;
        ensure!(postings.len() > 0 || !bloom.is_empty(), "empty index");
        let width = if mode == PredicateMode::Presence {
            4
        } else {
            8
        };
        for (table, stride) in [(&postings, width), (&frequencies, 36)] {
            let mut prev = None;
            for mut row in table.rows().iter() {
                let key = from_utf8(table::block(&mut row)?)?;
                ensure!(
                    key.starts_with('<')
                        && key.ends_with('>')
                        && prev.is_none_or(|v: &str| v < key),
                    "invalid predicate key"
                );
                prev = Some(key);
                ensure!(
                    !row.is_empty() && row.len().is_multiple_of(stride),
                    "invalid posting"
                );
                let mut last = None;
                for r in row.chunks_exact(stride) {
                    let id = ordinal(r);
                    ensure!(
                        (id as usize) < sections && last.is_none_or(|v| v < id),
                        "invalid section ordinal"
                    );
                    last = Some(id);
                    if stride == 36 {
                        let Frequency(_, n, s, o, b) = frequency(r.try_into()?);
                        ensure!(
                            b > 0 && (1..=n).contains(&s) && (1..=n).contains(&o),
                            "invalid frequency"
                        );
                    }
                }
            }
        }
        Ok(Self {
            mode,
            postings,
            frequencies,
            bloom,
        })
    }
    pub fn lookup<'a>(&'a self, term: &'a str) -> Option<Postings<'a>> {
        let b = match search(&self.postings, term) {
            Some(b) => b,
            None if self.mode == PredicateMode::Frequent => return None,
            None if self.mode == PredicateMode::BloomV1 => {
                return Some(Postings::Rare(&self.bloom, term));
            }
            None => &[],
        };
        Some(if self.mode == PredicateMode::Presence {
            Postings::Presence(b.as_chunks().0)
        } else {
            Postings::Local(b.as_chunks().0)
        })
    }
    #[cfg(feature = "lateral")]
    pub fn stats(&self, term: &str) -> Option<Statistics<'_>> {
        Some(Statistics::Borrowed(
            search(&self.frequencies, term)?.as_chunks().0,
        ))
    }
    pub fn owned(&self) -> PredicateIndex {
        let entries = self
            .postings
            .rows()
            .iter()
            .map(|r| {
                let (key, b) = split(r);
                (
                    key.to_owned(),
                    b.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|v| u32::from_le_bytes(*v))
                        .collect(),
                )
            })
            .collect();
        let frequencies = self
            .frequencies
            .rows()
            .iter()
            .map(|r| {
                let (key, b) = split(r);
                (
                    key.to_owned(),
                    b.as_chunks::<36>().0.iter().map(frequency).collect(),
                )
            })
            .collect();
        PredicateIndex {
            mode: self.mode,
            entries,
            frequencies,
            rare: (!self.bloom.is_empty()).then(|| Bloom(self.bloom.to_vec())),
        }
    }
}
