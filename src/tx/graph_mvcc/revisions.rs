//! Graph history has no mutable head. A single immutable record names the
//! observed graph state(s) of one update. Unrelated graphs need no ordering.
use super::super::{HistoryError, RequestError, Snapshot, wire};
use super::*;
use crate::format::take;
use bytes::Bytes;
use std::collections::BTreeSet;

pub(super) const JOURNAL: &str = "tx-gj-";
const EXPIRED: &str = "tx-ge-";
const MAGIC: &[u8; 8] = b"R226REV1";
const RETIRED: &[u8; 8] = b"R226EXP1";
pub(super) const LIMIT: usize = storage::MAX_CUT + 4096;

/// A wall clock is useful for display and retention. Only the ID selects a cut.
#[derive(Debug, Clone, serde::Serialize, Eq, PartialEq)]
pub struct GraphRevision {
    pub id: String,
    pub timestamp_micros: u64,
}

struct Record {
    revision: GraphRevision,
    intent: Graph,
    version: u64,
    // An empty scope denotes a dynamic update over the database.
    scope: BTreeSet<Graph>,
    pages: String,
    paged: bool,
    body: Bytes,
}

fn owner(scope: &BTreeSet<Graph>) -> Graph {
    if scope.len() == 1 {
        *scope.first().unwrap()
    } else {
        SHARED
    }
}

pub(super) fn revision_id(scope: &BTreeSet<Graph>, request: Graph) -> String {
    format!("{}{}", hex::encode(owner(scope)), hex::encode(request))
}

pub(super) fn embedded_path(path: &str) -> Option<(&str, bool)> {
    let s = path.strip_prefix(delta::PREFIX)?;
    match s.len() {
        128 => Some((s, false)),
        130 => Some((s.strip_suffix("01")?, true)),
        _ => None,
    }
}

fn expired_key(g: Graph, id: &str) -> String {
    format!("{EXPIRED}{}{}", hex::encode(g), hex::encode(graph(id)))
}

fn check_name(name: &str) -> Result<Graph> {
    if !name.is_empty() {
        oxrdf::NamedNodeRef::new(name)?;
    }
    Ok(graph(name))
}

impl Record {
    fn load(db: &GraphDatabase, id: &str) -> Result<Option<Self>> {
        let token = wire::raw::<64>(id)?;
        ensure!(hex::encode(token) == id, "invalid revision");
        let key = format!("{JOURNAL}{id}");
        let Some((raw, _)) = db.db.read_physical(&key, LIMIT)? else {
            return Ok(None);
        };
        Self::decode(id, raw).map(Some)
    }
    fn decode(id: &str, raw: Bytes) -> Result<Self> {
        let token = wire::raw::<64>(id)?;
        let bytes = storage::open(&format!("{JOURNAL}{id}"), raw, MAGIC)?;
        let mut b = &bytes[..];
        let intent = take(&mut b)?;
        let version = u64::from_le_bytes(take(&mut b)?);
        let timestamp_micros = u64::from_le_bytes(take(&mut b)?);
        let [n] = take(&mut b)?;
        ensure!(timestamp_micros > 0 && n <= 64);
        let mut scope = BTreeSet::new();
        for _ in 0..n {
            ensure!(scope.insert(take(&mut b)?), "duplicate revision scope");
        }
        ensure!(token[..32] == owner(&scope), "invalid revision scope");
        let pages = format!("tx-gk-{}", hex::encode(take::<16>(&mut b)?));
        let paged = match &take::<8>(&mut b)? {
            b"R226CUX1" => true,
            b"R226CUD1" => false,
            _ => anyhow::bail!("bad revision vector"),
        };
        let body = bytes.slice(bytes.len() - b.len()..);
        Ok(Self {
            revision: GraphRevision {
                id: id.to_owned(),
                timestamp_micros,
            },
            intent,
            version,
            scope,
            pages,
            paged,
            body,
        })
    }
    fn embedded(db: &GraphDatabase, id: &str, remove: bool) -> Result<Option<Self>> {
        if db.mode != Mode::Tombstones {
            return Ok(None);
        }
        let k = delta::Key::parse(&format!("{}{id}", delta::PREFIX))?;
        let (ext, intent) = if remove {
            let path = tombstone::name(k, db.mode);
            let Some((raw, _)) = db.db.read_physical(&path, tombstone::LIMIT)? else {
                return Ok(None);
            };
            let (bytes, ext) = tombstone::open(&path, raw)?;
            (ext, bytes.slice(..32))
        } else {
            let Some(bytes) = record::try_load(&db.db, &k.name())? else {
                return Ok(None);
            };
            (record::revision(&bytes)?, bytes.slice(8..40))
        };
        let Some(raw) = ext else {
            return Ok(None);
        };
        let r = Self::decode(id, raw)?;
        ensure!(
            r.scope.len() == 1 && r.intent == intent[..],
            "mismatched embedded revision"
        );
        Ok(Some(r))
    }

    fn find(db: &GraphDatabase, id: &str) -> Result<Option<Self>> {
        if let Some(r) = Self::load(db, id)? {
            return Ok(Some(r));
        }
        if let Some(r) = Self::embedded(db, id, false)? {
            return Ok(Some(r));
        }
        Self::embedded(db, id, true)
    }

    fn includes(&self, g: Graph) -> bool {
        self.scope.is_empty() || self.scope.contains(&g)
    }
    fn replay(&self, intent: Graph) -> Result<Commit> {
        ensure!(self.intent == intent, RequestError::RequestIdMismatch);
        Ok(Commit {
            version: self.version,
            revision: Some(self.revision.id.clone()),
            conflicts: 0,
            replayed: true,
        })
    }
    fn cut(&self, db: &GraphDatabase) -> Result<Cut> {
        db.decode_vector(self.body.clone(), self.paged, &self.pages)
    }
}

// Slots already account for consumed inserts and masked removals. History
// reads never rediscover deltas, so keep only the live aliases and masks.
fn scoped(mut cut: Cut, scope: &BTreeSet<Graph>) -> Cut {
    let selected = |g: &Graph| scope.is_empty() || scope.contains(g);
    cut.tips
        .retain(|g, _| *g == SEED || (*g != PROJECTIONS && *g != RECEIPTS && selected(g)));
    cut.inserts.retain(|k, live| *live && selected(&k.0));
    cut.shared.retain(|k| cut.inserts.contains_key(k));
    cut.removes.retain(|k| selected(&k.0));
    cut.ignored.clear();
    cut
}

impl GraphDatabase {
    /// Capture one immutable graph observation on apply/update on either backend.
    /// commit remains the low-level publication API without history.
    #[must_use]
    pub fn with_graph_history(mut self, enabled: bool) -> Self {
        self.graph_history = enabled;
        self
    }
    pub fn graph_history(&self) -> bool {
        self.graph_history
    }

    pub(super) fn persist_revision(
        &self,
        scope: &BTreeSet<Graph>,
        id: String,
        intent: Graph,
        cut: Cut,
        mut c: Commit,
    ) -> Result<Commit> {
        let bytes = self.encode_revision(scope, &id, intent, cut, c.version)?;
        let key = format!("{JOURNAL}{id}");
        if !self.put_verified(&key, bytes)? {
            return Record::load(self, &id)?
                .context("lost revision")?
                .replay(intent);
        }
        c.revision = Some(id);
        Ok(c)
    }

    pub(super) fn encode_revision(
        &self,
        scope: &BTreeSet<Graph>,
        id: &str,
        intent: Graph,
        cut: Cut,
        version: u64,
    ) -> Result<Bytes> {
        let nonce = rand::random::<[u8; 16]>();
        let pages = format!("tx-gk-{}", hex::encode(nonce));
        let mut b = MAGIC.to_vec();
        b.extend(intent);
        b.extend(version.to_le_bytes());
        b.extend(chrono::Utc::now().timestamp_micros().to_le_bytes());
        b.push(scope.len().try_into()?);
        for g in scope {
            b.extend(g);
        }
        b.extend(nonce);
        let vector = self.encode_vector(&scoped(cut, scope), storage::PAGE_BYTES, &pages)?;
        b.extend(vector);
        let key = format!("{JOURNAL}{id}");
        Ok(storage::seal(&key, b))
    }

    // Only look up delta bodies when their exact keys were observed.
    pub(super) fn replay_delta(
        &self,
        k: delta::Key,
        intent: Graph,
        cut: &Cut,
    ) -> Result<Option<Commit>> {
        let id = revision_id(&BTreeSet::from([k.0]), k.1);
        for (exists, remove) in [
            (cut.inserts.contains_key(&k), false),
            (cut.removes.contains(&k) || cut.ignored.contains(&k), true),
        ] {
            if exists && let Some(r) = Record::embedded(self, &id, remove)? {
                return r.replay(intent).map(Some);
            }
        }
        Ok(None)
    }

    pub(super) fn replay_winner(&self, id: &str, intent: Graph) -> Result<Option<Commit>> {
        Record::find(self, id)?
            .map(|r| r.replay(intent))
            .transpose()
    }

    /// Observe the inputs of a blind insert (or recover a missing journal)
    /// via a scoped LIST and a final gate check. A different epoch invalidates
    /// the speculative observation. No data is inferred from cache misses.
    pub(super) fn observe_insert(&self, scope: &BTreeSet<Graph>) -> Result<Cut> {
        let only =
            (self.mode != Mode::Inserts && scope.len() == 1).then(|| *scope.first().unwrap());
        if self.remote() && self.fast_discovery {
            let gate = *self.gate.lock().unwrap();
            if gate.active() {
                let observed = self.list(gate, only);
                if gate == self.refresh()? {
                    match observed {
                        Err(e) if e.is::<Conflict>() => (),
                        other => return other,
                    }
                }
            }
        }
        self.observe(only, false)
    }

    pub(super) fn apply_revised(
        &self,
        requests: &[GroupUpdate<'_>],
        retries: u32,
    ) -> Vec<Result<Commit>> {
        // Local physical GC requires the exclusive side of this lease.
        // S3 physical reclamation requires all writers to be offline.
        let _pin = if self.remote() {
            None
        } else {
            match self.db.lease() {
                Ok(lease) => Some(lease),
                Err(e) => {
                    return requests
                        .iter()
                        .map(|_| Err(anyhow::anyhow!("revision lease: {e}")))
                        .collect();
                }
            }
        };
        self.commit_ordered(requests, retries, true)
    }

    pub(super) fn replay_revision(
        &self,
        scope: &BTreeSet<Graph>,
        req: Graph,
        intent: Graph,
    ) -> Result<Option<Commit>> {
        Record::load(self, &revision_id(scope, req))?
            .map(|r| r.replay(intent))
            .transpose()
    }

    pub(super) fn revised_commit(
        &self,
        scope: &BTreeSet<Graph>,
        req: Graph,
        intent: Graph,
        cut: Cut,
        c: Commit,
    ) -> Result<Commit> {
        self.persist_revision(scope, revision_id(scope, req), intent, cut, c)
    }

    fn is_expired(&self, g: Graph, id: &str) -> Result<bool> {
        let key = expired_key(g, id);
        let Some((raw, _)) = self.db.read_physical(&key, 40)? else {
            return Ok(false);
        };
        ensure!(storage::open(&key, raw, RETIRED)?.is_empty());
        Ok(true)
    }
    fn revision_cut(&self, g: Graph, id: &str) -> Result<(GraphRevision, Cut)> {
        let record = Record::find(self, id)?
            .filter(|r| r.includes(g))
            .ok_or(HistoryError::NotFound)?;
        ensure!(!self.is_expired(g, id)?, HistoryError::Expired);
        let cut = Self::graph_base(&record.cut(self)?, g, true);
        Ok((record.revision, cut))
    }

    /// List retained revisions of a named graph, or "" for the default graph.
    pub fn graph_revisions(&self, name: &str) -> Result<Vec<GraphRevision>> {
        let g = check_name(name)?;
        let expired: BTreeSet<_> = self
            .db
            .list(&format!("{EXPIRED}{}", hex::encode(g)))?
            .into_iter()
            .collect();
        let mut result = Vec::new();
        for hash in [g, SHARED] {
            let keys = self.db.list(&format!("{JOURNAL}{}", hex::encode(hash)))?;
            for chunk in keys.chunks(8) {
                let batch = chunk
                    .par_iter()
                    .map(|key| -> Result<_> {
                        let id = &key[JOURNAL.len()..];
                        if expired.contains(&expired_key(g, id)) && self.is_expired(g, id)? {
                            return Ok(None);
                        }
                        Ok(Record::load(self, id)?
                            .filter(|r| r.includes(g))
                            .map(|r| r.revision))
                    })
                    .collect::<Result<Vec<_>>>()?;
                result.extend(batch.into_iter().flatten());
            }
        }
        if self.mode == Mode::Tombstones && !self.db.list(capture::MARKER)?.is_empty() {
            let keys = self
                .db
                .list(&format!("{}{}", delta::PREFIX, hex::encode(g)))?;
            for chunk in keys.chunks(8) {
                let batch = chunk
                    .par_iter()
                    .map(|key| -> Result<_> {
                        let Some((id, remove)) = embedded_path(key) else {
                            return Ok(None);
                        };
                        if expired.contains(&expired_key(g, id)) && self.is_expired(g, id)? {
                            return Ok(None);
                        }
                        Ok(Record::embedded(self, id, remove)?.map(|r| r.revision))
                    })
                    .collect::<Result<Vec<_>>>()?;
                result.extend(batch.into_iter().flatten());
            }
        }
        result
            .sort_unstable_by(|a, b| (b.timestamp_micros, &b.id).cmp(&(a.timestamp_micros, &a.id)));
        Ok(result)
    }

    /// Query an isolated historical RDF graph. No current graph is implicitly joined.
    pub fn read_revision(&self, name: &str, id: &str) -> Result<Snapshot> {
        let g = check_name(name)?;
        let pin = self.db.lease()?;
        let (revision, cut) = self.revision_cut(g, id)?;
        let scope = Selection::one(name).context("invalid graph")?;
        let mut view = self.view(Default::default(), &cut, Some(&scope), Some(pin))?;
        view.timestamp_micros = Some(revision.timestamp_micros);
        Ok(view)
    }

    pub fn query_revision(
        &self,
        name: &str,
        id: &str,
        text: &str,
        union: bool,
    ) -> Result<PreparedSnapshot> {
        let plan = self.db.reuse.parse(text, union, true)?;
        let view = self.read_revision(name, id)?;
        let mut q = PreparedSnapshot::graph_view(&plan, view.reader, 0, union)?;
        q.timestamp_micros = view.timestamp_micros;
        Ok(q)
    }

    /// Retire graph handles independently. Physical deletion stays offline.
    pub fn gc_graph(&self, name: &str, keep: usize) -> Result<usize> {
        ensure!(keep > 0, "keep must be positive");
        let g = check_name(name)?;
        let _guard = self.db.exclusive()?;
        ensure!(
            self.db.list(super::super::backend::PIN)?.is_empty(),
            "active snapshot"
        );
        let mut n = 0;
        for r in self.graph_revisions(name)?.into_iter().skip(keep) {
            let k = expired_key(g, &r.id);
            n += usize::from(self.put_verified(&k, storage::seal(&k, RETIRED.to_vec()))?);
        }
        Ok(n)
    }
}

impl GraphDatabase {
    /// Roots for offline reclamation. A multi-graph revision remains usable
    /// for its other owners after a single graph expires its handle.
    pub(super) fn retained_revision(&self, key: &str, retired: &BTreeSet<String>) -> Result<Cut> {
        let record = if let Some(id) = key.strip_prefix(JOURNAL) {
            Record::load(self, id)?.context("missing revision")?
        } else {
            let (id, remove) = embedded_path(key).context("invalid revision path")?;
            let Some(r) = Record::embedded(self, id, remove)? else {
                return Ok(Cut::default());
            };
            r
        };
        let id = &record.revision.id;
        let mut cut = record.cut(self)?;
        let mut graphs = record.scope.clone();
        if graphs.is_empty() {
            graphs.extend(cut.keys().copied().filter(|g| *g != SEED));
            graphs.extend(cut.inserts.keys().map(|k| k.0));
        }
        let mut expired = 0;
        for g in graphs {
            if retired.contains(&expired_key(g, id)) && self.is_expired(g, id)? {
                expired += 1;
                cut.remove(&g);
                cut.inserts.retain(|k, _| k.0 != g);
            }
        }
        if !record.scope.is_empty() && expired == record.scope.len() {
            return Ok(Cut::default());
        }
        Ok(cut)
    }

    /// Replace only this graph. Compare the exact observed state, not the
    /// database bookmark or wall clock. Unobserved inserts survive the fence.
    pub fn restore_graph(
        &self,
        id: &str,
        name: &str,
        revision: &str,
        expected: &str,
    ) -> Result<Commit> {
        let g = check_name(name)?;
        let scope = BTreeSet::from([g]);
        let request = revision_id(&scope, graph(id));
        let intent = Sha256::new()
            .chain_update(b"restore graph\0")
            .chain_update(g)
            .chain_update(revision)
            .chain_update(expected)
            .finalize()
            .into();
        if let Some(old) = Record::find(self, &request)? {
            return old.replay(intent);
        }
        let _pin = self.db.lease()?;
        let (_, target) = self.revision_cut(g, revision)?;
        let (_, reviewed) = self.revision_cut(g, expected)?;
        let (c, cut) = self.barrier(|mut current| {
            let mut receipt = self.transaction(&current, RECEIPTS, id)?;
            let hash = hex::encode(intent);
            if let Some(c) = receipt.replay_receipt(&receipt.work, &hash, 0)? {
                return Ok(((c, Self::graph_base(&current, g, true)), None));
            }
            let now = scoped(Self::graph_base(&current, g, true), &scope);
            ensure!(now == reviewed, Conflict);
            if let Some(&slot) = target.get(&g) {
                current.insert(g, slot);
            } else if target.get(&SEED) == current.get(&SEED) {
                current.remove(&g);
            } else {
                // A different bulk seed is still live for other graphs.
                // Install this graph's old seed catalog as an explicit shadow.
                let mut branch = self.transaction(&target, g, &super::super::unique("rebase-"))?;
                self.expand_graph(&target, &mut branch, name)?;
                self.publish_private(&mut branch, g, rand::random(), &mut current, &hash)?;
            }
            for (k, live) in &mut current.inserts {
                if k.0 == g {
                    *live = false;
                }
            }
            current.shared.retain(|k| k.0 != g);
            current.inserts.extend(&target.inserts);
            current.shared.extend(&target.shared);
            current
                .ignored
                .extend(current.removes.iter().filter(|k| k.0 == g).copied());
            current.removes.retain(|k| k.0 != g);
            for k in &target.removes {
                current.ignored.remove(k);
                current.removes.insert(*k);
            }
            let version =
                self.publish_private(&mut receipt, RECEIPTS, rand::random(), &mut current, &hash)?;
            let base = self.save_base(&current)?;
            let c = Commit {
                revision: None,
                version,
                replayed: false,
                conflicts: 0,
            };
            Ok(((c, Self::graph_base(&current, g, true)), Some(base)))
        })?;
        self.persist_revision(&scope, request, intent, cut, c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paged_revision_checks_the_directory_and_individual_pages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = GraphDatabase::local(dir.path())?.with_graph_history(true);
        let g = graph("urn:large");
        let mut cut = Cut::default();
        let count = storage::PAGE_BYTES / 65 + 1;
        for i in 0..count {
            let mut request = [0; 32];
            request[..8].copy_from_slice(&(i as u64).to_le_bytes());
            cut.inserts.insert(delta::Key(g, request), true);
        }
        let receipt = Commit {
            revision: None,
            version: 1,
            conflicts: 0,
            replayed: false,
        };
        let id = db
            .revised_commit(
                &BTreeSet::from([g]),
                graph("large"),
                graph("input"),
                cut,
                receipt,
            )?
            .revision
            .unwrap();
        let record = Record::load(&db, &id)?.unwrap();
        assert!(record.paged);
        assert_eq!(record.body.len(), 64);
        assert_eq!(record.cut(&db)?.inserts.len(), count);
        let name = format!("{}00000001", record.pages);
        let page = dir.path().join(&name);
        // Even a self-consistent replacement cannot change the sealed directory.
        std::fs::write(page, storage::seal(&name, b"R226CUP1\0\0\0\0".to_vec()))?;
        assert!(record.cut(&db).is_err());
        Ok(())
    }
}
