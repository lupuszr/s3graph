//! Catalog-wide predicate postings. Section ordinals follow catalog
//! order and survive physical compaction. A local ID never crosses a section.
use crate::cardinality::Collector;
pub use crate::cardinality::Frequency;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PredicateMode {
    /// Omit the optional directory.
    Off,
    /// Record every predicate and the sections containing it.
    Presence,
    /// Include every occurrence's section-local dictionary ID.
    Local,
    /// Include IDs only for predicates occurring in four or more sections.
    Frequent,
    /// Frequent IDs plus a Bloom filter over rare (section, predicate) pairs.
    #[default]
    #[serde(rename = "bloom-v1")]
    #[value(name = "bloom-v1")]
    BloomV1,
}
const MIN_SECTIONS: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PredicateIndex {
    pub mode: PredicateMode,
    // Sorted full terms with flat [section] or [section, local ID] lists.
    pub entries: Vec<(String, Vec<u32>)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rare: Option<Bloom>,
    /// Cost hints only. Never used to rule out a candidate.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub frequencies: BTreeMap<String, Vec<Frequency>>,
    /// Section ordinal, predicate/position/value fingerprint, run length.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<(u32, u64, u32)>,
}

/// A versioned, byte-packed filter. The catalog pin covers the entire filter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Bloom(#[serde(with = "hex_bytes")] pub(crate) Vec<u8>);

mod hex_bytes {
    use super::Bloom;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(b: &[u8], ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&hex::encode(b))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(de)?;
        if !(16..=2 * Bloom::MAX_BYTES).contains(&text.len()) {
            return Err(D::Error::custom("invalid Bloom length"));
        }
        hex::decode(text).map_err(D::Error::custom)
    }
}

impl Bloom {
    pub(crate) const MAX_BYTES: usize = 1 << 20;
    fn new(count: usize) -> Self {
        Self(vec![0; (count * 10).div_ceil(8).max(8)])
    }

    fn positions(bytes: usize, section: u32, term: &str) -> impl Iterator<Item = usize> {
        let hash = Sha256::new()
            .chain_update(section.to_le_bytes())
            .chain_update(term.as_bytes())
            .finalize();
        let start = u64::from_le_bytes(hash[..8].try_into().unwrap());
        let step = u64::from_le_bytes(hash[8..16].try_into().unwrap()) | 1;
        (0..7)
            .map(move |i| (start.wrapping_add(step.wrapping_mul(i)) % (bytes as u64 * 8)) as usize)
    }
    fn add(&mut self, section: u32, term: &str) {
        for bit in Self::positions(self.0.len(), section, term) {
            self.0[bit / 8] |= 1 << (bit % 8);
        }
    }
    pub fn bytes(&self) -> usize {
        self.0.len()
    }
    fn contains(bits: &[u8], section: u32, term: &str) -> bool {
        Self::positions(bits.len(), section, term).all(|bit| bits[bit / 8] & (1 << (bit % 8)) != 0)
    }
}

pub(crate) enum Postings<'a> {
    Shards(&'a crate::catalog::Shards, &'a str),
    Exact { data: &'a [u32], stride: usize },
    Rare(&'a [u8], &'a str),
    Presence(&'a [[u8; 4]]),
    Local(&'a [[u8; 8]]),
}
pub(crate) enum Match {
    Absent,
    Lookup,
    Maybe,
    Local(u32),
}
impl Postings<'_> {
    pub fn section(&self, ordinal: usize) -> Match {
        let ordinal = ordinal as u32;
        let (data, stride) = match self {
            Self::Shards(s, key) => return s.posting(key, ordinal as usize),
            Self::Rare(filter, term) => {
                return if Bloom::contains(filter, ordinal, term) {
                    Match::Maybe
                } else {
                    Match::Absent
                };
            }
            Self::Presence(data) => {
                return if data
                    .binary_search_by_key(&ordinal, |v| u32::from_le_bytes(*v))
                    .is_ok()
                {
                    Match::Lookup
                } else {
                    Match::Absent
                };
            }
            Self::Local(data) => {
                return match data.binary_search_by_key(&ordinal, |v| {
                    u32::from_le_bytes(v[..4].try_into().unwrap())
                }) {
                    Ok(i) => Match::Local(u32::from_le_bytes(data[i][4..].try_into().unwrap())),
                    Err(_) => Match::Absent,
                };
            }
            Self::Exact { data, stride } => (*data, *stride),
        };
        if stride == 1 {
            return if data.binary_search(&ordinal).is_ok() {
                Match::Lookup
            } else {
                Match::Absent
            };
        }
        let (pairs, _) = data.as_chunks::<2>();
        match pairs.binary_search_by_key(&ordinal, |pair| pair[0]) {
            Ok(i) => Match::Local(pairs[i][1]),
            Err(_) => Match::Absent,
        }
    }
}
impl PredicateIndex {
    /// False proves absence. A missing partial posting is always a candidate.
    pub fn may_contain(&self, term: &str, section: u32) -> bool {
        !matches!(
            self.lookup(term).map(|p| p.section(section as usize)),
            Some(Match::Absent)
        )
    }
    fn stride(&self) -> usize {
        if self.mode == PredicateMode::Presence {
            1
        } else {
            2
        }
    }
    pub(crate) fn validate(&self, sections: usize) -> Result<()> {
        ensure!(sections <= u32::MAX as usize, "too many sections");
        ensure!(
            self.mode != PredicateMode::Off && (!self.entries.is_empty() || self.rare.is_some()),
            "empty predicate table"
        );
        ensure!(
            (self.mode == PredicateMode::BloomV1) == self.rare.is_some(),
            "wrong Bloom mode"
        );
        if let Some(bits) = &self.rare {
            ensure!(
                (8..=Bloom::MAX_BYTES).contains(&bits.bytes()),
                "invalid Bloom length"
            );
        }
        ensure!(
            self.values
                .iter()
                .all(|&(i, _, n)| (i as usize) < sections && n > 0)
                && self
                    .values
                    .windows(2)
                    .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)),
            "invalid value statistics"
        );
        for (key, records) in &self.frequencies {
            ensure!(key.starts_with('<') && key.ends_with('>') && !records.is_empty());
            ensure!(records.windows(2).all(|r| r[0].0 < r[1].0));
            for &Frequency(i, n, subjects, objects, bytes) in records {
                ensure!(
                    (i as usize) < sections
                        && n > 0
                        && bytes > 0
                        && (1..=n).contains(&subjects)
                        && (1..=n).contains(&objects),
                    "invalid predicate frequencies"
                );
            }
        }
        let mut prev = None;
        for (term, list) in &self.entries {
            ensure!(
                prev.is_none_or(|p: &String| p < term)
                    && term.starts_with('<')
                    && term.ends_with('>'),
                "invalid predicate table key"
            );
            prev = Some(term);
            let step = self.stride();
            ensure!(
                !list.is_empty() && list.len().is_multiple_of(step),
                "invalid predicate posting"
            );
            let mut last = None;
            for pair in list.chunks_exact(step) {
                ensure!(
                    (pair[0] as usize) < sections && last.is_none_or(|p| p < pair[0]),
                    "invalid predicate section"
                );
                last = Some(pair[0]);
            }
        }
        Ok(())
    }
    pub(crate) fn lookup<'a>(&'a self, term: &'a str) -> Option<Postings<'a>> {
        let data = match self
            .entries
            .binary_search_by(|(key, _)| key.as_str().cmp(term))
        {
            Ok(i) => self.entries[i].1.as_slice(),
            Err(_) if self.mode == PredicateMode::Frequent => return None,
            Err(_) if self.mode == PredicateMode::BloomV1 => {
                return Some(Postings::Rare(&self.rare.as_ref()?.0, term));
            }
            Err(_) => &[],
        };
        Some(Postings::Exact {
            data,
            stride: self.stride(),
        })
    }
}

/// Share one builder across all writers, in catalog order. The POS index
/// already groups predicate IDs, so no extra sort or corpus scan is needed.
/// Exceeding the construction budget discards the entire optional index.
pub struct PredicateBuilder {
    mode: PredicateMode,
    entries: BTreeMap<String, Vec<u32>>,
    ids: Vec<u32>,
    section: u32,
    budget: usize,
    pub(crate) collector: Collector,
}
impl PredicateBuilder {
    pub fn new(mode: PredicateMode) -> Self {
        Self {
            mode,
            entries: BTreeMap::new(),
            ids: vec![],
            section: 0,
            budget: 8 << 20,
            collector: Collector::new(mode != PredicateMode::Off),
        }
    }
    fn reserve(&mut self, n: usize) -> bool {
        if n > self.budget {
            self.mode = PredicateMode::Off;
            self.collector = Collector::new(false);
            self.entries.clear();
            self.ids.clear();
            return false;
        }
        self.budget -= n;
        true
    }
    pub(crate) fn observe(&mut self, rows: &[[u32; 3]]) {
        if self.mode == PredicateMode::Off {
            return;
        }
        for &[id, _, _] in rows {
            if self.ids.last() != Some(&id) {
                if !self.reserve(16) {
                    return;
                }
                self.ids.push(id);
            }
        }
    }
    pub(crate) fn words(&mut self, first: usize, words: &[impl AsRef<str>]) {
        if self.mode == PredicateMode::Off {
            return;
        }
        self.collector.words(first, words);
        let start = self.ids.partition_point(|&id| (id as usize) < first);
        for j in start..self.ids.len() {
            let id = self.ids[j];
            let Some(term) = words.get(id as usize - first) else {
                break;
            };
            let term = term.as_ref();
            let list = if let Some(list) = self.entries.get_mut(term) {
                list
            } else {
                if !self.reserve(term.len() + 96) {
                    return;
                }
                self.entries.entry(term.to_owned()).or_default()
            };
            self.collector.record(self.section, id, term);
            list.push(self.section);
            if self.mode != PredicateMode::Presence {
                list.push(id)
            }
        }
    }
    pub(crate) fn end_section(&mut self, terms: u32) -> Result<()> {
        ensure!(
            self.ids.last().is_none_or(|id| *id < terms),
            "predicate ID out of bounds"
        );
        self.ids.clear();
        self.collector.next_section(self.section);
        self.section = self
            .section
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("too many sections"))?;
        Ok(())
    }
    pub fn finish(self, catalog: &mut crate::format::Catalog) -> Result<()> {
        let sections: usize = catalog.segments.iter().map(|s| s.sections.len()).sum();
        ensure!(
            self.section as usize == sections && self.ids.is_empty(),
            "incomplete predicate coverage"
        );
        let partial = matches!(self.mode, PredicateMode::Frequent | PredicateMode::BloomV1);
        let mut rare = (self.mode == PredicateMode::BloomV1).then(|| {
            Bloom::new(
                self.entries
                    .values()
                    .filter(|v| v.len() / 2 < MIN_SECTIONS)
                    .map(|v| v.len() / 2)
                    .sum(),
            )
        });
        let mut entries = Vec::new();
        for (term, list) in self.entries {
            if partial && list.len() / 2 < MIN_SECTIONS {
                if let Some(filter) = &mut rare {
                    for pair in list.chunks_exact(2) {
                        filter.add(pair[0], &term);
                    }
                }
            } else {
                entries.push((term, list));
            }
        }
        catalog.predicate_index =
            (!entries.is_empty() || rare.is_some()).then_some(PredicateIndex {
                mode: self.mode,
                entries,
                rare,
                frequencies: self.collector.done,
                values: self.collector.values,
            });
        Ok(())
    }
}

/// Rebase exact single-section postings onto a snapshot's dense ordinals.
pub(crate) fn merge<'a>(
    parts: impl Iterator<Item = Option<&'a PredicateIndex>>,
) -> Option<PredicateIndex> {
    let mut entries: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let mut frequencies: BTreeMap<String, Vec<_>> = BTreeMap::new();
    let mut values = vec![];
    for (i, p) in parts.enumerate() {
        let index = p?;
        values.extend(index.values.iter().map(|&(_, k, n)| (i as u32, k, n)));
        for (key, local) in &index.entries {
            entries
                .entry(key.clone())
                .or_default()
                .extend([i as u32, local[1]]);
        }
        for (key, stats) in &index.frequencies {
            let mut f = stats[0];
            f.0 = i as u32;
            frequencies.entry(key.clone()).or_default().push(f);
        }
    }
    if !entries.is_empty() {
        return Some(PredicateIndex {
            mode: PredicateMode::Local,
            entries: entries.into_iter().collect(),
            rare: None,
            values,
            frequencies,
        });
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_exhaustion_discards_partial_index() -> Result<()> {
        let mut idx = PredicateBuilder::new(PredicateMode::Local);
        idx.budget = 160;
        idx.observe(&[[0, 1, 2], [1, 0, 2]]);
        idx.words(0, &["<urn:first>", "<urn:second>"]);
        assert_eq!(idx.mode, PredicateMode::Off);
        assert!(idx.entries.is_empty() && idx.ids.is_empty());
        idx.observe(&[[0, 1, 2]]);
        assert!(idx.ids.is_empty());
        Ok(())
    }
}
