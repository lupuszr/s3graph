//! Collect optional planning statistics during the existing sorted passes.
use crate::format::Row;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, HashMap},
};

fn fingerprint(term: &str) -> u64 {
    u64::from_le_bytes(Sha256::digest(term.as_bytes())[..8].try_into().unwrap())
}

fn combine(p: u64, subject: bool, value: u64) -> u64 {
    let digest = Sha256::new()
        .chain_update(p.to_le_bytes())
        .chain_update([u8::from(subject)])
        .chain_update(value.to_le_bytes())
        .finalize();
    u64::from_le_bytes(digest[..8].try_into().unwrap())
}

#[cfg(feature = "lateral")]
pub(crate) fn value_key(predicate: &str, subject: bool, value: &str) -> u64 {
    combine(fingerprint(predicate), subject, fingerprint(value))
}

// Only complete runs compete for slots. Selected local IDs are resolved in
// the existing dictionary pass, so even long literals need no retained copy.
type Run = Reverse<(u32, u32, bool, u32)>;
const PER_SECTION: usize = 256;
const MAX_HINTS: usize = 8192;
#[derive(Default)]
struct Common {
    lengths: [u32; 2],
    candidates: BinaryHeap<Run>,
    hashes: BTreeMap<u32, u64>,
}
impl Common {
    fn finish(&mut self, order: usize, pair: Option<[u32; 2]>) {
        let count = std::mem::take(&mut self.lengths[order]);
        if count < 8 {
            return;
        }
        let Some([a, b]) = pair else { return };
        let run = if order == 0 {
            Reverse((count, b, true, a))
        } else {
            Reverse((count, a, false, b))
        };
        if self.candidates.len() < PER_SECTION {
            self.candidates.push(run);
        } else if run < *self.candidates.peek().unwrap() {
            *self.candidates.peek_mut().unwrap() = run;
        }
    }
}

/// Section ordinal, triples, distinct subjects, distinct objects and bytes
/// in POS leaves touching this predicate. Shared leaves count once per key.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Frequency(pub u32, pub u64, pub u64, pub u64, pub u64);

#[derive(Default)]
struct Counts {
    triples: u64,
    subjects: u64,
    objects: u64,
    bytes: u64,
}

pub(crate) struct Collector {
    pub done: BTreeMap<String, Vec<Frequency>>,
    pub values: Vec<(u32, u64, u32)>,
    common: Common,
    current: HashMap<u32, Counts>,
    last: [Option<[u32; 2]>; 2],
    remaining: usize,
}
impl Collector {
    pub fn new(enabled: bool) -> Self {
        Self {
            done: BTreeMap::new(),
            values: vec![],
            common: Common::default(),
            current: HashMap::new(),
            last: [None; 2],
            remaining: if enabled { 2 << 20 } else { 0 },
        }
    }

    pub fn observe(&mut self, order: usize, rows: &[Row], bytes: usize) {
        if self.remaining < 192 && self.current.is_empty() {
            return;
        }
        let mut page_predicate = None;
        for &[a, b, _] in rows {
            // Adjacent equal (S,P) and (P,O) pairs can span leaf boundaries.
            let previous = self.last[order].replace([a, b]);
            let distinct = previous != Some([a, b]);
            if self.values.len() < MAX_HINTS {
                if distinct {
                    self.common.finish(order, previous);
                }
                self.common.lengths[order] = self.common.lengths[order].saturating_add(1);
            }
            if order == 0 {
                if distinct {
                    if !self.current.contains_key(&b) {
                        if self.remaining < 192 {
                            continue;
                        }
                        self.remaining -= 192;
                    }
                    self.current.entry(b).or_default().subjects += 1;
                }
            } else if let Some(counts) = self.current.get_mut(&a) {
                counts.triples += 1;
                counts.objects += u64::from(distinct);
                if page_predicate != Some(a) {
                    counts.bytes += bytes as u64;
                    page_predicate = Some(a);
                }
            }
        }
    }

    pub fn record(&mut self, section: u32, id: u32, term: &str) {
        if let Some(c) = self.current.remove(&id)
            && c.triples != 0
            && term.len() <= self.remaining
        {
            self.remaining -= term.len();
            self.done
                .entry(term.to_owned())
                .or_default()
                .push(Frequency(
                    section, c.triples, c.subjects, c.objects, c.bytes,
                ));
        }
    }

    pub fn words(&mut self, first: usize, words: &[impl AsRef<str>]) {
        if first == 0 {
            for order in 0..2 {
                self.common.finish(order, self.last[order]);
            }
            for &Reverse((_, p, _, v)) in &self.common.candidates {
                if self.current.contains_key(&p) {
                    self.common.hashes.insert(p, 0);
                    self.common.hashes.insert(v, 0);
                }
            }
        }
        let first = first as u32;
        for (&id, slot) in self
            .common
            .hashes
            .range_mut(first..first.saturating_add(words.len() as u32))
        {
            *slot = fingerprint(words[(id - first) as usize].as_ref());
        }
    }

    pub fn next_section(&mut self, section: u32) {
        let start = self.values.len();
        for Reverse((n, p, subject, v)) in self.common.candidates.drain() {
            if let (Some(&p), Some(&v)) = (self.common.hashes.get(&p), self.common.hashes.get(&v)) {
                self.values.push((section, combine(p, subject, v), n));
            }
        }
        self.values[start..].sort_unstable();
        if start < self.values.len() {
            // Previous sections are already sorted and distinct.
            let mut next = start;
            for i in start..self.values.len() {
                if next == start || self.values[next - 1].1 != self.values[i].1 {
                    self.values[next] = self.values[i];
                    next += 1;
                }
            }
            self.values.truncate(next);
            self.values.truncate(MAX_HINTS);
        }
        self.common.hashes.clear();
        self.current.clear();
        self.last = [None; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_span_pages_and_resolve_across_dictionary_blocks() {
        let mut c = Collector::new(true);
        // Eight objects for subject A and nine subjects for object A.
        // The row (A, P, A) is shared by both runs.
        let mut rows: Vec<Row> = (0..8).map(|o| [0, 1, o]).collect();
        rows.extend((1..9).map(|s| [s, 1, 0]));
        for page in rows.chunks(3) {
            c.observe(0, page, 24);
        }
        let mut pos: Vec<_> = rows.iter().map(|&[s, p, o]| [p, o, s]).collect();
        pos.sort_unstable();
        for page in pos.chunks(4) {
            c.observe(1, page, 24);
        }
        c.words(0, &["<a>"]);
        c.words(1, &["<p>", "<b>"]);
        c.record(2, 1, "<p>");
        c.next_section(2);
        let key = |subject| combine(fingerprint("<p>"), subject, fingerprint("<a>"));
        let mut expected = [(2, key(true), 8), (2, key(false), 9)];
        expected.sort_unstable();
        assert_eq!(c.values, expected);
        let Frequency(_, n, s, o, _) = c.done["<p>"][0];
        assert_eq!((n, s, o), (16, 9, 8));
        c.words(0, &["<a>", "<p>"]);
        c.next_section(3);
        assert_eq!(c.values, expected);
    }

    #[test]
    fn bounded_heap_retains_the_largest_runs_including_the_last() {
        let mut top = Common::default();
        for n in 1..=512 {
            top.lengths[1] = n;
            top.finish(1, Some([1, n]));
        }
        assert_eq!(top.candidates.len(), PER_SECTION);
        assert_eq!(top.candidates.peek(), Some(&Reverse((257, 1, false, 257))));
        assert!(top.candidates.iter().any(|v| v.0.0 == 512));
    }
}
