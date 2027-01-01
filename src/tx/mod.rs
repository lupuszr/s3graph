//! Optimistic, immutable RDF snapshots. Only HEAD is replaced.
mod activity;
pub use activity::{Activity, ActivityCache, WindowEnd};
mod backend;
mod graph_keys;
mod query_pin;
mod reads;
mod reuse;
pub use crate::memory::MemoryOptions;
pub use reads::ReadOptions;
pub use reuse::{ReuseMetrics, ReuseOptions};
/// Isolate S3 pin registration by default for the reader and writer pools.
pub const DEFAULT_PIN_OWNER: bool = true;
/// Default S3 reader registration reuse between consecutive queries.
pub const DEFAULT_READ_PIN_IDLE_MS: u64 = 1_000;
/// Shared raw range cache size for S3 databases and HTTP servers.
pub const DEFAULT_RDF_CACHE_MIB: usize = 32;
/// Maximum retained size of the last immutable prepared catalog per database.
pub const DEFAULT_CATALOG_CACHE_MIB: usize = 32;
mod batch;
mod cache;
mod filter;
mod insert;
pub use filter::InsertFilter;
mod maintenance;
mod packing;
pub use packing::DEFAULT_OBJECT_BYTES;
mod selective;
pub use maintenance::Maintenance;
pub use selective::PreparedSnapshot;
mod dedup;
mod diff;
mod graph_mvcc;
mod group;
pub use graph_mvcc::{GraphDatabase, GraphRevision, RevisionOptions};
pub use group::{CommitGroup, GroupUpdate};
mod head_log;
mod history;
pub use diff::Diff;
mod manifest;
mod membership;
pub mod projection;
mod sweep;
mod tree;
mod update;
mod upload;
pub use upload::{ParsedUpload, PreparedUpload};
mod wire;
pub use backend::Io;
pub(crate) use backend::valid_key;

use crate::{
    query::{Answer, QueryStream},
    reader::Reader,
    s3::S3,
};
use anyhow::{Context, Result, ensure};
use backend::{Backend, DATA, HEAD, Lease, Medium, PACK, PIN, VERSION, matches_key, sha, unique};
use manifest::{Head, Manifest, Receipt};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::Read,
    path::Path,
    sync::Arc,
};

pub(crate) use wire::Masks;

/// Metadata options for a database handle and its clones.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Zero disables the cross-snapshot cache.
    pub cache_bytes: usize,
    /// Write routing summaries and use them in prepared snapshots.
    pub lazy: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            cache_bytes: 8 << 20,
            lazy: true,
        }
    }
}

/// Transaction optimizations for this database and its clones.
/// Both are enabled by default, independently of the prepared read catalog cache.
#[derive(Clone, Copy, Debug)]
pub struct WriteOptions {
    /// Reuse verified immutable B+ pages within the existing Options::cache_bytes budget.
    pub shared_cache: bool,
    /// Limit fixed-graph SPARQL updates to the graphs they read or write.
    pub selective: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            shared_cache: true,
            selective: true,
        }
    }
}

/// S3 commit settings. The three optimizations are enabled on S3 only.
/// Local durability and HEAD checks are unchanged.
#[derive(Clone, Copy, Debug)]
pub struct PublicationOptions {
    /// Keep the shared writer registration alive after the last writer.
    /// A nonzero duration can temporarily defer collection by other handles.
    pub writer_pin_idle: std::time::Duration,
    /// Require an exact SHA-256 acknowledgement or read the new object back.
    pub put_checksum: bool,
    /// Upload small RDF objects concurrently with the immutable catalog.
    pub parallel_uploads: bool,
}

/// Default grace period after the last active writer on an S3 handle.
pub const DEFAULT_WRITER_PIN_IDLE_MS: u64 = 5_000;

/// Reuse one acknowledged S3 HEAD per active writer registration.
pub const DEFAULT_REUSE_WRITER_HEAD: bool = true;

impl Default for PublicationOptions {
    fn default() -> Self {
        Self {
            writer_pin_idle: std::time::Duration::from_millis(DEFAULT_WRITER_PIN_IDLE_MS),
            put_checksum: true,
            parallel_uploads: true,
        }
    }
}

impl PublicationOptions {
    /// Release each writer pin immediately and stage with serial PUTs and read-back.
    pub const fn disabled() -> Self {
        Self {
            writer_pin_idle: std::time::Duration::ZERO,
            put_checksum: false,
            parallel_uploads: false,
        }
    }
}

/// One local directory or S3 prefix. Clones share transport and I/O counters.
#[derive(Clone)]
pub struct Database(
    Arc<Backend>,
    Option<Arc<query_pin::Pool>>,
    Option<Arc<query_pin::Pool>>,
);

/// The reader keeps this immutable version pinned until it is dropped.
pub struct Snapshot {
    /// Logical UTC publication time, absent for v0 and pre-index snapshots.
    pub timestamp_micros: Option<u64>,
    pub version: u64,
    pub reader: Reader,
}
impl Snapshot {
    pub fn query(&self, text: &str) -> Result<Answer> {
        self.reader.query(text)
    }
    /// The returned stream borrows this snapshot and its version pin.
    pub fn query_stream(&self, text: &str) -> Result<QueryStream<'_>> {
        self.reader.query_stream(text)
    }
}
#[derive(Debug, Serialize)]
pub struct Commit {
    /// Opaque identifier of the retained graph observation, when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// A publication receipt for graph writes. Only numbered writes return
    /// a database bookmark here. Use `revision` for per-graph history.
    pub version: u64,
    pub replayed: bool,
    pub conflicts: u32,
}
#[derive(Debug, Serialize)]
pub struct Collection {
    pub oldest: u64,
    pub deleted: usize,
}
#[derive(Debug)]
pub struct Conflict;
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("transaction conflict: start a new transaction on the latest version")
    }
}
impl std::error::Error for Conflict {}

/// History lookup and comparison failures safe to report to a client.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HistoryError {
    #[error("version does not exist")]
    NotFound,
    #[error("snapshot no longer retained")]
    Expired,
    #[error("old snapshots have no commit timestamps")]
    Undated,
    #[error("diff exceeds 32 MiB scan budget")]
    DiffTooLarge,
}

/// Stable client errors distinguish invalid requests from storage failures.
/// Callers can downcast an anyhow error without inspecting its message.
#[derive(Clone, Copy, Debug)]
pub enum RequestError {
    RequestIdMismatch,
    GraphExists,
    UnknownGraph,
    UnsupportedLoad,
    EmptyBatch,
    InvalidNQuads,
    BlankGraphName,
    TermTooLong,
    TooManyChanges,
    InsertObjectTooLarge,
}
impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RequestIdMismatch => "request ID already committed with different contents",
            Self::GraphExists => "graph exists",
            Self::UnknownGraph => "unknown graph",
            Self::EmptyBatch => "expected a nonempty list of SPARQL updates",
            Self::UnsupportedLoad => "LOAD is unsupported",
            Self::InvalidNQuads => "invalid N-Quads",
            Self::BlankGraphName => "graph names must be IRIs",
            Self::TermTooLong => "term exceeds dictionary contract",
            Self::InsertObjectTooLarge => "encoded INSERT object exceeds 1 GiB",
            Self::TooManyChanges => {
                return write!(
                    f,
                    "update exceeds {} candidate changes",
                    update::MAX_CHANGES
                );
            }
        })
    }
}
impl std::error::Error for RequestError {}

impl Database {
    pub fn local(dir: impl AsRef<Path>) -> Result<Self> {
        Self::local_with_options(dir, Options::default())
    }
    pub fn local_with_options(dir: impl AsRef<Path>, options: Options) -> Result<Self> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        let dir = dir.canonicalize()?;
        ensure!(
            !dir.join("pin.json").exists(),
            "use a separate transaction directory and import the snapshot"
        );
        if let Some(parent) = dir.parent() {
            File::open(parent)?.sync_all()?
        }
        Ok(Self(
            Arc::new(Backend::new(backend::Shared {
                log: Default::default(),
                models: Default::default(),
                storage: Medium::Disk(dir),
                io: Default::default(),
                cache: std::sync::Mutex::new(cache::Shared::new(options.cache_bytes)),
                prepared: history::PreparedCache::new(options),
                reuse: Default::default(),
                writes: Default::default(),
                prune_missing_graphs: false,
                pin_owner: false,
                optimistic_write: false,
                reuse_writer_head: false,
                publication: PublicationOptions::disabled(),
                rdf: reads::Reads::new(Default::default()),
                options,
            })),
            None,
            None,
        ))
    }
    pub fn s3(client: S3) -> Result<Self> {
        Self::s3_with_options(client, Options::default())
    }
    pub fn s3_with_options(client: S3, options: Options) -> Result<Self> {
        ensure!(!client.prefix.is_empty(), "dedicated S3 prefix required");
        Self(
            Arc::new(Backend::new(backend::Shared {
                log: Default::default(),
                models: Default::default(),
                storage: Medium::S3(client),
                io: Default::default(),
                cache: std::sync::Mutex::new(cache::Shared::new(options.cache_bytes)),
                prepared: history::PreparedCache::new(options),
                reuse: Default::default(),
                writes: Default::default(),
                prune_missing_graphs: false,
                pin_owner: DEFAULT_PIN_OWNER,
                optimistic_write: false,
                reuse_writer_head: DEFAULT_REUSE_WRITER_HEAD,
                publication: PublicationOptions::disabled(),
                rdf: reads::Reads::new(ReadOptions {
                    rdf_cache_bytes: DEFAULT_RDF_CACHE_MIB << 20,
                    ..Default::default()
                }),
                options,
            })),
            Some(query_pin::Pool::configured(
                std::time::Duration::from_millis(DEFAULT_READ_PIN_IDLE_MS),
                false,
                DEFAULT_PIN_OWNER,
            )?),
            None,
        )
        .with_publication_options(PublicationOptions::default())
    }
    /// Drop cross-snapshot metadata buffers without affecting pinned readers.
    pub fn clear_metadata_cache(&self) {
        self.0.cache.lock().unwrap().clear();
        self.0.prepared.clear();
        self.0.reuse.clear();
    }
    /// Configure before cloning the handle.
    pub fn with_write_options(mut self, options: WriteOptions) -> Result<Self> {
        crate::tx::Backend::configure(&mut self.0)?.writes = options;
        Ok(self)
    }
    /// Allow local commits to complete after atomic publication in the OS cache.
    /// Configure before cloning the handle. Only use for rebuildable data.
    /// A machine crash may lose acknowledged changes or leave HEAD pointing
    /// at missing objects. Enabling this for S3 returns an error.
    pub fn with_optimistic_write(mut self, enabled: bool) -> Result<Self> {
        ensure!(
            !enabled || !self.0.remote(),
            "optimistic writes require a local database"
        );
        Backend::configure(&mut self.0)?.optimistic_write = enabled;
        Ok(self)
    }

    /// Whether this handle skips local file and directory sync on commit.
    pub fn optimistic_write(&self) -> bool {
        self.0.optimistic_write
    }

    /// For scoped updates, exclude missing named graphs before scanning part summaries.
    /// Configure before cloning the handle. This does not affect query planning.
    pub fn with_writer_graph_pruning(mut self, enabled: bool) -> Result<Self> {
        Backend::configure(&mut self.0)?.prune_missing_graphs = enabled;
        Ok(self)
    }
    /// Let grouped and one-shot S3 updates try the last acknowledged HEAD
    /// under the same writer registration. Enabled by default on S3.
    /// Call before cloning the handle. Readers and begin() stay fresh.
    pub fn with_writer_head_reuse(mut self, enabled: bool) -> Result<Self> {
        crate::tx::Backend::configure(&mut self.0)?.reuse_writer_head = enabled;
        Ok(self)
    }
    /// Configure before sharing the database or opening any transactions.
    pub fn with_publication_options(mut self, options: PublicationOptions) -> Result<Self> {
        let backend = crate::tx::Backend::configure(&mut self.0)?;
        if backend.remote() {
            backend.publication = options;
            self.2 = (!options.writer_pin_idle.is_zero())
                .then(|| {
                    query_pin::Pool::configured(options.writer_pin_idle, true, backend.pin_owner)
                })
                .transpose()?;
        }
        Ok(self)
    }
    /// Set before cloning. Zero disables retention of assembled catalog views.
    pub fn with_catalog_cache_bytes(mut self, bytes: usize) -> Result<Self> {
        crate::tx::Backend::configure(&mut self.0)?
            .prepared
            .set_budget(bytes);
        Ok(self)
    }
    pub fn catalog_cache_bytes(&self) -> usize {
        self.0.prepared.bytes()
    }
    /// Read cumulative counters across clones without resetting them.
    pub fn io(&self) -> Io {
        *self.0.io.lock().unwrap()
    }
    /// Return totals across all clones and reset them atomically.
    pub fn take_io(&self) -> Io {
        std::mem::take(&mut *self.0.io.lock().unwrap())
    }
    /// The source owns the lease, including when the Reader is moved out.
    pub fn snapshot(&self, version: Option<u64>) -> Result<Snapshot> {
        self.open_snapshot(version.map(history::Target::Version))
    }
    /// Last retained commit at or before a Unix timestamp in microseconds.
    pub fn snapshot_at(&self, timestamp_micros: u64) -> Result<Snapshot> {
        self.open_snapshot(Some(history::Target::Time(timestamp_micros)))
    }
    fn open_snapshot(&self, target: Option<history::Target>) -> Result<Snapshot> {
        let mut cache = tree::Cache::reader(&self.0);
        let view = self.open_view(target, &mut cache, false)?;
        Ok(Snapshot {
            version: view.version,
            timestamp_micros: view.time,
            reader: view.selected.reader(view.lease, &mut cache)?,
        })
    }
    fn read_snapshot(
        &self,
        lease: Arc<Lease>,
        head: &Head,
        target: history::Target,
    ) -> Result<Snapshot> {
        let mut cache = tree::Cache::reader(&self.0);
        let (version, timestamp_micros, selected) =
            history::select(&self.0, head, target, &mut cache)?;
        Ok(Snapshot {
            version,
            timestamp_micros,
            reader: selected.reader(lease, &mut cache)?,
        })
    }
    /// Publish the RDF view of a retained version under a new version number.
    pub fn restore(&self, id: &str, version: u64) -> Result<Commit> {
        self.restore_inner(id, version, None)
    }
    /// Restore only if the database still matches the version the caller reviewed.
    /// Replaying an acknowledged request returns its original receipt.
    pub fn restore_if_current(&self, id: &str, version: u64, expected: u64) -> Result<Commit> {
        self.restore_inner(id, version, Some(expected))
    }
    fn restore_inner(&self, id: &str, version: u64, expected: Option<u64>) -> Result<Commit> {
        let mut tx = self.begin(id)?;
        tx.record(b"restore", &version.to_le_bytes());
        if let Some(v) = expected {
            tx.record(b"expected-version", &v.to_le_bytes());
        }
        tx.append_only = false;
        if !tx.replay() {
            ensure!(expected.is_none_or(|v| v == tx.base_version()), Conflict);
            tx.state.restore(&self.0, &tx.head, version, &mut tx.work)?;
            if tx.state.needs_baseline() {
                let rd = self.read_snapshot(
                    tx.lease.clone(),
                    &tx.head,
                    history::Target::Version(version),
                )?;
                tx.pending.initialize(&rd.reader)?;
            }
        }
        tx.commit()
    }
    /// Use a fresh ID for each logical request. An uncertain retry must
    /// repeat the same ID and sequence of update strings.
    pub fn begin(&self, id: &str) -> Result<Transaction> {
        self.begin_request(id, false).map(|(tx, _)| tx)
    }
    fn writer_base(
        &self,
        usage: Option<&query_pin::Usage>,
    ) -> Result<(Head, Option<String>, bool)> {
        if self.0.reuse_writer_head
            && let Some((head, tag)) = usage.and_then(query_pin::Usage::take_writer_head)
        {
            return Ok((head, Some(tag), true));
        }
        let (head, tag) = Head::read(&self.0)?;
        Ok((head, tag, false))
    }
    fn begin_request(&self, id: &str, allow_hint: bool) -> Result<(Transaction, bool)> {
        let (lease, usage) = self.writer_lease()?;
        let (head, tag, speculative) = self.writer_base(usage.as_ref().filter(|_| allow_hint))?;
        let mut tx = Transaction::begin_on(lease, head, tag, id, tree::Cache::default())?;
        tx.writer_usage = usage;
        Ok((tx, speculative))
    }
    pub fn update(&self, id: &str, sparql: &str) -> Result<Commit> {
        self.update_once(id, |tx| tx.apply(sparql))
    }
    /// Apply separately scoped SPARQL documents in order with one receipt and version.
    pub fn update_batch(&self, id: &str, updates: &[impl AsRef<str>]) -> Result<Commit> {
        self.update_once(id, |tx| tx.apply_batch(updates))
    }

    fn update_once(
        &self,
        id: &str,
        apply: impl Fn(&mut Transaction) -> Result<()>,
    ) -> Result<Commit> {
        let (mut tx, speculative) = self.begin_request(id, true)?;
        let applied = apply(&mut tx);
        // Rejections and replays can return without a CAS. Confirm the base
        // before exposing either, or evaluate once on an authoritative HEAD.
        if speculative && (applied.is_err() || tx.replay()) && Head::read(&self.0)?.1 != tx.tag {
            drop(tx);
            tx = self.begin(id)?;
            apply(&mut tx)?;
            return tx.commit();
        }
        applied?;
        // A cached base can predate the call. On a definite conflict give
        // a read-dependent one-shot request one normal, fresh evaluation.
        // Blind appends already rebase inside commit().
        let retry = speculative && !tx.is_append_only();
        match tx.commit() {
            Err(e) if retry && e.is::<Conflict>() => {
                let mut fresh = self.begin(id)?;
                apply(&mut fresh)?;
                let mut commit = fresh.commit()?;
                commit.conflicts += 1;
                Ok(commit)
            }
            result => result,
        }
    }
    /// Rewrite only visible triples, preserving graph names and blank nodes.
    pub fn compact(&self, id: &str) -> Result<Commit> {
        let mut tx = self.begin(id)?;
        tx.record(b"compact", b"");
        if !tx.replay() {
            let reader = tx.reader()?;
            tx.work.parts.clear();
            tx.first_new = 0;
            tx.pending.physical_only = true;
            tx.copy_graphs(&reader)?;
        }
        tx.commit()
    }
    /// Bootstrap an empty database without mutating the legacy snapshot.
    pub fn import(&self, id: &str, path: &Path) -> Result<Commit> {
        use crate::{store::Local, writer::Anchor};
        let mut pin = Vec::new();
        File::open(path.join("pin.json"))?
            .take(4097)
            .read_to_end(&mut pin)?;
        ensure!(pin.len() <= 4096, "invalid legacy pin length");
        let mut tx = self.begin(id)?;
        tx.record(b"import", &pin);
        if !tx.replay() {
            ensure!(tx.head.version == 0, "import requires an empty database");
            let anchor: Anchor = serde_json::from_slice(&pin)?;
            let source = Reader::open(
                Box::new(Local(path.to_owned())),
                &anchor,
                Default::default(),
            )?;
            tx.copy_graphs(&source)?;
        }
        tx.commit()
    }
    /// S3 pins do not expire. List them for offline crash recovery.
    pub fn pins(&self) -> Result<Vec<String>> {
        self.0.list(PIN)
    }
    /// Administrative recovery only. The caller must establish the owner is dead.
    pub fn release_abandoned_pin(&self, name: &str) -> Result<()> {
        ensure!(self.0.remote() && matches_key(name, PIN), "invalid S3 pin");
        self.0.remove(name)
    }
    /// Keep the newest N versions and the interval back to the oldest S3
    /// reader. Writers and unversioned pins prevent sweeping.
    pub fn gc(&self, keep: u64) -> Result<Collection> {
        ensure!(keep > 0, "keep must be positive");
        if let Some(pool) = &self.2 {
            pool.drain_idle();
        }
        let _guard = self.0.exclusive()?;
        let pinned = query_pin::floor(&self.0)?;
        let (mut head, tag) = Head::read(&self.0)?;
        let mut candidates: HashSet<_> = self
            .0
            .list("tx-")?
            .into_iter()
            .filter(|k| matches_key(k, DATA) || matches_key(k, VERSION) || matches_key(k, PACK))
            .collect();
        head.oldest = head
            .oldest
            .max(head.version.saturating_sub(keep - 1).min(pinned));
        history::mark(&self.0, &head, &mut candidates)?;
        // Fence any delayed publication based on an older HEAD. Only
        // pre-fence keys can be swept, and new writers never reuse names.
        head.fence = unique("");
        if !self.0.put(HEAD, head.encode()?.into(), tag.as_deref())? {
            return Err(Conflict.into());
        }
        ensure!(
            query_pin::floor(&self.0)? >= head.oldest,
            "older reader registered during collection: retention updated, sweep deferred"
        );
        ensure!(
            Head::read(&self.0)?.0.fence == head.fence,
            "concurrent publication: sweep deferred"
        );
        let candidates: Vec<_> = candidates.into_iter().collect();
        self.0.sweep(&candidates)?;
        if let Medium::Disk(dir) = &self.0.storage {
            for file in fs::read_dir(dir)? {
                let file = file?;
                if file
                    .file_name()
                    .to_string_lossy()
                    .strip_prefix(".tx-stage-")
                    .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
                    && file.file_type()?.is_file()
                {
                    fs::remove_file(file.path())?;
                }
            }
            File::open(dir)?.sync_all()?;
        }
        Ok(Collection {
            oldest: head.oldest,
            deleted: candidates.len(),
        })
    }
}

/// Dropping without committing leaves unreachable objects for a later GC.
#[must_use = "commit the transaction to publish its changes"]
pub struct Transaction {
    writer_usage: Option<query_pin::Usage>,
    lease: Arc<Lease>,
    head: Head,
    tag: Option<String>,
    work: Manifest,
    state: history::State,
    pending: membership::Pending,
    first_new: usize,
    id: String,
    intent: Sha256,
    recorded: bool,
    append_only: bool,
    skipped_bytes: u64,
    skipped_triples: u64,
    failed: bool,
}
impl Transaction {
    fn begin_on(
        lease: Arc<Lease>,
        head: Head,
        tag: Option<String>,
        id: &str,
        cache: tree::Cache,
    ) -> Result<Self> {
        ensure!(
            !id.is_empty() && id.len() <= 1024,
            "expected a nonempty request ID up to 1024 bytes"
        );
        Self::begin_digest(lease, head, tag, sha(id.as_bytes()), cache)
    }

    fn begin_digest(
        lease: Arc<Lease>,
        head: Head,
        tag: Option<String>,
        id: String,
        cache: tree::Cache,
    ) -> Result<Self> {
        let (state, work) = history::State::begin_with_cache(&lease.backend, &head, &id, cache)?;
        let first_new = work.parts.len();
        Ok(Transaction {
            writer_usage: None,
            lease,
            head,
            tag,
            work,
            first_new,
            id,
            state,
            pending: membership::Pending::default(),
            intent: Sha256::new(),
            recorded: false,
            append_only: true,
            skipped_bytes: 0,
            skipped_triples: 0,
            failed: false,
        })
    }

    pub fn base_version(&self) -> u64 {
        self.head.version
    }
    /// Blind appends can reuse staged segments across publication conflicts.
    pub fn is_append_only(&self) -> bool {
        self.append_only && self.skipped_bytes == 0 && self.skipped_triples == 0
    }
    fn expand(&mut self) -> Result<()> {
        self.state.expand(&self.lease.backend, &mut self.work)
    }
    fn reader(&mut self) -> Result<Reader> {
        self.expand()?;
        self.working_reader()
    }
    // Only use after preparing the entire operation's graph scope.
    fn working_reader(&self) -> Result<Reader> {
        let mut reader = self.work.reader(self.lease.clone())?;
        self.state
            .attach_projections(&mut reader, &self.lease, &self.work);
        Ok(reader)
    }
    fn replay(&self) -> bool {
        self.work.receipts.contains_key(&self.id)
    }
    fn record(&mut self, kind: &[u8], bytes: &[u8]) {
        self.recorded = true;
        self.intent.update(kind);
        self.intent.update((bytes.len() as u64).to_le_bytes());
        self.intent.update(bytes);
    }
    pub fn query(&mut self, text: &str) -> Result<Answer> {
        self.query_with(text, |stream| stream.collect())
    }

    /// Consume a streaming read of the transaction's private working set.
    /// The temporary reader and its lease live until the callback returns.
    pub fn query_with<T>(
        &mut self,
        text: &str,
        consume: impl FnOnce(QueryStream<'_>) -> Result<T>,
    ) -> Result<T> {
        ensure!(
            !self.failed && !self.replay(),
            "failed or already committed transaction"
        );
        self.append_only = false;
        let reader = self.reader()?;
        consume(reader.query_stream(text)?)
    }
    /// Apply the whole SPARQL Update request privately. Any failure aborts
    /// the transaction. A replay validates the request digest at commit.
    pub fn apply(&mut self, text: &str) -> Result<()> {
        self.apply_sparql(text, None, || insert::parse(text))
            .map(|_| ())
    }

    fn replay_receipt(&self, m: &Manifest, intent: &str, conflicts: u32) -> Result<Option<Commit>> {
        let Some(r) = m.receipts.get(&self.id) else {
            return Ok(None);
        };
        ensure!(r.intent == intent, RequestError::RequestIdMismatch);
        // A previous writer may have exited between rename and sync.
        if let Medium::Disk(dir) = &self.lease.backend.storage
            && !self.lease.backend.optimistic_write
        {
            File::open(dir)?.sync_all()?;
        }
        Ok(Some(Commit {
            revision: None,
            version: r.version,
            replayed: true,
            conflicts,
        }))
    }

    fn verify_staged(&self) -> Result<()> {
        let backend = &self.lease.backend;
        // New blobs must be both durable and readable before the only
        // publication point. Already committed dependencies are immutable.
        let mut verified = HashSet::new();
        for part in self.work.parts.iter().filter(|p| p.staged) {
            if verified.insert(&part.blob.name) {
                part.blob.load(backend, part.blob.bytes.try_into()?)?;
            }
        }

        Ok(())
    }

    fn write_version(&mut self, intent: &str) -> Result<Head> {
        if self.work.buffered.is_empty() {
            return self.write_catalog(intent);
        }
        let mut buffers = std::mem::take(&mut self.work.buffered);
        // Packed parts share one key. A subsequent CLEAR may also have
        // removed every reference to an uncommitted object.
        let pending: Vec<_> = self
            .work
            .parts
            .iter()
            .filter_map(|p| {
                buffers
                    .remove(&p.blob.name)
                    .map(|bytes| (p.blob.clone(), bytes))
            })
            .collect();
        drop(buffers);
        let db = self.lease.backend.clone();
        // All workers finish under the writer lease, including on failure.
        // Only the caller may publish the resulting root via HEAD.
        std::thread::scope(|scope| {
            let mut workers = Vec::with_capacity(pending.len());
            for (blob, bytes) in pending {
                let db = &db;
                workers.push(std::thread::Builder::new().spawn_scoped(
                    scope,
                    move || -> Result<()> {
                        if !db.put_immutable(&blob, bytes)? {
                            blob.load(db, blob.bytes.try_into()?)?;
                        }
                        Ok(())
                    },
                )?);
            }
            let root = self.write_catalog(intent);
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("RDF upload worker failed"))??;
            }
            root
        })
    }

    fn write_catalog(&mut self, intent: &str) -> Result<Head> {
        let version = self
            .head
            .version
            .checked_add(1)
            .context("version overflow")?;
        self.work.version = version;
        self.work.parent = self.head.root.clone();
        self.work.receipts.insert(
            self.id.clone(),
            Receipt {
                version,
                intent: intent.to_owned(),
            },
        );
        let blob = self.state.write(
            &self.lease.backend,
            &self.head,
            &self.work,
            &mut self.pending,
        )?;
        Ok(Head {
            version,
            oldest: self.head.oldest,
            tail: self.head.tail.clone(),
            root: Some(blob),
            ..Default::default()
        })
    }

    /// Publish once or resolve a retry. Only blind RDF appends
    /// rebase automatically. Downcast the error to [Conflict] for stale work.
    pub fn commit(mut self) -> Result<Commit> {
        ensure!(!self.failed, "transaction is aborted");
        let backend = self.lease.backend.clone();
        let can_rebase = self.is_append_only();
        let mut original = None;
        let intent = hex::encode(self.intent.clone().finalize());
        let mut conflicts = 0;
        if let Some(c) = self.replay_receipt(&self.work, &intent, 0)? {
            return Ok(c);
        }
        self.verify_staged()?;
        loop {
            let next = self.write_version(&intent)?;
            let version = next.version;
            let outcome = publish(
                &backend,
                &next,
                self.tag.as_deref(),
                self.writer_usage.as_ref(),
            );
            if matches!(outcome, Ok(true)) {
                if self.skipped_bytes != 0 || self.skipped_triples != 0 {
                    backend.count(|io| {
                        io.deduplicated_bytes += self.skipped_bytes;
                        io.deduplicated_triples += self.skipped_triples;
                    });
                }
                return Ok(Commit {
                    revision: None,
                    version,
                    replayed: false,
                    conflicts,
                });
            }
            let ambiguous = outcome.is_err();
            if !ambiguous {
                conflicts += 1;
            }
            let reload = || -> Result<_> {
                let (head, tag) = Head::read(&backend)?;
                let (state, m) = history::State::begin(&backend, &head, &self.id)?;
                Ok((head, tag, state, m))
            };
            let (head, tag, mut state, mut latest) = reload()
                .context("outcome uncertain: retry with the same request ID and contents")?;
            if let Some(c) = self.replay_receipt(&latest, &intent, conflicts)? {
                return Ok(c);
            }
            if let Err(e) = outcome {
                return Err(
                    e.context("outcome uncertain: retry with the same request ID and contents")
                );
            }
            if !can_rebase || conflicts >= 16 {
                return Err(Conflict.into());
            }
            // Another writer may have published the same segments. Keep
            // all staged inputs until CAS succeeds, even if the next race
            // deletes one we could have reused on this attempt.
            let staged = original.get_or_insert_with(|| {
                self.work
                    .parts
                    .drain(self.first_new..)
                    .map(|p| {
                        let name = p
                            .segment
                            .graph_id
                            .map_or_else(String::new, |i| self.work.graphs[i as usize].clone());
                        (name, p)
                    })
                    .collect::<Vec<_>>()
            });
            let existing = state.existing(
                &backend,
                &latest,
                staged.iter().map(|(name, _)| name.clone()).collect(),
            )?;
            for (name, p) in staged.iter() {
                if let [section] = p.segment.sections.as_slice()
                    && existing.contains(&dedup::identity(name, p.segment.bytes, section.into()))
                {
                    // The object was already uploaded. This saves a catalog
                    // reference only, so don't count it as avoided PUT bytes.
                    continue;
                }
                let mut part = p.clone();
                part.segment.graph_id = latest.graph(name)?;
                latest.parts.push(part);
            }
            self.work = latest;
            self.state = state;
            self.tag = tag;
            self.head = head;
        }
    }
}

/// Single conditional publication point for individual and grouped writers.
fn publish(
    backend: &Backend,
    head: &Head,
    tag: Option<&str>,
    usage: Option<&query_pin::Usage>,
) -> Result<bool> {
    let body = head.encode()?;
    #[cfg(test)]
    tests::crash("before");
    let outcome = backend.put_head(body.into(), tag)?;
    #[cfg(test)]
    tests::after(Ok(outcome.written))?;
    if !outcome.written {
        backend.count(|s| s.conflicts += 1);
    } else if let (Some(usage), Some(tag)) = (usage, outcome.head_tag) {
        usage.remember_writer_head(head, tag);
    }
    Ok(outcome.written)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "../../benches/support/history.rs"]
mod history_trials;

#[cfg(test)]
#[path = "../../benches/support/overlap.rs"]
mod overlap_trials;
