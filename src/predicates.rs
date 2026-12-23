//! Exact, catalog-wide predicate postings. Section ordinals follow catalog
//! order and survive physical compaction. A local ID never crosses a section.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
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
    #[default]
    Frequent,
}
const MIN_SECTIONS: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PredicateIndex {
    pub mode: PredicateMode,
    // Sorted full terms with flat [section] or [section, local ID] lists.
    pub entries: Vec<(String, Vec<u32>)>,
}

pub(crate) struct Postings<'a> {
    data: &'a [u32],
    stride: usize,
}
pub(crate) enum Match {
    Absent,
    Lookup,
    Local(u32),
}
impl Postings<'_> {
    pub fn section(&self, ordinal: usize) -> Match {
        let ordinal = ordinal as u32;
        if self.stride == 1 {
            return if self.data.binary_search(&ordinal).is_ok() {
                Match::Lookup
            } else {
                Match::Absent
            };
        }
        let (pairs, _) = self.data.as_chunks::<2>();
        match pairs.binary_search_by_key(&ordinal, |pair| pair[0]) {
            Ok(i) => Match::Local(pairs[i][1]),
            Err(_) => Match::Absent,
        }
    }
}
impl PredicateIndex {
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
            self.mode != PredicateMode::Off && !self.entries.is_empty(),
            "empty predicate table"
        );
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
    pub(crate) fn lookup(&self, term: &str) -> Option<Postings<'_>> {
        let data = match self
            .entries
            .binary_search_by(|(key, _)| key.as_str().cmp(term))
        {
            Ok(i) => self.entries[i].1.as_slice(),
            Err(_) if self.mode == PredicateMode::Frequent => return None,
            Err(_) => &[],
        };
        Some(Postings {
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
}
impl PredicateBuilder {
    pub fn new(mode: PredicateMode) -> Self {
        Self {
            mode,
            entries: BTreeMap::new(),
            ids: vec![],
            section: 0,
            budget: 8 << 20,
        }
    }
    fn reserve(&mut self, n: usize) -> bool {
        if n > self.budget {
            self.mode = PredicateMode::Off;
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
    pub(crate) fn words(&mut self, first: usize, words: &[String]) {
        if self.mode == PredicateMode::Off {
            return;
        }
        let start = self.ids.partition_point(|&id| (id as usize) < first);
        for j in start..self.ids.len() {
            let id = self.ids[j];
            let Some(term) = words.get(id as usize - first) else {
                break;
            };
            let list = if let Some(list) = self.entries.get_mut(term) {
                list
            } else {
                if !self.reserve(term.len() + 96) {
                    return;
                }
                self.entries.entry(term.clone()).or_default()
            };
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
        let entries: Vec<_> = self
            .entries
            .into_iter()
            .filter(|(_, list)| {
                self.mode != PredicateMode::Frequent || list.len() / 2 >= MIN_SECTIONS
            })
            .collect();
        catalog.predicate_index = (!entries.is_empty()).then_some(PredicateIndex {
            mode: self.mode,
            entries,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_exhaustion_discards_partial_index() -> Result<()> {
        let mut idx = PredicateBuilder::new(PredicateMode::Local);
        idx.budget = 160;
        idx.observe(&[[0, 1, 2], [1, 0, 2]]);
        idx.words(0, &["<urn:first>".into(), "<urn:second>".into()]);
        assert_eq!(idx.mode, PredicateMode::Off);
        assert!(idx.entries.is_empty() && idx.ids.is_empty());
        idx.observe(&[[0, 1, 2]]);
        assert!(idx.ids.is_empty());
        Ok(())
    }
}
