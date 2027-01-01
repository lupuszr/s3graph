//! Independent immutable B+ histories. The shared gate changes only to
//! publish an operation that cannot be confined to one graph.
mod admin;
mod archive;
mod bundle;
mod delta;
mod directory;
pub(super) mod epoch;
mod fence;
mod grouped;
mod local;
mod plan;
mod reclaim;
mod record;
mod reverse;
mod routes;
pub(super) use routes::{ROUTE_LIMIT, is_route};
mod storage;
mod tombstone;
mod wide;
use super::{
    Backend, Commit, Conflict, Database, GroupUpdate, HEAD, Head, Lease, Manifest,
    PreparedSnapshot, Transaction, head_log, selective::Selection, tree,
};
use anyhow::{Context, Result, ensure};
use head_log::{Source, Tail};
use lru::LruCache;
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use storage::{Cut, Gate, Mode, Slot};
type Graph = [u8; 32];
const PROJECTIONS: Graph = [254; 32];
const SEED: Graph = [255; 32];
const SHARED: Graph = [253; 32];
const RECEIPTS: Graph = [0; 32];

fn graph(name: &str) -> Graph {
    Sha256::digest(name.as_bytes()).into()
}

pub(super) enum View {
    Branch(Box<Tail>),
    Snapshot(BTreeMap<String, Source>),
}
impl View {
    fn branch(head: &Head) -> Self {
        Self::Branch(Box::new(head.tail.clone()))
    }
    pub(super) fn resolve(&self, key: &str) -> Result<Source> {
        match self {
            Self::Branch(t) => Backend::from_tail(t, key),
            Self::Snapshot(map) => Ok(map.get(key).cloned().unwrap_or(Source::Standalone)),
        }
    }
}

/// Append-only database with graph-scoped versions and receipts.
pub struct GraphDatabase {
    session: Option<Arc<epoch::Session>>,
    db: Arc<Backend>,
    original: Database,
    seed: Mutex<Option<(Slot, tree::Roots)>>,
    gate: Mutex<Gate>,
    base: Mutex<Option<(u64, Arc<Cut>)>>,
    cache: Mutex<storage::TipCache>,
    mode: Mode,
    insert_chunk_bytes: usize,
    inserts: delta::Cache,
    removes: delta::Cache,
    incremental_membership: bool,
    packs: Option<bundle::Packs>,
    share_delete_reads: bool,
    directory: directory::Directory,
    cache_written_deltas: bool,
    fast_discovery: bool,
    insert_filter: Option<usize>,
    direct_move: bool,
    parallel_publish: bool,
    defer_fold: bool,
    reverse: Option<Box<reverse::Reverse>>,
    routes: Option<Box<routes::Routes>>,
    shared_scopes: Mutex<LruCache<Graph, Arc<[Graph]>>>,
    catalog: Mutex<Option<archive::Cached>>,
    local_mark: Mutex<Option<(archive::Mark, Cut)>>,
    replay_hints: Mutex<archive::ReplayHints>,
}

impl Database {
    /// Open the default graph store on disk or S3.
    pub fn into_graph_store(self) -> Result<GraphDatabase> {
        Ok(self
            .into_graph_tombstones(None)?
            .with_delta_write_cache(true)
            .with_fast_delta_discovery(true))
    }

    /// Open an isolated prefix with independent, immutable INSERT DATA receipts.
    /// To seed a fresh prefix, copy its immutable dependencies first and
    /// provide the 96-byte plain B+ HEAD. Reopen with None.
    #[cfg(test)]
    pub(crate) fn into_insert_deltas(self, seed: Option<&[u8]>) -> Result<GraphDatabase> {
        self.open_deltas(seed, Mode::Inserts)
    }

    /// Keep independent inserts and publish fixed single-graph updates in
    /// graph slots. A concurrent insert outside the captured set survives.
    /// A seed requires a fresh prefix, as in [Database::into_insert_deltas].
    /// Reopen with None and the same mode.
    #[cfg(test)]
    pub(crate) fn into_graph_updates(self, seed: Option<&[u8]>) -> Result<GraphDatabase> {
        self.open_deltas(seed, Mode::Local)
    }

    /// Observed removes. Open a dedicated prefix. A simple
    /// delete masks only immutable occurrences in the captured graph.
    pub fn into_graph_tombstones(self, seed: Option<&[u8]>) -> Result<GraphDatabase> {
        self.open_deltas(seed, Mode::Tombstones)
    }

    /// Use a single immutable receipt for a multi-graph INSERT DATA.
    /// Requires a fresh prefix. New readers detect this layout from HEAD.
    pub fn into_shared_inserts(self, seed: Option<&[u8]>) -> Result<GraphDatabase> {
        self.open_deltas(seed, Mode::Shared)
    }

    /// Open a fresh prefix with durable per-graph routing pages.
    /// Every writer registers all affected graphs before publishing a receipt.
    pub fn into_routed_inserts(self, seed: Option<&[u8]>) -> Result<GraphDatabase> {
        self.open_deltas(seed, Mode::Routed)
    }

    /// The layout is persisted in the gate and must agree across all peers.
    pub fn into_graph_tombstones_with_layout(
        self,
        seed: Option<&[u8]>,
        split: bool,
        indexed: bool,
    ) -> Result<GraphDatabase> {
        self.open_deltas(
            seed,
            match (split, indexed) {
                (false, false) => Mode::Tombstones,
                (true, false) => Mode::Split,
                (false, true) => Mode::Indexed,
                (true, true) => Mode::SplitIndexed,
            },
        )
    }

    fn open_deltas(mut self, seed: Option<&[u8]>, mode: Mode) -> Result<GraphDatabase> {
        let seed = seed
            .map(|raw| {
                ensure!(
                    raw.len() == 96 && raw.starts_with(b"R226HDR1"),
                    "seed requires a plain B+ HEAD"
                );
                Head::validated(raw)
            })
            .transpose()?;
        ensure!(
            self.0.log.limit == 0 && !(self.0.optimistic_write && self.0.remote()),
            "incompatible graph mode"
        );
        let log = &mut Backend::configure(&mut self.0)?.log;
        log.limit = 64 << 10;
        let db = self.0.clone();
        let mut graphs = GraphDatabase {
            session: None,
            db,
            original: self,
            seed: Mutex::default(),
            gate: Mutex::new(Gate::new(0, mode)),
            base: Mutex::default(),
            cache: Mutex::new(storage::TipCache::new(8 << 20)),
            mode,
            insert_chunk_bytes: record::chunk_bytes(
                std::env::var_os("S3GRAPH_MAX_CHUNK_BYTES").as_deref(),
            )?,
            inserts: delta::Cache::default(),
            removes: delta::Cache::default(),
            incremental_membership: false,
            packs: None,
            share_delete_reads: false,
            directory: directory::Directory::default(),
            cache_written_deltas: false,
            fast_discovery: false,
            insert_filter: None,
            direct_move: false,
            parallel_publish: false,
            defer_fold: false,
            reverse: None,
            routes: None,
            shared_scopes: Mutex::new(LruCache::new(std::num::NonZeroUsize::new(1024).unwrap())),
            catalog: Mutex::default(),
            local_mark: Mutex::default(),
            replay_hints: Mutex::default(),
        };
        if let Some(head) = seed {
            ensure!(
                graphs.db.read(HEAD, head_log::MAX_HEAD)?.is_none(),
                "seed requires a fresh destination"
            );

            let slot = Slot {
                epoch: rand::random(),
                ordinal: 1,
            };
            graphs.load_seed(slot, &head)?;
            ensure!(graphs.put_tip(SEED, slot, &head)?, Conflict);
            let base = graphs.save_base(&Cut {
                tips: BTreeMap::from([(SEED, slot)]),
                ..Default::default()
            })?;
            ensure!(
                graphs
                    .db
                    .put_head(Gate::new(base, mode).bytes(), None)?
                    .written,
                Conflict
            );
            graphs.refresh()?;
        } else {
            if graphs.db.read(HEAD, head_log::MAX_HEAD)?.is_none() {
                graphs.db.put_head(Gate::new(0, mode).bytes(), None)?;
            }
            let (mut gate, _) = Gate::read(&graphs.db)?;
            if gate.generation != 0 {
                ensure!(
                    !graphs.db.optimistic_write,
                    "online GC requires durable local writes"
                );
                graphs.session = Some(epoch::Session::register(&graphs.db, gate.generation)?);
                // Register before discovery. A concurrent rotation may already
                // have inventoried participants for the original gate.
            }
            let _ticket = graphs.ticket()?;
            if graphs.session.is_some() {
                gate = Gate::read(&graphs.db)?.0;
            }
            if gate.mode.shared() && mode == Mode::Tombstones {
                graphs.mode = gate.mode;
            }
            ensure!(
                gate.mode == graphs.mode,
                "incompatible graph publication mode"
            );
            *graphs.gate.lock().unwrap() = gate;
            if let Some(&slot) = graphs.inherited(gate.base)?.get(&SEED) {
                graphs.load_seed(slot, &graphs.tip(SEED, slot)?)?;
            }
        }
        graphs.routes = (graphs.mode == Mode::Routed).then(Box::default);
        Ok(graphs)
    }
}

impl GroupUpdate<'_> {
    /// Scheduling hint for independent S3 publishers. Only return a key
    /// when both reads and writes are confined to a single known graph.
    /// Publication still performs its own routing and conflict checks.
    pub fn publication_graph(self) -> Option<[u8; 32]> {
        match self {
            // Reuse the streamed parser's exact graph set, even on large uploads.
            Self::Upload { data, .. } => {
                let names = data.graphs.as_ref()?;
                (names.len() == 1).then(|| graph(names.first().unwrap()))
            }
            // Bound parsing work in the dispatcher. A missing hint just
            // sends the request through the ordinary coordinated path.
            Self::Sparql { text, .. } if text.len() <= crate::reader::SMALL as usize => {
                route(self).ok()??.single_graph().map(graph)
            }
            _ => None,
        }
    }
}

fn route(update: GroupUpdate<'_>) -> Result<Option<Selection>> {
    use spargebra::SparqlParser;
    let selected = match update {
        GroupUpdate::Sparql { text, .. } => {
            if let Some(data) = super::insert::parse(text)? {
                return Ok(Selection::exact(data.into_keys().collect()));
            }
            Selection::update(&SparqlParser::new().parse_update(text)?.operations)
        }
        GroupUpdate::Batch { updates, .. } => {
            let docs = updates
                .iter()
                .map(|s| SparqlParser::new().parse_update(s))
                .collect::<Result<Vec<_>, _>>()?;
            Selection::update(docs.iter().flat_map(|d| &d.operations))
        }
        GroupUpdate::Upload { data, .. } => {
            return Ok(data
                .graphs
                .as_ref()
                .filter(|g| !g.is_empty())
                .cloned()
                .and_then(Selection::exact));
        }
        GroupUpdate::NQuads { bytes, .. } => {
            let mut names = std::collections::BTreeSet::new();
            for row in oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads).for_slice(bytes)
            {
                let g = match row
                    .map_err(|_| super::RequestError::InvalidNQuads)?
                    .graph_name
                {
                    oxrdf::GraphName::NamedNode(n) => n.into_string(),
                    oxrdf::GraphName::DefaultGraph => String::new(),
                    oxrdf::GraphName::BlankNode(_) => {
                        return Err(super::RequestError::BlankGraphName.into());
                    }
                };
                names.insert(g);
                if names.len() > 64 {
                    return Ok(None);
                }
            }
            return Ok(Selection::exact(names));
        }
    };
    Ok(selected)
}

// No lock or admission queue is held on the storage transport. Bound
// rechecks so an abandoned gate cannot spin or block a caller forever.
fn pause(attempt: u32) {
    let cap = 2u64 << attempt.min(5);
    std::thread::sleep(std::time::Duration::from_millis(rand::random_range(
        cap / 2..=cap,
    )));
}
impl GraphDatabase {
    /// Open or create a graph database on local storage.
    pub fn local(dir: impl AsRef<std::path::Path>) -> Result<Self> {
        Database::local(dir)?.into_graph_store()
    }
    /// Open or create a graph database under a dedicated S3 prefix.
    pub fn s3(client: crate::s3::S3) -> Result<Self> {
        Database::s3(client)?.into_graph_store()
    }

    fn seed_roots(&self, cut: &Cut) -> Result<Option<tree::Roots>> {
        let Some(&slot) = cut.get(&SEED) else {
            return Ok(None);
        };
        if let Some((_, roots)) = self
            .seed
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(s, _)| *s == slot)
        {
            return Ok(Some(roots.clone()));
        }
        Ok(Some(self.load_seed(slot, &self.tip(SEED, slot)?)?))
    }
    fn load_seed(&self, slot: Slot, head: &Head) -> Result<tree::Roots> {
        let root = head.root.as_ref().context("invalid seed HEAD")?;
        let data = tree::Cache::reader(&self.db).load(&self.db, root)?;
        let roots = tree::Roots::read(&data, root, head.version)?;
        ensure!(
            roots.get(tree::Kind::Projections).is_none(),
            "detach projections before seeding graph mode"
        );
        *self.seed.lock().unwrap() = Some((slot, roots.clone()));
        Ok(roots)
    }
    fn fork_seed(&self, cut: &Cut, tx: &mut Transaction) -> Result<()> {
        if let Some(seed) = self.seed_roots(cut)?.as_ref()
            && !tx.state.fork_activity(seed)
        {
            let rd = tx.working_reader()?;
            tx.pending.initialize(&rd)?;
        }
        Ok(())
    }
    /// Redirect a fresh staging graph or relink an existing source on a
    /// complete named-graph MOVE. Other updates use normal evaluation.
    pub fn with_direct_move(mut self, enabled: bool) -> Self {
        self.direct_move = enabled;
        self
    }
    /// Route single-graph discovery through a bounded reverse index on shared
    /// INSERT stores. No additional objects or changes to the on-disk format.
    pub fn with_reverse_index(mut self, enabled: bool) -> Self {
        self.reverse = (enabled && self.mode == Mode::Shared).then(Box::default);
        self
    }
    /// Prepare independent private tips concurrently before the final fence.
    pub fn with_parallel_publish(mut self, enabled: bool) -> Self {
        self.parallel_publish = enabled;
        self
    }
    /// Avoid folding live overlays on append and unconditional graph replacement.
    pub fn with_deferred_fold(mut self, enabled: bool) -> Self {
        self.defer_fold = enabled;
        self
    }

    /// Maintain exact membership from sparse mask changes in tombstone mode.
    pub fn with_incremental_membership(mut self, enabled: bool) -> Self {
        self.incremental_membership = enabled && self.independent_deletes();
        self
    }
    /// Coalesce reads of confirmed removal receipts without changing their publication.
    pub fn with_tombstone_packs(mut self, enabled: bool) -> Self {
        self.packs = (enabled && self.independent_deletes()).then(bundle::Packs::default);
        self
    }
    /// Share a read-only observation within one contiguous batch of removals.
    pub fn with_shared_delete_reads(mut self, enabled: bool) -> Self {
        self.share_delete_reads = enabled && self.independent_deletes();
        self
    }
    /// Whether this prefix publishes independent observed-remove records.
    pub fn independent_deletes(&self) -> bool {
        !matches!(self.mode, Mode::Inserts | Mode::Local)
    }

    /// Share verified delta payloads with the bounded insert read cache.
    /// This option does not change the on-disk format or the visibility set.
    #[must_use]
    pub fn with_delta_write_cache(mut self, enabled: bool) -> Self {
        self.cache_written_deltas = enabled;
        self
    }

    /// Use a complete single LIST response as a delta observation. Multiple
    /// pages and local directory scans still require matching passes.
    #[must_use]
    pub fn with_fast_delta_discovery(mut self, enabled: bool) -> Self {
        self.fast_discovery = enabled;
        self
    }

    pub fn remote(&self) -> bool {
        self.db.remote()
    }
    /// Use a bounded, per-request overlap filter instead of blind publication.
    #[must_use]
    pub fn with_insert_filter(mut self, budget: Option<usize>) -> Self {
        self.insert_filter = budget;
        self
    }
    pub fn catalog_cache_bytes(&self) -> usize {
        self.original.catalog_cache_bytes()
            + self.catalog.lock().unwrap().as_ref().map_or(0, |v| v.bytes)
    }
    pub fn database(&self) -> &Database {
        &self.original
    }
    fn refresh(&self) -> Result<Gate> {
        let (gate, _) = Gate::read(&self.db)?;
        ensure!(
            gate.mode == self.mode && (gate.generation != 0) == self.session.is_some(),
            "incompatible graph publication mode, reopen the store"
        );
        *self.gate.lock().unwrap() = gate;
        Ok(gate)
    }
    fn current(&self) -> Result<Cut> {
        self.current_for(None)
    }
    fn current_for(&self, scope: Option<&Selection>) -> Result<Cut> {
        let only = if self.reverse.is_some() || self.routes.is_some() {
            scope
                .and_then(Selection::exact_names)
                .filter(|s| s.len() == 1)
                .and_then(|s| s.into_iter().next())
        } else {
            None
        };
        for attempt in 0..24 {
            // A filesystem publish always replaces HEAD atomically. Hold the
            // inode across discovery so a deleted inode cannot be reused.
            #[cfg(unix)]
            let local = match &self.db.storage {
                super::Medium::Disk(dir) => Some((std::fs::File::open(dir.join(HEAD))?, dir)),
                _ => None,
            };
            let gate = self.refresh()?;
            if !gate.active() {
                pause(attempt);
                continue;
            }
            // Discovery validates paged listings before constructing the cut.
            // Every path still brackets the observation with fresh gate reads.
            // A projection may read its ontology and other dependency graphs.
            let only = match only {
                Some(_) if self.inherited(gate.base)?.contains_key(&PROJECTIONS) => None,
                v => v,
            };
            let cut = match self.list(gate, only) {
                Err(e) if e.is::<Conflict>() => {
                    pause(attempt);
                    continue;
                }
                result => result?,
            };
            if self.fast_discovery || cut == self.list(gate, only)? {
                #[cfg(unix)]
                if let Some((file, dir)) = local {
                    use std::os::unix::fs::MetadataExt;
                    let first = file.metadata()?;
                    let last = std::fs::metadata(dir.join(HEAD))?;
                    if (first.dev(), first.ino()) != (last.dev(), last.ino()) {
                        pause(attempt);
                        continue;
                    }
                    return Ok(cut);
                }
                if gate != self.refresh()? {
                    pause(attempt);
                    continue;
                }
                return Ok(cut);
            }
            pause(attempt);
        }
        Err(Conflict.into())
    }
    /// Persist an immutable version vector. The returned handle is opaque.
    pub fn snapshot(&self) -> Result<u64> {
        let _ticket = self.ticket()?;
        let _pin = if self.session.is_some() {
            Some(self.db.lease()?)
        } else {
            None
        };
        let _guard = if self.online_gc_enabled() {
            self.local_guard()?
        } else {
            None
        };
        self.save_cut(&self.current()?)
    }

    /// A live view is not assigned a global number. Version zero means live.
    pub fn prepare_query(
        &self,
        snapshot: Option<u64>,
        text: &str,
        union: bool,
    ) -> Result<PreparedSnapshot> {
        let plan = self.db.reuse.parse(text, union, true)?;
        let ticket = self.ticket()?;
        let cut = match snapshot {
            Some(id) => {
                ensure!(
                    id & storage::BASE_ID == 0,
                    "internal graph base is not a snapshot"
                );
                self.load_cut(id)?
            }
            None => self.current_for(plan.selection.as_ref())?,
        };
        let (manifest, lease, _) = self.assemble(&cut, plan.selection.as_ref(), false)?;
        let lease = lease.pinned(Lease::protect(&self.db, None, ticket));
        PreparedSnapshot::graph_view(&plan, manifest.reader(lease)?, snapshot.unwrap_or(0), union)
    }
    fn assemble(
        &self,
        cut: &Cut,
        scope: Option<&Selection>,
        update: bool,
    ) -> Result<(Manifest, Arc<Lease>, tombstone::Changes)> {
        let mut sources = BTreeMap::new();
        let mut all = Manifest::default();
        if let Some(seed) = self.seed_roots(cut)?.as_ref() {
            let m = super::history::seed_view(&self.db, seed, scope, update)?;
            let mut remap = Vec::with_capacity(m.graphs.len());
            for name in m.graphs {
                if cut.contains_key(&graph(&name)) {
                    remap.push(None)
                } else {
                    remap.push(Some(all.graphs.len().try_into()?));
                    all.graphs.push(name);
                }
            }
            for mut p in m.parts {
                if let Some(id) = p.segment.graph_id {
                    let Some(id) = remap[id as usize] else {
                        continue;
                    };
                    p.segment.graph_id = Some(id);
                } else if cut.contains_key(&graph("")) {
                    continue;
                }
                all.parts.push(p);
            }
        }
        // A predicate-only filter cannot route an unknown graph. Keep the
        // default stream unless the algebra rules it out as well.
        let names = scope.and_then(Selection::exact_names);
        let entries: Vec<_> = cut
            .iter()
            .filter(|(g, _)| {
                **g != RECEIPTS
                    && **g != PROJECTIONS
                    && **g != SEED
                    && names.as_ref().is_none_or(|set| set.contains(*g))
            })
            .collect();
        for chunk in entries.chunks(16) {
            let manifests: Vec<_> = chunk
                .par_iter()
                .map(|&(&g, &slot)| -> Result<_> {
                    let head = self.tip(g, slot)?;
                    let lease = Lease::branch(&self.db, View::branch(&head), false);
                    let mut tx =
                        Transaction::begin_on(lease, head, None, "view", tree::Cache::group())?;
                    tx.expand()?;
                    Ok((g, tx.work, tx.lease))
                })
                .collect::<Result<_>>()?;
            for (g, m, lease) in manifests {
                ensure!(
                    m.graphs.len() <= 1 && m.graphs.iter().all(|name| graph(name) == g),
                    "graph directory mismatch"
                );
                let id = all.graphs.len().try_into()?;
                all.graphs.extend(m.graphs);
                for mut p in m.parts {
                    ensure!(
                        p.segment.graph_id == if g == graph("") { None } else { Some(0) },
                        "graph scope mismatch"
                    );
                    p.segment.graph_id = p.segment.graph_id.map(|_| id);
                    let name = &p.blob.name;
                    if let src @ (Source::Inline(_) | Source::Packed(_)) =
                        lease.backend.resolve(name)?
                    {
                        sources.insert(name.clone(), src);
                    }
                    all.parts.push(p);
                }
            }
        }
        self.add_deltas(cut, scope, &mut all, &mut sources)?;
        all.parts.sort_by(|a, b| {
            a.blob
                .name
                .cmp(&b.blob.name)
                .then_with(|| a.extent.map(|e| e.offset).cmp(&b.extent.map(|e| e.offset)))
        });
        // Capture changed rows only after the reader's segment order is fixed.
        let changes = self.mask_observed(cut, &mut all, update)?;
        Ok((
            all,
            Lease::branch(&self.db, View::Snapshot(sources), false),
            changes,
        ))
    }
}

#[cfg(test)]
mod tests;
