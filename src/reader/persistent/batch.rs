//! Read verified external partitions in bounded waves. Only one cache entry
//! per distinct page. The exact evaluator retains the original binding order.
use super::*;
use crate::predicates::Postings;
#[cfg(feature = "lateral")]
use crate::reader::{BATCH, PREFETCH_BYTES};
#[cfg(feature = "lateral")]
use oxrdf::Term;
#[cfg(feature = "lateral")]
use rayon::prelude::*;
#[cfg(feature = "lateral")]
use std::collections::BTreeMap;

fn cache_key(start: u64, n: usize) -> crate::reader::Key {
    (usize::MAX, start, (n as u32) | 0x8000_0000)
}

impl Directory<'_> {
    pub(super) fn cached(&self, rd: &Reader, role: usize, h: u64) -> bool {
        let (off, n, _) = self.range(role, h);
        n == 0 || rd.cache.borrow().items.contains(&cache_key(off, n))
    }
}

impl Reader {
    pub(super) fn direct_cheaper(&self, slots: &[Hit], bytes: usize) -> bool {
        // Bound the CPU work as well. An uncached exact probe must at least
        // read a dictionary frame, and usually the dictionary root too.
        slots.len() <= 4
            && slots
                .iter()
                .map(|&(i, j, _)| {
                    let Some(s) = self.catalog.sections(i).nth(j) else {
                        return usize::MAX;
                    };
                    if self.has_small(i, s) {
                        return 0;
                    }
                    let pin = s.root();
                    let hot = self.roots.borrow().contains(&(i, s.start))
                        || self
                            .cache
                            .borrow()
                            .items
                            .contains(&crate::reader::key(i, &pin));
                    8192 + if hot { 0 } else { pin.1 as usize }
                })
                .fold(0, usize::saturating_add)
                <= bytes
    }

    /// Return an exact short posting list only. A missing or partial list is unknown.
    pub(super) fn shortlist(&self, p: &str, slots: &[(usize, usize)]) -> Option<Vec<Hit>> {
        let posting = self.catalog.lookup(p)?;
        let at = |id: usize| slots.get(id).map(|&(i, j)| (i, j, id));
        match posting {
            Postings::Presence(v) if v.len() <= 4 => v
                .iter()
                .map(|b| at(u32::from_le_bytes(*b) as usize))
                .collect(),
            Postings::Local(v) if v.len() <= 4 => v
                .iter()
                .map(|b| at(u32::from_le_bytes(b[..4].try_into().unwrap()) as usize))
                .collect(),
            Postings::Exact { data, stride } if data.len() <= 4 * stride => data
                .chunks_exact(stride)
                .map(|b| at(b[0] as usize))
                .collect(),
            _ => None,
        }
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn routing_eligible_for_cost(
        &self,
        pat: &[Option<String>; 3],
        scope: crate::routing::Scope,
    ) -> bool {
        let mut pat = pat.clone();
        if pat[0].is_none() && pat[2].is_none() {
            pat[0] = Some(String::new());
        }
        !self.catalog.ibf_directory().is_empty() && self.routing_eligible(&pat, scope, None)
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn routing_cost(&self, role: usize, term: Option<&str>) -> (f64, f64) {
        let Ok(Some(Routing::External { slots, layout })) = self.disk_routing() else {
            return (0., 0.);
        };
        let Ok(dir) = Directory::open(self.catalog.ibf_directory(), slots.len(), *layout, true)
        else {
            return (0., 0.);
        };
        if let Some(term) = term {
            let h = hash(term.as_bytes());
            if dir.cached(self, role, h) {
                return (0., 0.);
            }
            return (dir.range(role, h).1 as f64, 1.);
        }
        (dir.len() as f64 / (2 * dir.buckets) as f64, 1.)
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn external_probes(&self) -> bool {
        self.optimizations.partition_probes
            && !self.catalog.ibf_directory().is_empty()
            && self.interleaved.is_none()
            && self.auto_ibf.enabled()
            && !self.policy.single
            && !self.policy.full
            && self.memory.options.workspace_bytes == 0
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn batch_eligible(&self, p: &str) -> bool {
        if !self.external_probes() {
            return false;
        }
        let scope = if self.policy.union {
            crate::routing::Scope::All
        } else {
            crate::routing::Scope::One(None)
        };
        let postings = self.catalog.lookup(p);
        self.segments_for(scope, true)
            .flat_map(|(i, base)| base..base + self.catalog.sections(i).len())
            .filter(|&id| {
                !matches!(
                    postings.as_ref().map(|p| p.section(id)),
                    Some(crate::predicates::Match::Absent)
                )
            })
            .take(8)
            .count()
            == 8
    }

    #[cfg(feature = "lateral")]
    pub(crate) fn warm_partitions(&self, role: usize, terms: &[&Term]) -> Result<()> {
        if !self.external_probes() || terms.len() < 2 {
            return Ok(());
        }
        self.check_cancelled()?;
        let Some(Routing::External { slots, layout }) = self.disk_routing()? else {
            return Ok(());
        };
        let dir = Directory::open(self.catalog.ibf_directory(), slots.len(), *layout, true)?;
        let mut pages = BTreeMap::new();
        for t in terms {
            let h = hash(t.to_string().as_bytes());
            if !dir.cached(self, role, h) {
                let (off, n, pin) = dir.range(role, h);
                pages.insert(off, (n, pin));
            }
        }
        let bytes = pages.values().map(|x| x.0).sum::<usize>();
        if pages.len() < 2 || bytes > (self.cache_limit() / 4).min(PREFETCH_BYTES as usize) {
            return Ok(());
        }
        // Never speculate with the last quarter of the I/O budget. A query
        // with a small explicit budget uses demand reads instead.
        {
            let m = self.stats.borrow();
            if bytes as u64 > self.limits.bytes.saturating_sub(m.bytes) / 4
                || pages.len() as u64 > self.limits.reads.saturating_sub(m.reads) / 4
            {
                return Ok(());
            }
        }
        let mut jobs: Vec<(u64, usize)> = Vec::new();
        for (&off, &(n, _)) in &pages {
            if let Some((start, len)) = jobs.last_mut()
                && *start + *len as u64 == off
                && (*len + n) as u64 <= self.policy.max_range_bytes
            {
                *len += n;
            } else {
                jobs.push((off, n));
            }
        }
        let store = &*self.source;
        let pool = self
            .shared_pool
            .as_deref()
            .unwrap_or(&self.pool)
            .get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(BATCH).build())
            .as_ref()
            .map_err(|e| anyhow::anyhow!("prefetch pool: {e}"))?;
        for wave in jobs.chunks(BATCH) {
            self.check_cancelled()?;
            for &(_, n) in wave {
                self.account(None, n)?;
            }
            let total = dir.len();
            let chunks = pool.install(|| {
                wave.par_iter()
                    .map(|&(start, n)| store.get(OBJECT, start, n, total))
                    .collect::<Result<Vec<_>>>()
            })?;
            self.record(|m| m.ibf_batches += 1);
            for (&(start, n), bytes) in wave.iter().zip(chunks) {
                ensure!(bytes.len() == n, "short IBF batch");
                let mut parts = Vec::new();
                for (&off, &(size, pin)) in pages.range(start..start + n as u64) {
                    let at = (off - start) as usize;
                    let part = bytes.slice(at..at + size);
                    ensure!(
                        &Sha256::digest(&part)[..] == pin,
                        "IBF page digest mismatch"
                    );
                    parts.push((cache_key(off, size), part));
                }
                self.record(|m| {
                    m.ibf_page_reads += 1;
                    m.ibf_page_bytes += n as u64;
                });
                self.cache.borrow_mut().put_shared(n, parts);
            }
        }
        Ok(())
    }
}

#[cfg(feature = "lateral")]
impl Reader {
    /// Count each missing range once. Reuse authenticated, resident masks
    /// without promoting them in the LRU or issuing any speculative reads.
    /// A set bit in the returned vector means the mask for that key is unknown.
    pub(crate) fn probe_ranges(
        &self,
        role: usize,
        keys: &[String],
        mut resident: impl FnMut(usize, usize),
    ) -> Result<Option<(crate::planner::cost::IoCost, Vec<bool>)>> {
        let Some(Routing::External { slots, layout }) = self.disk_routing()? else {
            return Ok(None);
        };
        let dir = Directory::open(self.catalog.ibf_directory(), slots.len(), *layout, true)?;
        let mut ranges = BTreeMap::new();
        let mut unknown = Vec::with_capacity(keys.len());
        let cache = self.cache.borrow();
        for (k, key) in keys.iter().enumerate() {
            let h = hash(key.as_bytes());
            let (off, n, _) = dir.range(role, h);
            let mut cold = false;
            if n > 0 {
                if let Some(page) = cache.items.peek(&cache_key(off, n)) {
                    probe(&page.data, dir.count, h, |id| resident(id, k))?;
                } else {
                    ranges.insert(off, n as u64);
                    cold = true;
                }
            }
            unknown.push(cold);
        }
        let mut cost = crate::planner::cost::IoCost::default();
        for &size in ranges.values() {
            cost.add(size);
        }
        Ok(Some((cost, unknown)))
    }
}
