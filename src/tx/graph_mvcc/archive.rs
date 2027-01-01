//! Numbered bookmarks of immutable graph cuts. Live S3 publications do
//! not touch this directory. A bookmark is committed by its last create.
use super::super::{Collection, Diff, HistoryError, Medium, RequestError, Snapshot, backend, diff};
use super::*;
use crate::format::take;
use std::fs::File;

const BOOK: &str = "tx-gh-";
use super::super::graph_keys::SWEEP_PAGE as SWEPT;
const FLOOR: &str = "tx-gf-";

/// Local bookmarks are create-only, even after GC retires their cuts.
/// A tag can only rule out an ID. A possible hit still needs the verified
/// bookmark, including both full request and intent hashes.
#[derive(Default)]
pub(super) struct ReplayHints {
    slots: Vec<(u64, [u8; 8])>,
}

impl ReplayHints {
    const CAPACITY: usize = 65_536; // At most 1 MiB per open writer.

    fn slot(version: u64) -> usize {
        (version - 1) as usize % Self::CAPACITY
    }

    fn excludes(&self, version: u64, request: &Graph) -> bool {
        self.slots
            .get(Self::slot(version))
            .is_some_and(|(n, tag)| *n == version && *tag != request[..8])
    }

    fn remember(&mut self, version: u64, request: &Graph) {
        let i = Self::slot(version);
        if i >= self.slots.len() {
            self.slots.resize((i + 1).next_power_of_two(), (0, [0; 8]));
        }
        // Walking older history must not evict a more recent entry.
        if self.slots[i].0 < version {
            self.slots[i] = (version, request[..8].try_into().unwrap());
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Mark {
    pub version: u64,
    pub micros: u64,
    cut: u64,
    request: Graph,
    intent: Graph,
}
fn number(name: &str, prefix: &str) -> Result<u64> {
    let suffix = name.strip_prefix(prefix).context("invalid history key")?;
    ensure!(suffix.len() == 16, "invalid history key");
    Ok(u64::from_str_radix(suffix, 16)?)
}
fn key(prefix: &str, n: u64) -> String {
    format!("{prefix}{n:016x}")
}

pub(super) fn operation(r: GroupUpdate<'_>) -> (Graph, Graph) {
    match r {
        GroupUpdate::Sparql { id, text } => (graph(id), graph(text)),
        GroupUpdate::Upload { id, data } => (
            graph(id),
            data.sparql_digest.unwrap_or_else(|| data.intent_digest()),
        ),
        GroupUpdate::NQuads { id, bytes } => (
            graph(id),
            Sha256::new()
                .chain_update(b"nquads")
                .chain_update((bytes.len() as u64).to_le_bytes())
                .chain_update(bytes)
                .finalize()
                .into(),
        ),
        GroupUpdate::Batch { id, updates } => {
            let mut h = Sha256::new().chain_update(b"batch");
            for op in updates {
                h.update((op.len() as u64).to_le_bytes());
                h.update(op);
            }
            (graph(id), h.finalize().into())
        }
    }
}
pub(super) struct Cached {
    cut: Cut,
    filter: Option<Graph>,
    data: Manifest,
    lease: Arc<Lease>,
    pub bytes: usize,
}
impl GraphDatabase {
    fn materialized(&self, cut: &Cut, scope: Option<&Selection>) -> Result<(Manifest, Arc<Lease>)> {
        let filter = scope.map(Selection::fingerprint);
        let budget = self.db.prepared.budget;
        if budget > 0
            && let Some(c) = self
                .catalog
                .lock()
                .unwrap()
                .as_ref()
                .filter(|c| c.filter == filter && &c.cut == cut)
        {
            self.db.count(|io| io.catalog_hits += 1);
            return Ok((c.data.clone(), c.lease.clone()));
        }
        let (data, lease, _) = self.assemble(cut, scope, false)?;
        // Limit the retained view by the source extents, not just the size
        // of Bytes handles. Larger catalogs still use the shared page LRU.
        if budget > 0 && !cut.contains_key(&SEED) {
            let mut bytes =
                512 + 256 * (cut.len() + cut.inserts.len() + cut.removes.len() + cut.ignored.len());
            for g in &data.graphs {
                bytes = bytes.saturating_add(64 + g.len());
            }
            for part in &data.parts {
                bytes = bytes
                    .saturating_add(part.blob.bytes as usize)
                    .saturating_add(1024 + 64 * part.deleted.len());
                if bytes > budget {
                    break;
                }
            }
            if bytes <= budget {
                *self.catalog.lock().unwrap() = Some(Cached {
                    filter,
                    cut: cut.clone(),
                    data: data.clone(),
                    lease: lease.clone(),
                    bytes,
                });
            }
        }
        Ok((data, lease))
    }
    // Numbering and global receipt validation on the local filesystem are
    // serialized across processes. S3 delta writers never acquire this lock.
    pub(super) fn local_guard(&self) -> Result<Option<File>> {
        if let Medium::Disk(path) = &self.db.storage {
            let f = backend::lock_file(path, ".tx-bookmarks")?;
            f.lock()?;
            return Ok(Some(f));
        }
        Ok(None)
    }
    fn newest(&self, prefix: &str) -> Result<u64> {
        self.db
            .list(prefix)?
            .into_iter()
            .try_fold(0, |n, k| Ok(n.max(number(&k, prefix)?)))
    }
    pub(in crate::tx) fn oldest(&self) -> Result<u64> {
        let n = self.newest(FLOOR)?;
        if n > 0 {
            let k = key(FLOOR, n);
            let (raw, _) = self.db.read(&k, 40)?.context("missing archive fence")?;
            ensure!(storage::open(&k, raw, b"R226GCF1")?.is_empty());
        }
        Ok(n)
    }
    fn mark(&self, n: u64) -> Result<Mark> {
        if n == 0 {
            return Ok(Mark::default());
        }
        let k = key(BOOK, n);
        let (raw, _) = self.db.read(&k, 120)?.ok_or(HistoryError::NotFound)?;
        let data = storage::open(&k, raw, b"R226GBM1")?;
        let mut b = &data[..];
        let mark = Mark {
            version: n,
            cut: u64::from_le_bytes(take(&mut b)?),
            micros: u64::from_le_bytes(take(&mut b)?),
            request: take(&mut b)?,
            intent: take(&mut b)?,
        };
        ensure!(
            b.is_empty() && mark.cut > 0 && mark.micros > 0,
            "invalid bookmark"
        );
        Ok(mark)
    }
    pub(super) fn retained(&self, n: u64) -> Result<Mark> {
        ensure!(n >= self.oldest()?, HistoryError::Expired);
        self.mark(n)
    }
    fn at(&self, t: u64) -> Result<Mark> {
        let mut lo = self.oldest()?;
        let mut hi = self.newest(BOOK)?;
        ensure!(self.mark(lo)?.micros <= t, HistoryError::Expired);
        while lo < hi {
            let m = lo + (hi - lo).div_ceil(2);
            if self.mark(m)?.micros > t {
                hi = m - 1
            } else {
                lo = m
            }
        }
        self.mark(lo)
    }
    pub(super) fn archived(&self, m: Mark) -> Result<Cut> {
        if m.version == 0 {
            return Ok(Cut::default());
        }
        self.load_cut(m.cut)
    }
    pub(super) fn replay(&self, req: Graph, intent: Graph) -> Result<Option<Commit>> {
        let newest = self.newest(BOOK)?;
        // Local writers already hold the interprocess bookmark lock.
        // Always discover peer commits before consulting process-local hints.
        let mut hints = (!self.remote()).then(|| self.replay_hints.lock().unwrap());
        for i in (1..=newest).rev() {
            if hints.as_ref().is_some_and(|h| h.excludes(i, &req)) {
                continue;
            }
            let m = self.mark(i)?;
            if let Some(hints) = &mut hints {
                hints.remember(i, &m.request);
            }
            if m.request == req {
                ensure!(m.intent == intent, RequestError::RequestIdMismatch);
                return Ok(Some(Commit {
                    revision: None,
                    version: i,
                    conflicts: 0,
                    replayed: true,
                }));
            }
        }
        Ok(None)
    }
    pub(super) fn record_cut(&self, req: Graph, intent: Graph) -> Result<Mark> {
        let last = self.mark(self.newest(BOOK)?)?;
        let cut = self.current()?;
        self.record_after(&cut, req, intent, last)
    }
    fn record_after(&self, cut: &Cut, req: Graph, intent: Graph, last: Mark) -> Result<Mark> {
        let version = last.version.checked_add(1).context("bookmark overflow")?;
        let micros = (chrono::Utc::now().timestamp_micros() as u64)
            .max(last.micros.checked_add(1).context("timestamp overflow")?);
        let id = self.save_cut(cut)?;
        let name = key(BOOK, version);
        let mut b = b"R226GBM1".to_vec();
        b.extend(id.to_le_bytes());
        b.extend(micros.to_le_bytes());
        b.extend(req);
        b.extend(intent);
        ensure!(self.put_verified(&name, storage::seal(&name, b))?, Conflict);
        if !self.remote() {
            self.replay_hints.lock().unwrap().remember(version, &req);
        }
        Ok(Mark {
            version,
            micros,
            cut: id,
            request: req,
            intent,
        })
    }
    /// Register an immutable point in time on either backend.
    pub fn checkpoint(&self) -> Result<u64> {
        let _pin = self.db.lease()?;
        let _guard = self.local_guard()?;
        for _ in 0..16 {
            let last = self.retained(self.newest(BOOK)?)?;
            let cut = self.current()?;
            if self.archived(last)? == cut && last.version != 0 {
                return Ok(last.version);
            }
            match self.record_after(&cut, [0; 32], [0; 32], last) {
                Err(e) if e.is::<Conflict>() => continue,
                r => return r.map(|m| m.version),
            }
        }
        Err(Conflict.into())
    }
    /// With graph history, return one revision per successful request. Otherwise
    /// number local edits and publish remote requests without bookmarks.
    pub fn apply(&self, requests: &[GroupUpdate<'_>], retries: u32) -> Vec<Result<Commit>> {
        if self.graph_history {
            return self.apply_revised(requests, retries);
        }
        if self.remote() {
            return self.commit(requests, retries);
        }
        requests
            .iter()
            .map(|&r| self.update_recorded(r, retries))
            .collect()
    }
    /// Record a SPARQL update and return a graph revision or a numbered bookmark.
    pub fn update(&self, id: &str, text: &str) -> Result<Commit> {
        let request = GroupUpdate::Sparql { id, text };
        if self.graph_history {
            return self.apply_revised(&[request], 16).pop().unwrap();
        }
        self.update_recorded(request, 16)
    }
    pub fn update_recorded(&self, r: GroupUpdate<'_>, retries: u32) -> Result<Commit> {
        let _pin = self.db.lease()?;
        let _guard = self.local_guard()?;
        let (request, intent) = operation(r);
        if let Some(c) = self.replay(request, intent)? {
            return Ok(c);
        }
        let mut c = self
            .commit(&[r], retries)
            .pop()
            .context("missing graph commit")??;
        c.version = self.record_cut(request, intent)?.version;
        Ok(c)
    }
    pub(super) fn view(
        &self,
        m: Mark,
        cut: &Cut,
        scope: Option<&super::Selection>,
        pin: Option<Arc<Lease>>,
    ) -> Result<Snapshot> {
        if cut.tips.len() == 1
            && cut.removes.is_empty()
            && cut.inserts.is_empty()
            && let Some(roots) = self.seed_roots(cut)?
        {
            let lease = pin
                .unwrap_or_else(|| Lease::branch(&self.db, View::Snapshot(BTreeMap::new()), false));
            let reader = super::super::history::Selected::Tree(Box::new(roots)).filtered(
                lease,
                &mut tree::Cache::reader(&self.db),
                scope,
            )?;
            return Ok(Snapshot {
                version: m.version,
                timestamp_micros: (m.micros != 0).then_some(m.micros),
                reader,
            });
        }
        let scope = if cut.contains_key(&PROJECTIONS) {
            None
        } else {
            scope
        };
        let (manifest, lease) = self.materialized(cut, scope)?;
        let lease = lease.pinned(pin);
        let mut reader = manifest.reader(lease.clone())?;
        if reader.memory.options.indexed_counts
            && let [p] = manifest.parts.as_slice()
            && let [section] = p.segment.sections.as_slice()
        {
            let n = section
                .triples
                .checked_sub(p.deleted.len() as u64)
                .context("invalid mask count")?;
            let name = p
                .segment
                .graph_id
                .map(|i| manifest.graphs[i as usize].clone())
                .unwrap_or_default();
            reader.count_lookup = Some(Box::new(move |g| Ok(if g == name { n } else { 0 })));
        }
        self.attach_projections(cut, &mut reader, manifest, lease)?;
        Ok(Snapshot {
            version: m.version,
            timestamp_micros: (m.micros != 0).then_some(m.micros),
            reader,
        })
    }
    // Live reads discover the gate and deltas afresh. Cache only the
    // association with an immutable numbered bookmark. A publish before
    // its bookmark is durable must never inherit the previous number.
    fn local_version(&self, version: u64, cut: &Cut) -> Result<Mark> {
        if let Some((m, known)) = self.local_mark.lock().unwrap().as_ref()
            && m.version == version
            && known == cut
        {
            return Ok(*m);
        }
        let m = self.mark(version)?;
        if self.archived(m)? != *cut {
            return Ok(Mark::default());
        }
        if cut.len() + cut.inserts.len() + cut.removes.len() + cut.ignored.len() <= 1024 {
            *self.local_mark.lock().unwrap() = Some((m, cut.clone()));
        }
        Ok(m)
    }
    fn select(
        &self,
        v: Option<u64>,
        at: Option<u64>,
        scope: Option<&Selection>,
    ) -> Result<Snapshot> {
        let pin = if self.remote() && v.is_none() && at.is_none() {
            None
        } else {
            Some(self.db.lease()?)
        };
        let (m, cut) = match (v, at) {
            (Some(n), None) => {
                let m = self.retained(n)?;
                (m, self.archived(m)?)
            }
            (None, Some(t)) => {
                let m = self.at(t)?;
                (m, self.archived(m)?)
            }
            (None, None) => {
                let version = if self.remote() || self.graph_history {
                    None
                } else {
                    Some(self.newest(BOOK)?)
                };
                // Local bookmark identity requires the complete cut.
                let cut = if version.is_none() {
                    self.current_for(scope)?
                } else {
                    self.current()?
                };
                let verified = match version {
                    None => Mark::default(),
                    Some(n) => self.local_version(n, &cut)?,
                };
                (verified, cut)
            }
            _ => anyhow::bail!("ambiguous snapshot"),
        };
        self.view(m, &cut, scope, pin)
    }
    pub fn read(&self, v: Option<u64>) -> Result<Snapshot> {
        self.select(v, None, None)
    }
    /// Rank evidence in a single graph with an operator-registered encoder.
    pub fn qsrag(
        &self,
        version: Option<u64>,
        model: &crate::qsrag::Model,
        request: &crate::qsrag::Request<'_>,
    ) -> Result<crate::qsrag::Evidence> {
        Ok(self.qsrag_inner::<false>(version, model, request)?.evidence)
    }

    /// Trace the same snapshot, candidate set and embedding batch as a normal query.
    pub fn explain_qsrag(
        &self,
        version: Option<u64>,
        model: &crate::qsrag::Model,
        request: &crate::qsrag::Request<'_>,
    ) -> Result<crate::qsrag::Explanation> {
        self.qsrag_inner::<true>(version, model, request)
    }

    fn qsrag_inner<const TRACE: bool>(
        &self,
        version: Option<u64>,
        model: &crate::qsrag::Model,
        request: &crate::qsrag::Request<'_>,
    ) -> Result<crate::qsrag::Explanation> {
        let encoder = self
            .db
            .models
            .get(model.encoder())
            .context("QR-GAT encoder not registered")?;
        let graph = request.graph.as_ref().map_or("", |iri| iri.as_str());
        let snapshot = self.select(version, None, Selection::one(graph).as_ref())?;
        model.retrieve_inner::<TRACE>(&snapshot.reader, encoder.as_ref(), request)
    }
    pub fn read_at(&self, t: u64) -> Result<Snapshot> {
        self.select(None, Some(t), None)
    }
    pub fn query(
        &self,
        v: Option<u64>,
        at: Option<u64>,
        text: &str,
        union: bool,
    ) -> Result<PreparedSnapshot> {
        let plan = self.db.reuse.parse(text, union, true)?;
        let s = self.select(v, at, plan.selection.as_ref())?;
        let mut q = PreparedSnapshot::graph_view(&plan, s.reader, s.version, union)?;
        q.timestamp_micros = s.timestamp_micros;
        Ok(q)
    }
    pub fn diff(&self, from: u64, to: Option<u64>) -> Result<Diff> {
        let to = match to {
            Some(v) => v,
            None => self.checkpoint()?,
        };
        diff::between(self.read(Some(from))?, self.read(Some(to))?)
    }
    pub fn restore(&self, id: &str, version: u64, expected: Option<u64>) -> Result<Commit> {
        let _pin = self.db.lease()?;
        let _guard = self.local_guard()?;
        let req = graph(id);
        let intent = graph(&format!("restore:{version}:{expected:?}"));
        if let Some(c) = self.replay(req, intent)? {
            return Ok(c);
        }
        let target = self.archived(self.retained(version)?)?;
        let replayed = self.barrier(|current| {
            let mut receipt = self.transaction(&current, RECEIPTS, id)?;
            let hash = hex::encode(intent);
            if receipt.replay_receipt(&receipt.work, &hash, 0)?.is_some() {
                return Ok((true, None));
            }
            if let Some(v) = expected {
                ensure!(
                    self.newest(BOOK)? == v && self.archived(self.retained(v)?)? == current,
                    Conflict
                );
            }
            let mut next = target;
            // Receipts cannot be un-published. Mark later adds and removals
            // consumed so rediscovery cannot change the restored data.
            for k in current.inserts.keys() {
                next.inserts.entry(*k).or_insert(false);
            }
            for k in current.removes.iter().chain(&current.ignored) {
                if !next.removes.contains(k) {
                    next.ignored.insert(*k);
                }
            }
            self.publish_private(&mut receipt, RECEIPTS, rand::random(), &mut next, &hash)?;
            let base = self.save_base(&next)?;
            Ok((false, Some(base)))
        })?;
        let version = self.record_cut(req, intent)?.version;
        Ok(Commit {
            revision: None,
            version,
            conflicts: 0,
            replayed,
        })
    }
    pub(super) fn check_retained(&self, cuts: &std::collections::HashSet<u64>) -> Result<()> {
        let end = self.newest(BOOK)?;
        for first in (self.oldest()?.max(1)..=end).step_by(8) {
            (first..=first.saturating_add(7).min(end))
                .into_par_iter()
                .try_for_each(|version| -> Result<()> {
                    ensure!(
                        cuts.contains(&self.mark(version)?.cut),
                        "missing retained graph cut"
                    );
                    Ok(())
                })?;
        }
        Ok(())
    }
    /// Prune bookmark vectors and pages. Keep all user receipts, graph
    /// branches and unnumbered handles. Never sweep a live reader's cut.
    pub fn gc(&self, keep: u64) -> Result<Collection> {
        ensure!(keep > 0, "keep must be positive");
        let _guard = self.db.exclusive()?;
        // Any registration in a graph store blocks expiry. No per-pin GET
        // or inference from the age of a remote process is needed.
        let idle = || self.db.list(backend::PIN).map(|pins| pins.is_empty());
        ensure!(idle()?, "active snapshot");
        let prior = self.oldest()?;
        let oldest = prior.max(self.newest(BOOK)?.saturating_sub(keep - 1));
        if oldest > prior {
            let k = key(FLOOR, oldest);
            ensure!(
                self.put_verified(&k, storage::seal(&k, b"R226GCF1".to_vec()))?,
                Conflict
            );
        }
        ensure!(idle()?, "active snapshot, sweep deferred");
        // The retention fence can advance before a crash or a reader can
        // delay the sweep. Only a separate, verified cursor proves deletion.
        let mut next = self.newest(SWEPT)?;
        if next != 0 {
            let k = key(SWEPT, next);
            let (raw, _) = self.db.read(&k, 40)?.context("missing sweep cursor")?;
            ensure!(storage::open(&k, raw, b"R226GCS1")?.is_empty());
        }
        next = next.max(1);
        let mut deleted = 0;
        if next >= oldest {
            return Ok(Collection { oldest, deleted });
        }
        // Index by cut ID once per pass. The same namespace also contains
        // opaque snapshots and gate bases. Only a sealed retired bookmark
        // authorizes removing a cut, never its absence from a listing.
        let mut inventory: std::collections::HashMap<u64, Vec<String>> = Default::default();
        for prefix in [storage::CUT, storage::PAGE] {
            for name in self.db.list(prefix)? {
                let suffix = name.strip_prefix(prefix).context("invalid cut key")?;
                let id = u64::from_str_radix(&suffix[..16], 16)?;
                if id & storage::BASE_ID == 0 && name.starts_with(&key(prefix, id)) {
                    inventory.entry(id).or_default().push(name);
                }
            }
        }
        while next < oldest {
            let end = next.saturating_add(1000).min(oldest);
            let mut keys = Vec::new();
            for start in (next..end).step_by(8) {
                let group = start..start.saturating_add(8).min(end);
                let expired = if self.remote() {
                    group
                        .into_par_iter()
                        .map(|i| self.mark(i))
                        .collect::<Result<Vec<_>>>()?
                } else {
                    group.map(|i| self.mark(i)).collect::<Result<Vec<_>>>()?
                };
                for mark in expired {
                    if let Some(names) = inventory.remove(&mark.cut) {
                        keys.extend(names);
                    }
                }
            }
            self.db.sweep(&keys)?;
            if let Medium::Disk(path) = &self.db.storage {
                File::open(path)?.sync_all()?;
            }
            deleted += keys.len();
            let k = key(SWEPT, end);
            ensure!(
                self.put_verified(&k, storage::seal(&k, b"R226GCS1".to_vec()))?,
                Conflict
            );
            next = end;
        }
        Ok(Collection { oldest, deleted })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_hints_never_hide_older_versions_after_slot_reuse() {
        let mut hints = ReplayHints::default();
        let newer = ReplayHints::CAPACITY as u64 + 1;
        hints.remember(1, &graph("first"));
        hints.remember(newer, &graph("last"));
        hints.remember(1, &graph("first"));
        assert!(hints.excludes(newer, &graph("first")));
        assert!(!hints.excludes(newer, &graph("last")));
        assert!(!hints.excludes(1, &graph("first")));
    }
}
