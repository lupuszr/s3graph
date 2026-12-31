//! Optional, process-local negative probes. A scan may retain a Bloom filter
//! for a later reader of exactly the same authenticated dictionary root.
use super::*;

pub struct DictionaryFilter {
    pub(super) root: [u8; 32],
    pub(super) bits: Vec<u64>,
}

impl DictionaryFilter {
    pub fn bytes(&self) -> usize {
        self.bits.len() * 8
    }
    pub(super) fn hash(word: &[u8]) -> u64 {
        let mut h = DefaultHasher::new();
        h.write(word);
        h.finish()
    }
    fn mask(&self, code: u64) -> (usize, u64) {
        let slot = ((code as u32 as u64 * self.bits.len() as u64) >> 32) as usize;
        let bits = (0..5).fold(0, |m, i| m | (1 << ((code >> (32 + 6 * i)) & 63)));
        (slot, bits)
    }
    fn contains(&self, word: &[u8]) -> bool {
        let (slot, mask) = self.mask(Self::hash(word));
        self.bits[slot] & mask == mask
    }
}

impl View<'_> {
    /// Group a leaf's output IDs before choosing a transfer unit. A full
    /// page saves a round trip per adjacent frame in a dense scan.
    pub(crate) fn gather_frames(&self, d: &Dict, ids: impl Iterator<Item = u32>) -> Result<()> {
        let mut masks = std::collections::BTreeMap::<usize, u32>::new();
        for id in ids {
            let id = id as usize;
            ensure!(id < d.n, "invalid dictionary ID");
            *masks.entry(id / TERMS).or_default() |= 1 << (id % TERMS / d.frame_terms);
        }
        let mut ordinary = Vec::new();
        let mut frames = Vec::new();
        let mut remaining = self.rd.cache.borrow().limit;
        for (index, mask) in masks {
            let pin = &d.pages[index];
            let Some(group) = d.frames.page(index) else {
                ordinary.push(pin);
                continue;
            };
            if self.rd.cache.borrow().items.contains(&key(self.i, pin)) {
                continue;
            }
            let all = mask.count_ones() as usize == group.len();
            if all && pin.1 as usize <= remaining {
                remaining -= pin.1 as usize;
                self.page(pin, Kind::Framed)?;
            } else {
                for (j, frame) in group.iter().enumerate() {
                    if mask & (1 << j) != 0 {
                        frames.push(&frame.pin);
                    }
                }
            }
        }
        self.gather(&ordinary, Kind::Framed)?;
        self.gather(&frames, Kind::Dictionary(true))
    }

    /// Visit all terms in ID order. Return a filter only after every page
    /// passes integrity checks and every term has been visited successfully.
    pub fn scan_terms(
        &self,
        mut visit: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<DictionaryFilter> {
        self.scan_hashed(|word, _| visit(word))
    }
    pub(super) fn scan_hashed(
        &self,
        mut visit: impl FnMut(&[u8], u64) -> Result<()>,
    ) -> Result<DictionaryFilter> {
        let d = self.dict()?;
        let mut filter = DictionaryFilter {
            root: self.s.root().3,
            bits: vec![0; (d.n * 10).div_ceil(64)],
        };
        self.visit_dictionary(|_, w| {
            let code = DictionaryFilter::hash(w);
            let (slot, mask) = filter.mask(code);
            filter.bits[slot] |= mask;
            visit(w, code)
        })?;
        Ok(filter)
    }
    pub(super) fn visit_dictionary(
        &self,
        mut visit: impl FnMut(usize, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let d = self.dict()?;
        let mut id = 0;
        for pages in d.pages.chunks(32) {
            self.gather(&pages.iter().collect::<Vec<_>>(), Kind::dictionary(&d))?;
            for pin in pages {
                // This operation visits every term. Verify the whole page
                // (including its offset table) with one read even when gather
                // could not merge it with a neighboring page.
                if d.frames.page(id / TERMS).is_some() {
                    self.page(pin, Kind::Framed)?;
                }
                let end = (id + TERMS).min(d.n);
                while id < end {
                    let bytes = self.dictionary_block(&d, id)?;
                    let block = d.block(id / TERMS, id % TERMS / d.frame_terms, &bytes)?;
                    for j in 0..block.count {
                        let w = block.word(j)?;
                        visit(id + j, &w)?;
                    }
                    id += block.count;
                }
            }
        }
        ensure!(id == d.n);
        Ok(())
    }
}

impl Reader {
    /// Unmatched roots always fall back to the ordinary lookup. The caller
    /// chooses which completed scans to retain within its memory budget.
    pub fn retain_dictionary_filter(
        &mut self,
        filter: impl Into<std::sync::Arc<DictionaryFilter>>,
    ) {
        let filter = filter.into();
        self.filters.insert(filter.root, filter);
    }
    pub(crate) fn may_match_terms(
        &self,
        section: SectionRef<'_>,
        pattern: &[Option<String>; 3],
    ) -> bool {
        self.filters.is_empty()
            || self.filters.get(&section.root().3).is_none_or(|f| {
                pattern
                    .iter()
                    .flatten()
                    .all(|word| f.contains(word.as_bytes()))
            })
    }
}
