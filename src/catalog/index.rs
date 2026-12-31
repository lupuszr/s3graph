//! Binary search directly on little-endian, potentially unaligned records.
use super::table::{self, Table};
use crate::predicates::{Bloom, Frequency, Postings, PredicateIndex, PredicateMode};
use anyhow::{Result, ensure};
use bytes::Bytes;
use std::str::from_utf8;

/// One width per table. The ordinal is always u32, even for tiny sections
/// spread over more than 65,535 segments.
pub(super) fn compact(index: &PredicateIndex) -> bool {
    crate::planner::paths::Strategy::CompactStatistics.enabled()
        && !index.frequencies.is_empty()
        && index
            .frequencies
            .values()
            .flatten()
            .all(|&Frequency(_, n, s, o, b)| {
                [n, s, o, b].into_iter().all(|x| u16::try_from(x).is_ok())
            })
}

pub(super) fn write(out: &mut Vec<u8>, index: &PredicateIndex, compact: bool) -> Result<()> {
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
                if compact {
                    out.extend(u16::try_from(v)?.to_le_bytes());
                } else {
                    out.extend(v.to_le_bytes());
                }
            }
        }
        Ok(())
    })?;
    if !index.values.is_empty() {
        table::put(
            out,
            index
                .values
                .len()
                .checked_mul(16)
                .ok_or_else(|| anyhow::anyhow!("statistics overflow"))?,
        )?;
        for &(i, key, n) in &index.values {
            out.extend(i.to_le_bytes());
            out.extend(key.to_le_bytes());
            out.extend(n.to_le_bytes());
        }
    }
    Ok(())
}

fn hint(b: &[u8; 16]) -> (u32, u64, u32) {
    (
        ordinal(b),
        u64::from_le_bytes(b[4..12].try_into().unwrap()),
        ordinal(&b[12..]),
    )
}

fn ordinal(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn frequency(b: &[u8; 36]) -> Frequency {
    let read = |at| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    Frequency(ordinal(b), read(4), read(12), read(20), read(28))
}
fn small_frequency(b: &[u8; 12]) -> Frequency {
    let read = |at| u64::from(u16::from_le_bytes(b[at..at + 2].try_into().unwrap()));
    Frequency(ordinal(b), read(4), read(6), read(8), read(10))
}
#[cfg(feature = "lateral")]
pub(crate) enum Statistics<'a> {
    Shards(&'a super::Shards, &'a str),
    Borrowed(&'a [[u8; 36]]),
    Compact(&'a [[u8; 12]]),
    Native(&'a [Frequency]),
}
#[cfg(feature = "lateral")]
impl Statistics<'_> {
    pub(crate) fn find(&self, id: u32) -> Option<Frequency> {
        match self {
            Self::Shards(s, key) => s.frequency(key, id as usize),
            Self::Compact(rows) => rows
                .binary_search_by_key(&id, |r| ordinal(r))
                .ok()
                .map(|i| small_frequency(&rows[i])),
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
    compact: bool,
    bloom: Bytes,
    values: Bytes,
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
        has_values: bool,
        compact: bool,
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
        let record = if compact { 12 } else { 36 };
        ensure!(
            !compact || frequencies.len() > 0,
            "empty compact statistics"
        );
        for (table, stride) in [(&postings, width), (&frequencies, record)] {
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
                    if stride == record {
                        let Frequency(_, n, s, o, b) = if compact {
                            small_frequency(r.try_into()?)
                        } else {
                            frequency(r.try_into()?)
                        };
                        ensure!(
                            b > 0 && (1..=n).contains(&s) && (1..=n).contains(&o),
                            "invalid frequency"
                        );
                    }
                }
            }
        }
        let values = if has_values {
            let block = table::block(src)?;
            ensure!(
                !block.is_empty() && block.len().is_multiple_of(16),
                "invalid value statistics length"
            );
            let mut prev = None;
            for row in block.as_chunks::<16>().0 {
                let (i, key, n) = hint(row);
                ensure!(
                    (i as usize) < sections && n > 0 && prev.is_none_or(|p| p < (i, key)),
                    "invalid value statistics"
                );
                prev = Some((i, key));
            }
            owner.slice_ref(block)
        } else {
            Bytes::new()
        };
        Ok(Self {
            compact,
            values,
            mode,
            postings,
            frequencies,
            bloom,
        })
    }
    #[cfg(feature = "lateral")]
    pub fn value_count(&self, i: u32, key: u64) -> Option<u64> {
        let rows = self.values.as_chunks::<16>().0;
        let pos = rows
            .binary_search_by_key(&(i, key), |r| {
                let (i, k, _) = hint(r);
                (i, k)
            })
            .ok()?;
        Some(u64::from(hint(&rows[pos]).2))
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
        let b = search(&self.frequencies, term)?;
        Some(if self.compact {
            Statistics::Compact(b.as_chunks().0)
        } else {
            Statistics::Borrowed(b.as_chunks().0)
        })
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
                    if self.compact {
                        b.as_chunks::<12>().0.iter().map(small_frequency).collect()
                    } else {
                        b.as_chunks::<36>().0.iter().map(frequency).collect()
                    },
                )
            })
            .collect();
        PredicateIndex {
            mode: self.mode,
            values: self.values.as_chunks::<16>().0.iter().map(hint).collect(),
            entries,
            frequencies,
            rare: (!self.bloom.is_empty()).then(|| Bloom(self.bloom.to_vec())),
        }
    }
}
