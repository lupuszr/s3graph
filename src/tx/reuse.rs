//! Only immutable syntax and routing constraints survive an HTTP request.
//! Opening a lease and binding it to the selected version always happens anew.
use super::{Database, selective::Selection};
use crate::reader::roots::SharedRoots;
use anyhow::{Context, Result};
use spargebra::{Query, SparqlParser};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

/// Read caches on a Database handle and its clones. A zero budget
/// disables the corresponding cache. Configure before sharing the handle.
#[derive(Clone, Copy, Debug)]
pub struct ReuseOptions {
    /// Admission budget for parsed queries and their graph selections.
    pub query_bytes: usize,
    /// Charged bytes of shared, parsed dictionary roots.
    pub dictionary_bytes: usize,
    /// Retain successful local IBF layout checks within immutable catalog views.
    pub verify_ibf_once: bool,
}

impl Default for ReuseOptions {
    fn default() -> Self {
        Self {
            query_bytes: 64 << 20,
            dictionary_bytes: 0,
            verify_ibf_once: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReuseMetrics {
    pub query_bytes: usize,
    pub query_hits: u64,
    pub dictionary_bytes: usize,
    pub dictionary_hits: u64,
}

impl Database {
    pub fn with_reuse_options(mut self, options: ReuseOptions) -> Result<Self> {
        let backend = Arc::get_mut(&mut self.0).context("database already shared")?;
        backend.reuse = Reuse::new(options);
        backend.prepared.clear();
        Ok(self)
    }

    pub fn reuse_metrics(&self) -> ReuseMetrics {
        let reuse = &self.0.reuse;
        let (dictionary_bytes, dictionary_hits) =
            reuse.roots.as_ref().map_or((0, 0), |cache| cache.metrics());
        ReuseMetrics {
            query_bytes: reuse.cache.lock().unwrap().used,
            query_hits: reuse.hits.load(Relaxed),
            dictionary_bytes,
            dictionary_hits,
        }
    }
}

pub(super) struct Parsed {
    pub query: Arc<Query>,
    pub selection: Option<Selection>,
}
struct Entry {
    text: Box<str>,
    union: bool,
    plan: Arc<Parsed>,
    bytes: usize,
}
#[derive(Default)]
struct Plans {
    used: usize,
    entries: VecDeque<Entry>,
}

pub(super) struct Reuse {
    limit: usize,
    cache: Mutex<Plans>,
    hits: AtomicU64,
    pub roots: Option<Arc<SharedRoots>>,
    pub verify_ibf_once: bool,
}

impl Default for Reuse {
    fn default() -> Self {
        Self::new(ReuseOptions::default())
    }
}

impl Reuse {
    fn new(options: ReuseOptions) -> Self {
        Self {
            limit: options.query_bytes,
            roots: (options.dictionary_bytes > 0)
                .then(|| Arc::new(SharedRoots::new(options.dictionary_bytes))),
            verify_ibf_once: options.verify_ibf_once,
            cache: Mutex::default(),
            hits: AtomicU64::new(0),
        }
    }

    pub fn clear(&self) {
        *self.cache.lock().unwrap() = Plans::default();
        if let Some(roots) = &self.roots {
            roots.clear();
        }
    }

    pub fn parse(&self, text: &str, union: bool, lazy: bool) -> Result<Arc<Parsed>> {
        // Charge the source, an estimate for the owned syntax tree, and the
        // actual selection strings separately. Cap the number of plans too.
        // Parser configuration and lazy routing are fixed per database.
        const MAX_PLANS: usize = 8;
        let base = text.len().saturating_mul(4).saturating_add(8192);
        if base <= self.limit {
            let mut cache = self.cache.lock().unwrap();
            if let Some(i) = cache
                .entries
                .iter()
                .position(|e| e.union == union && e.text.as_ref() == text)
            {
                let hit = cache.entries.remove(i).unwrap();
                let plan = hit.plan.clone();
                cache.entries.push_front(hit);
                self.hits.fetch_add(1, Relaxed);
                return Ok(plan);
            }
        }
        let query = Arc::new(SparqlParser::new().parse_query(text)?);
        let selection = if lazy {
            Selection::parse(&query, union)
        } else {
            None
        };
        let plan = Arc::new(Parsed { query, selection });
        if base <= self.limit {
            let bytes = base.saturating_add(plan.selection.as_ref().map_or(0, Selection::charge));
            if bytes <= self.limit {
                let entry = Entry {
                    text: text.into(),
                    union,
                    bytes,
                    plan: plan.clone(),
                };
                // Deallocating an evicted syntax tree can be expensive. Keep
                // that work out of the critical section for other readers.
                let mut evicted = Vec::new();
                let mut cache = self.cache.lock().unwrap();
                if !cache
                    .entries
                    .iter()
                    .any(|e| e.union == union && e.text == entry.text)
                {
                    while cache.used > self.limit - bytes || cache.entries.len() >= MAX_PLANS {
                        let old = cache.entries.pop_back().unwrap();
                        cache.used -= old.bytes;
                        evicted.push(old);
                    }
                    cache.used += bytes;
                    cache.entries.push_front(entry);
                }
            }
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyed_by_exact_source_and_union_with_bounded_admission() -> Result<()> {
        let q = "SELECT ?s WHERE { ?s ?p ?o }";
        let cache = Reuse::new(ReuseOptions {
            query_bytes: 64 << 10,
            ..Default::default()
        });
        let first = cache.parse(q, false, true)?;
        assert!(Arc::ptr_eq(&first, &cache.parse(q, false, true)?));
        assert!(!Arc::ptr_eq(&first, &cache.parse(q, true, true)?));
        assert!(cache.parse("broken", false, true).is_err());
        for i in 0..12 {
            cache.parse(&format!("{q} #{i}"), false, true)?;
            assert!(cache.cache.lock().unwrap().used <= cache.limit);
        }
        assert!(!Arc::ptr_eq(&first, &cache.parse(q, false, true)?));
        cache.clear();
        assert_eq!(cache.cache.lock().unwrap().used, 0);
        let large = format!("{q} #{}", "x".repeat(64 << 10));
        cache.parse(&large, false, true)?;
        assert_eq!(cache.cache.lock().unwrap().used, 0);
        Ok(())
    }
}
