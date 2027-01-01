//! Fuse revision discovery with the immutable delta inventory. A cached
//! parent alone cannot tell us whether another writer just published a delta.
use super::super::backend::RevisionPage;
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Per-graph history writes. A missing discovery override selects adaptive
/// S3 discovery. Readers always accept both standalone and embedded forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevisionOptions {
    /// Use the inventory to prove absence of a journal receipt.
    pub probe: Option<bool>,
    /// Store the revision with its insert or observed delete.
    pub inline: bool,
    /// Validate a previously decoded gate against its listed ETag.
    pub parent: Option<bool>,
}

impl Default for RevisionOptions {
    fn default() -> Self {
        Self {
            probe: None,
            inline: true,
            parent: None,
        }
    }
}

impl RevisionOptions {
    pub(super) fn discovery_enabled(self, remote: bool) -> bool {
        self.probe.unwrap_or(remote) || (remote && self.parent.unwrap_or(true))
    }
}

// Bound the cold probe without adding a calibration round trip. Only the
// speculative LIST is capped. Ordinary graph discovery still paginates.
const INITIAL_KEYS_PER_GET: usize = 256;
const PAGE_KEYS: usize = 1000;
const RECHECK_AFTER: usize = 128;

#[derive(Default)]
struct Discovery {
    writes: AtomicUsize,
    root_after: AtomicUsize,
    graph_after: AtomicUsize,
    keys_per_get: AtomicUsize,
}

#[derive(Clone, Copy, Debug)]
struct Plan {
    step: usize,
    parent: bool,
    probe: bool,
    limit: Option<usize>,
}
impl Plan {
    fn savings(self) -> usize {
        usize::from(self.probe) + usize::from(self.parent)
    }
}

impl Discovery {
    fn plan(&self, opts: RevisionOptions, remote: bool) -> Option<Plan> {
        if !opts.discovery_enabled(remote) {
            return None;
        }
        let step = self.writes.fetch_add(1, Ordering::Relaxed);
        let root_after = self.root_after.load(Ordering::Relaxed);
        let graph_after = self.graph_after.load(Ordering::Relaxed);
        let parent = remote && opts.parent.unwrap_or(true) && step >= root_after;
        // If we are listing the whole prefix anyway, the journal check
        // costs nothing extra, even during a narrower probe's cooldown.
        let probe = opts.probe.unwrap_or(remote) && (parent || step >= graph_after);
        let bounded = if parent {
            opts.parent.is_none()
        } else {
            opts.probe.is_none()
        };
        if !parent && !probe {
            return None;
        }
        let mut plan = Plan {
            step,
            parent,
            probe,
            limit: None,
        };
        if bounded {
            let learned = self.keys_per_get.load(Ordering::Relaxed);
            let retry = step == if parent { root_after } else { graph_after };
            let per_get = if learned == 0 || retry {
                learned.max(INITIAL_KEYS_PER_GET)
            } else {
                learned
            };
            plan.limit = Some((per_get * plan.savings()).min(PAGE_KEYS));
        }
        Some(plan)
    }

    // Approximate a saved GET by the time to the LIST response headers.
    // Include XML decoding in effective throughput. Reserve a quarter of
    // the saving for variability and work not captured by the body timer.
    fn capacity(&self, page: &RevisionPage) -> usize {
        if page.keys == 0 || page.bytes == 0 || page.transfer_and_decode.is_zero() {
            return INITIAL_KEYS_PER_GET;
        }
        let bytes_per_second = page.bytes as f64 / page.transfer_and_decode.as_secs_f64();
        let budget = bytes_per_second * page.latency.as_secs_f64() * 0.75;
        let bytes_per_key = page.bytes as f64 / page.keys as f64;
        let sample = ((budget / bytes_per_key) as usize).clamp(1, PAGE_KEYS);
        // Ignore tiny buffered responses when extrapolating to larger pages.
        // They still participate in the decision for the current inventory.
        if page.bytes >= 8192 {
            let _ = self
                .keys_per_get
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                    Some(if old == 0 {
                        sample
                    } else {
                        (3 * old + sample).div_ceil(4)
                    })
                });
        }
        sample
    }

    fn record(&self, plan: Plan, page: &RevisionPage) {
        let partial = page.names.is_none();
        let adaptive = plan.limit.is_some();
        let capacity = if adaptive {
            self.capacity(page)
        } else {
            INITIAL_KEYS_PER_GET
        };
        let expensive = adaptive && page.keys > plan.savings() * capacity;
        let no_validator = adaptive && plan.parent && page.tag.is_empty();
        if !partial && !expensive && !no_validator {
            return;
        }
        let next = plan.step.saturating_add(RECHECK_AFTER + 1);
        if plan.parent {
            self.root_after.fetch_max(next, Ordering::Relaxed);
        }
        // Large RDF packs can make the root expensive even if tx-g is
        // tiny. Try the narrower prefix unless it is already too large.
        // If a partial page is already dominated by tx-g keys, avoid
        // immediately paying for another large speculative LIST.
        let narrowed = if partial {
            capacity.min(INITIAL_KEYS_PER_GET)
        } else {
            capacity
        };
        if !plan.parent || page.graph_keys > narrowed {
            self.graph_after.fetch_max(next, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
pub(super) struct Capture {
    pub options: RevisionOptions,
    known: Mutex<Option<(Gate, String)>>,
    discovery: Discovery,
    marked: AtomicBool,
}

pub(super) const MARKER: &str = "tx-gb-01";
const MAGIC: &[u8; 8] = b"R226EMB1";
impl Capture {
    pub fn remember(&self, gate: Gate, tag: String) {
        *self.known.lock().unwrap() = Some((gate, tag));
    }
}

impl GraphDatabase {
    #[must_use]
    pub fn with_revision_options(mut self, options: RevisionOptions) -> Self {
        self.capture.options = options;
        self
    }

    // Let offline reclamation skip all delta headers in stores that have
    // never enabled embedded history. Publish the marker before the first one.
    pub(super) fn mark_embedded(&self) -> Result<()> {
        if !self.capture.marked.load(Ordering::Acquire) {
            let marker = storage::seal(MARKER, MAGIC.to_vec());
            if !self.put_verified(MARKER, marker.clone())? {
                ensure!(
                    self.db
                        .read_physical(MARKER, 40)?
                        .is_some_and(|(b, _)| b == marker),
                    "invalid revision marker"
                );
            }
            self.capture.marked.store(true, Ordering::Release);
        }
        Ok(())
    }

    // Capture an operation's inputs and, optionally, prove its journal key
    // absent. A partial listing is never usable for either decision.
    pub(super) fn capture_parent(&self, k: delta::Key) -> Result<Option<(Cut, bool)>> {
        if self.mode != Mode::Tombstones {
            return Ok(None);
        }
        let discovery = &self.capture.discovery;
        let Some(plan) = discovery.plan(self.capture.options, self.remote()) else {
            return Ok(None);
        };
        let before = *self.gate.lock().unwrap();
        let (names, tag) = if self.remote() {
            let page = self
                .db
                .revision_page(if plan.parent { "" } else { "tx-g" }, plan.limit)?;
            discovery.record(plan, &page);
            let Some(names) = page.names else {
                return Ok(None);
            };
            (names, page.tag)
        } else {
            // A concurrent readdir can span a publication. Let the ordinary
            // graph-scoped retry loop resolve the new parent in that case.
            let names = match self.db.observed_keys("tx-g") {
                Err(e) if e.is::<Conflict>() => return Ok(None),
                result => result?,
            };
            (names, String::new())
        };
        let gate = if plan.parent && !tag.is_empty() {
            let cached = self
                .capture
                .known
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|(g, t)| (t == &tag).then_some(*g));
            if let Some(gate) = cached {
                gate
            } else {
                let (g, t) = Gate::read(&self.db)?;
                ensure!(g.mode == self.mode, "incompatible graph publication mode");
                let matched = t == tag;
                self.capture.remember(g, t);
                *self.gate.lock().unwrap() = g;
                if !matched {
                    return Ok(None);
                }
                g
            }
        } else {
            if self.refresh()? != before {
                return Ok(None);
            }
            before
        };
        if !gate.active() {
            return Ok(None);
        }
        let skip = plan.probe
            && !names.contains(&format!(
                "{}{}{}",
                revisions::JOURNAL,
                hex::encode(k.0),
                hex::encode(k.1)
            ));
        let prefix = format!("{}{}", delta::PREFIX, hex::encode(k.0));
        let graph_keys = names
            .into_iter()
            .filter(|n| n.starts_with(&prefix))
            .collect();
        let base = self.inherited(gate.base)?;
        let cut = self.resolve_names(
            gate,
            Some(k.0),
            Self::graph_base(&base, k.0, true),
            graph_keys,
        )?;
        Ok(Some((cut, skip)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(keys: usize, graph_keys: usize, latency_ms: u64, body_ms: u64) -> RevisionPage {
        let mut page = RevisionPage::default();
        page.names = Some(Vec::new());
        page.tag = "tag".into();
        page.bytes = keys * 400;
        page.keys = keys;
        page.latency = std::time::Duration::from_millis(latency_ms);
        page.transfer_and_decode = std::time::Duration::from_millis(body_ms);
        page.graph_keys = graph_keys;
        page
    }

    #[test]
    fn defaults_fuse_small_s3_inventories_only() {
        let d = Discovery::default();
        let opts = RevisionOptions::default();
        assert!(opts.inline);
        assert!(d.plan(opts, false).is_none());
        let first = d.plan(opts, true).unwrap();
        assert!(first.parent && first.probe);
        assert_eq!(first.limit, Some(2 * INITIAL_KEYS_PER_GET));
        d.record(first, &page(12, 12, 25, 1));
        assert!(d.plan(opts, true).unwrap().parent);
    }

    #[test]
    fn identical_inventories_follow_link_cost() {
        let opts = RevisionOptions::default();
        let choose = |latency, body| {
            let d = Discovery::default();
            d.record(d.plan(opts, true).unwrap(), &page(320, 318, latency, body));
            d.plan(opts, true)
        };
        // The same payload is worthwhile on a high latency, fast link.
        let next = choose(25, 4).unwrap();
        assert!(next.probe && next.parent);
        assert_eq!(next.limit, Some(PAGE_KEYS));
        assert!(choose(25, 80).is_none());
        assert!(choose(1, 4).is_none());
        // Only one avoidable GET cannot pay for a 30 ms body.
        let d = Discovery::default();
        let one = RevisionOptions {
            parent: Some(false),
            ..opts
        };
        d.record(d.plan(one, true).unwrap(), &page(128, 128, 25, 30));
        assert!(d.plan(one, true).is_none());
        assert!(choose(25, 30).is_some());
    }

    #[test]
    fn a_slow_sample_cannot_pin_the_cold_limit_forever() {
        let d = Discovery::default();
        let next = || d.plan(RevisionOptions::default(), true);
        d.record(next().unwrap(), &page(320, 320, 1, 80));
        for _ in 0..RECHECK_AFTER {
            assert!(next().is_none());
        }
        let retry = next().unwrap();
        assert_eq!(retry.limit, Some(2 * INITIAL_KEYS_PER_GET));
        d.record(retry, &page(320, 320, 25, 3));
        assert!(next().unwrap().limit.unwrap() >= 320);
    }

    #[test]
    fn costly_listings_narrow_in_stages_and_are_reconsidered() {
        let d = Discovery::default();
        let opts = RevisionOptions::default();
        let next = || d.plan(opts, true);
        d.record(next().unwrap(), &page(320, 10, 25, 80));
        let narrow = next().unwrap();
        assert!(!narrow.parent && narrow.probe);
        assert_eq!(narrow.limit, Some(75));
        d.record(narrow, &page(60, 60, 25, 40));
        for _ in 1..RECHECK_AFTER {
            assert!(next().is_none());
        }
        let retry = next().unwrap();
        assert!(retry.parent && retry.probe);
        d.record(retry, &page(12, 2, 25, 1));
        assert!(next().unwrap().parent);
    }

    #[test]
    fn truncated_lists_and_missing_validators_cannot_authorize_cached_reads() {
        let opts = RevisionOptions::default();
        let d = Discovery::default();
        let mut missing = page(12, 1, 25, 1);
        missing.tag.clear();
        d.record(d.plan(opts, true).unwrap(), &missing);
        assert!(!d.plan(opts, true).unwrap().parent);
        let mut partial = page(512, 510, 25, 5);
        partial.names = None;
        let d = Discovery::default();
        d.record(d.plan(opts, true).unwrap(), &partial);
        assert!(d.plan(opts, true).is_none());
    }

    #[test]
    fn explicit_settings_override_cost_but_not_completeness() {
        let d = Discovery::default();
        let mut opts = RevisionOptions {
            parent: Some(false),
            probe: Some(true),
            inline: false,
        };
        let plan = d.plan(opts, true).unwrap();
        assert!(plan.probe && !plan.parent && plan.limit.is_none());
        let mut report = page(400, 400, 1, 100);
        d.record(plan, &report);
        let plan = d.plan(opts, true).unwrap();
        report.names = None;
        d.record(plan, &report);
        assert!(d.plan(opts, true).is_none());
        opts.probe = Some(false);
        assert!(Discovery::default().plan(opts, true).is_none());
    }
}
