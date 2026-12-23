//! Collect optional planning statistics during the existing sorted passes.
use crate::format::Row;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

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
    current: HashMap<u32, Counts>,
    last: [Option<[u32; 2]>; 2],
    remaining: usize,
}
impl Collector {
    pub fn new(enabled: bool) -> Self {
        Self {
            done: BTreeMap::new(),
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
            let distinct = self.last[order].replace([a, b]) != Some([a, b]);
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

    pub fn next_section(&mut self) {
        self.current.clear();
        self.last = [None; 2];
    }
}
