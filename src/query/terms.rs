//! Local IDs expire at the dictionary boundary. Only fully expanded,
//! verified RDF spellings can identify a term across sections.
use crate::reader::Metrics;
use anyhow::Result;
use lru::LruCache;
use oxrdf::Term;
use std::{borrow::Cow, rc::Rc};

// Charge the spelling, parsed payload, and an allowance for the entry,
// reference counts and hash table. The leaf holds its own bounded handles.
const LIMIT: usize = 1 << 20;
fn charge(len: usize) -> usize {
    192 + 2 * len
}

/// A scan over mostly distinct dictionaries should not keep churning the
/// LRU. Sample again after 16 leaves in case the next sections overlap.
#[derive(Default)]
pub(super) struct ReuseWindow {
    hits: usize,
    misses: usize,
    skip: usize,
}
impl ReuseWindow {
    pub(super) fn next_leaf(&mut self) -> bool {
        if self.hits + self.misses >= 1024 {
            self.skip = if self.hits * 16 < self.misses { 16 } else { 0 };
            self.hits = 0;
            self.misses = 0;
        }
        let active = self.skip == 0;
        self.skip = self.skip.saturating_sub(1);
        active
    }
}

pub(crate) struct TermCache {
    entries: LruCache<Box<[u8]>, Rc<Term>>,
    bytes: usize,
}
impl Default for TermCache {
    fn default() -> Self {
        Self {
            entries: LruCache::unbounded(),
            bytes: 0,
        }
    }
}
impl TermCache {
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn resolve(
        &mut self,
        word: Cow<'_, [u8]>,
        stats: Option<&mut Metrics>,
        window: &mut ReuseWindow,
    ) -> Result<Rc<Term>> {
        if let Some(term) = self.entries.get(word.as_ref()) {
            if let Some(stats) = stats {
                stats.term_hits += 1;
            }
            window.hits += 1;
            return Ok(term.clone());
        }
        if let Some(stats) = stats {
            stats.term_misses += 1;
        }
        window.misses += 1;
        let term = Rc::new(std::str::from_utf8(&word)?.parse::<Term>()?);
        let size = charge(word.len());
        if size > LIMIT {
            return Ok(term);
        }
        while self.bytes + size > LIMIT {
            let (key, _) = self.entries.pop_lru().expect("charged term cache");
            self.bytes -= charge(key.len());
        }
        self.bytes += size;
        self.entries
            .put(word.into_owned().into_boxed_slice(), term.clone());
        Ok(term)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eviction_preserves_live_handles_and_full_keys() -> Result<()> {
        let mut cache = TermCache::default();
        let mut stats = Metrics::default();
        let mut window = ReuseWindow::default();
        let mut resolve = |text: &str| {
            cache.resolve(
                Cow::Borrowed(text.as_bytes()),
                Some(&mut stats),
                &mut window,
            )
        };
        let first = resolve("<urn:a>")?;
        assert!(Rc::ptr_eq(&first, &resolve("<urn:a>")?));
        for i in 0..80 {
            resolve(&format!("\"{i}{}\"", "x".repeat(9000)))?;
        }
        let again = resolve("<urn:a>")?;
        assert_eq!(first, again);
        assert!(!Rc::ptr_eq(&first, &again));
        assert!(cache.bytes() <= LIMIT);
        assert_eq!(stats.term_hits, 1);
        Ok(())
    }

    #[test]
    fn low_reuse_bypasses_then_resamples() {
        let mut window = ReuseWindow {
            misses: 1500,
            ..Default::default()
        };
        assert!(!(0..16).any(|_| window.next_leaf()));
        assert!(window.next_leaf());
        window.hits = 1100;
        assert!(window.next_leaf());
    }
}
