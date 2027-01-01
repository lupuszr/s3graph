//! HTTP transport for the transactional database. Keep all blocking storage
//! and evaluation, including S3 pin release, off the async I/O threads.
mod admission;
mod dashboard;
mod group;
mod history;
mod protocol;
mod stream;

mod upload;

use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    serve::{Listener, ListenerExt},
};
use protocol::{Kind, header_value};
use s3graph::tx::{Conflict, Database};
use std::{
    collections::HashMap,
    net::SocketAddr,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::Semaphore};

#[derive(clap::Args)]
pub struct Options {
    #[command(flatten)]
    models: super::Models,
    /// Local transaction directory, or dedicated S3 prefix with --bucket.
    database: String,
    #[arg(long)]
    bucket: Option<String>,
    /// Periodically expire numbered bookmarks, keeping at least this many. Off by default.
    #[arg(long)]
    gc_keep: Option<std::num::NonZeroU64>,
    /// Reclaim unreachable data after each successful bookmark collection.
    /// Requires a store previously upgraded with tx enable-online-gc.
    #[arg(long, requires = "gc_keep")]
    gc_reclaim_online: bool,
    /// Delay between bookmark collections, in seconds.
    #[arg(long, requires = "gc_keep", default_value = "300")]
    gc_interval_secs: std::num::NonZeroU64,
    /// Separate additions and graph tips from removal keys in a fresh prefix.
    #[arg(long, requires = "bucket")]
    split_delta_prefixes: bool,
    /// Share one observation across compatible concurrent single-graph removals.
    #[arg(long, requires = "bucket")]
    share_delete_reads: bool,
    /// Publish an immutable per-graph insert directory for LIST-free removals.
    #[arg(long, requires = "bucket")]
    graph_delta_index: bool,
    /// Apply sparse observed removals to graph membership incrementally.
    #[arg(long, requires = "bucket")]
    incremental_membership: bool,
    /// Write and read redundant immutable packs of small removal receipts.
    #[arg(long, requires = "bucket")]
    pack_tombstones: bool,
    /// Use one immutable receipt per multi-graph INSERT DATA on a fresh store.
    #[arg(long, conflicts_with_all = ["split_delta_prefixes", "graph_delta_index"])]
    shared_inserts: bool,
    /// Use verified graph-to-receipt postings for single-graph operations.
    #[arg(long, requires = "shared_inserts")]
    reverse_index: bool,
    /// Persist graph-to-object routes on a fresh shared store. All writers must use this layout.
    #[arg(long, requires = "shared_inserts", conflicts_with = "reverse_index")]
    persistent_reverse_index: bool,
    /// Route fresh temporary inserts directly to the MOVE destination.
    #[arg(long)]
    direct_move: bool,
    /// Publish independent private graph tips concurrently.
    #[arg(long)]
    parallel_publish: bool,
    /// Skip compaction for append-only or fully replaced graph overlays.
    #[arg(long)]
    defer_fold: bool,
    /// Abort a stranded cross-graph coordinator at startup, using a conditional fence.
    #[arg(long)]
    recover_graph_epoch: bool,
    /// Seed a new graph prefix using a copied plain HEAD and pre-copied immutable objects.
    #[arg(long, conflicts_with = "recover_graph_epoch")]
    graph_seed: Option<std::path::PathBuf>,
    /// HTTP address. Anyone who can reach it can read and write.
    #[arg(long, default_value = "127.0.0.1:7878")]
    bind: SocketAddr,
    /// Local only. Skip commit fsync. A system crash can lose or corrupt the database.
    #[arg(long, conflicts_with = "bucket")]
    optimistic_write: bool,
    /// Maximum simultaneous operations, including uploads and blocked streams.
    #[arg(long, default_value = "16")]
    max_concurrent_requests: NonZeroUsize,
    /// Own S3 pin tables on dedicated threads and register distinct versions independently.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::DEFAULT_PIN_OWNER,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    pin_owner: bool,
    /// Slots protected from uploads and writes. Defaults to 4 at capacity 16, fewer on smaller servers.
    #[arg(long)]
    read_reserve: Option<usize>,
    /// Extra writes waiting before body parsing. Zero rejects excess writes immediately.
    #[arg(long, default_value_t = 256)]
    write_queue: usize,
    /// Shared write admission budget in MiB. Larger uploads run alone. Zero disables accounting.
    #[arg(long, default_value_t = 8)]
    write_budget_mib: usize,
    /// Query deadline in milliseconds. Zero disables the deadline.
    #[arg(long, default_value_t = 30_000)]
    query_timeout_ms: u64,
    /// Maximum time to receive a request body in seconds.
    #[arg(long, default_value_t=90, value_parser=clap::value_parser!(u64).range(1..))]
    upload_timeout_secs: u64,
    /// Request body byte limit. Zero imposes no HTTP size limit.
    #[arg(long, default_value_t = 0)]
    max_request_bytes: usize,
    /// Extra evaluations of a read-dependent update after publication conflicts.
    #[arg(long, default_value_t = 16)]
    max_update_retries: u32,
    /// Collect up to N ready graph edits. Zero bypasses the batching queue.
    #[arg(long, default_value_t = 8)]
    group_commit: usize,
    /// Enable overlap filtering per single-graph edit (MiB). Zero selects segment matching.
    #[arg(long)]
    insert_filter_mib: Option<u32>,
    /// Keep one shared S3 query pin for this many idle milliseconds. Zero disables reuse.
    #[arg(long, default_value_t = s3graph::tx::DEFAULT_READ_PIN_IDLE_MS)]
    read_pin_idle_ms: u64,
    /// Shared LRU of immutable RDF ranges in MiB. Zero disables retention.
    #[arg(long, default_value_t = s3graph::tx::DEFAULT_RDF_CACHE_MIB)]
    rdf_cache_mib: usize,
    /// Retain the last prepared catalog up to this size in MiB. Zero disables reuse.
    #[arg(long, default_value_t = s3graph::tx::DEFAULT_CATALOG_CACHE_MIB)]
    catalog_cache_mib: usize,
    /// Reuse immutable catalog pages across writes within the shared metadata budget.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::WriteOptions::default().shared_cache,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    writer_cache: bool,
    /// Read just the affected graphs for statically scoped SPARQL updates.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::WriteOptions::default().selective,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    selective_updates: bool,
    /// Reuse the last S3 HEAD PUT validator for a conditional group commit.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::DEFAULT_REUSE_WRITER_HEAD,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    reuse_writer_head: bool,
    /// Reuse the S3 writer registration after the last writer. Zero disables reuse.
    #[arg(long, default_value_t = s3graph::tx::DEFAULT_WRITER_PIN_IDLE_MS)]
    writer_pin_idle_ms: u64,
    /// Verify immutable S3 uploads by SHA-256 acknowledgement when available.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::PublicationOptions::default().put_checksum,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    put_checksum: bool,
    /// Overlap small RDF uploads with catalog publication preparation on S3.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::PublicationOptions::default().parallel_uploads,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    parallel_uploads: bool,
    /// Parsed SPARQL and selection cache budget in MiB (estimated). Zero disables it.
    #[arg(long, default_value_t = s3graph::tx::ReuseOptions::default().query_bytes >> 20)]
    query_cache_mib: usize,
    /// Shared parsed dictionary root budget in MiB.
    #[arg(long, default_value_t = s3graph::tx::ReuseOptions::default().dictionary_bytes >> 20)]
    dictionary_cache_mib: usize,
    /// Share successful IBF directory validation across an immutable catalog.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::ReuseOptions::default().verify_ibf_once,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    verify_ibf_once: bool,
    /// Stream SELECT results with direct JSON string encoding.
    #[arg(long, action=clap::ArgAction::Set, default_value_t=true,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    fast_json: bool,
    /// Send small response chunks immediately on accepted TCP connections.
    #[arg(long, action=clap::ArgAction::Set, default_value_t=true,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    tcp_nodelay: bool,
    /// Join simultaneous reads of an identical immutable RDF range.
    #[arg(long)]
    singleflight: bool,
    /// Reuse one lazy Rayon prefetch pool across snapshots.
    #[arg(long)]
    shared_prefetch_pool: bool,
    /// Skip detailed reader counters and aggregate HTTP row counters per response.
    #[arg(long)]
    no_read_diagnostics: bool,
    /// Answer unrestricted COUNT(*) from a pinned graph membership record.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::MemoryOptions::default().indexed_counts,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    indexed_counts: bool,
    /// Deduplicate with section and local IDs, checking full terms on a hash hit.
    #[arg(long, action=clap::ArgAction::Set, default_value_t = s3graph::tx::MemoryOptions::default().compact_seen,
          num_args=0..=1, require_equals=true, default_missing_value="true")]
    compact_seen: bool,
    /// Shared decompressed RDF page cache in MiB. Zero disables it.
    #[arg(long, default_value_t = s3graph::tx::MemoryOptions::default().decoded_bytes >> 20)]
    decoded_cache_mib: usize,
    /// Shared query workspace in MiB with temporary spill. Zero keeps local limits.
    #[arg(long, default_value_t = 0)]
    workspace_mib: usize,
    /// Read the union of graphs as the default graph for queries.
    #[arg(long)]
    union: bool,
    /// Enable only these comma-separated read strategies. Defaults to all. Use none to disable.
    #[arg(long, value_enum, value_delimiter = ',')]
    optimize: Vec<super::Strategy>,
}

#[derive(Default)]
struct Metrics {
    queries: AtomicU64,
    updates: AtomicU64,
    retries: AtomicU64,
    replays: AtomicU64,
    conflicts: AtomicU64,
    errors: AtomicU64,
    rejected: AtomicU64,
    cancelled: AtomicU64,
    timeouts: AtomicU64,
    rows: AtomicU64,
    bytes: AtomicU64,
}
struct Server {
    graphs: Arc<s3graph::tx::GraphDatabase>,
    db: Database,
    slots: Arc<Semaphore>,
    admission: admission::Admission,
    capacity: usize,
    limit: usize,
    timeout: Duration,
    upload_timeout: Duration,
    max_update_retries: u32,
    union: bool,
    optimizations: s3graph::reader::ReadOptimizations,

    group_limit: usize,
    group_sender: Option<std::sync::mpsc::Sender<group::Event>>,
    queries: Mutex<HashMap<String, Arc<stream::Control>>>,
    batch_rows: bool,
    fast_json: bool,
    metrics: Metrics,
    dashboard: dashboard::Dashboard,
}
type Shared = Arc<Server>;

#[derive(Debug, Clone, Copy)]
struct Error(StatusCode, &'static str);
impl Error {
    fn bad(message: &'static str) -> Self {
        Self(StatusCode::BAD_REQUEST, message)
    }
    const INTERNAL: Self = Self(StatusCode::INTERNAL_SERVER_ERROR, "operation failed");
    fn database(e: anyhow::Error) -> Self {
        if e.is::<spargebra::SparqlSyntaxError>() {
            return Self::bad("invalid SPARQL syntax");
        }
        if e.is::<s3graph::tx::RegistrationExpired>() {
            return Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage registration expired, restart the server",
            );
        }
        if e.is::<Conflict>() {
            return Self(StatusCode::CONFLICT, "transaction conflict");
        }
        // Expose only known client errors. Storage errors can contain paths.
        if let Some(err) = e.downcast_ref::<s3graph::tx::HistoryError>() {
            use s3graph::tx::HistoryError::*;
            return match err {
                NotFound => Self(StatusCode::NOT_FOUND, "version does not exist"),
                Expired => Self(StatusCode::GONE, "snapshot no longer retained"),
                Undated => Self(
                    StatusCode::CONFLICT,
                    "snapshot has no timestamp, select a version number",
                ),
                DiffTooLarge => Self(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "diff exceeds 32 MiB scan budget",
                ),
                _ => Self::INTERNAL,
            };
        }
        use s3graph::tx::RequestError::*;
        match e.downcast_ref::<s3graph::tx::RequestError>() {
            Some(RequestIdMismatch) => Self(
                StatusCode::CONFLICT,
                "idempotency key already used for another update",
            ),
            Some(UnsupportedLoad) => Self::bad("LOAD is unsupported"),
            Some(InvalidNQuads) => Self::bad("invalid N-Quads"),
            Some(BlankGraphName) => Self::bad("graph names must be IRIs"),
            Some(EmptyBatch) => Self::bad("empty SPARQL batch"),
            Some(GraphExists) => Self(StatusCode::CONFLICT, "graph exists"),
            Some(UnknownGraph) => Self(StatusCode::CONFLICT, "unknown graph"),
            Some(TermTooLong) => Self(
                StatusCode::PAYLOAD_TOO_LARGE,
                "term exceeds dictionary contract",
            ),
            Some(TooManyChanges) => {
                Self(StatusCode::PAYLOAD_TOO_LARGE, "too many candidate changes")
            }
            Some(InsertObjectTooLarge) => Self(
                StatusCode::PAYLOAD_TOO_LARGE,
                "encoded INSERT object exceeds 1 GiB",
            ),
            None => Self::INTERNAL,
        }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, [(header::CACHE_CONTROL, "no-store")], self.1).into_response()
    }
}

fn http_listener(
    listener: TcpListener,
    nodelay: bool,
) -> impl Listener<Io = tokio::net::TcpStream, Addr = SocketAddr> {
    listener.tap_io(move |socket| {
        if let Err(err) = socket.set_nodelay(nodelay) {
            eprintln!("Could not set TCP_NODELAY on HTTP connection: {err}");
        }
    })
}

pub fn run(options: Options) -> anyhow::Result<()> {
    let optimizations = super::strategies(&options.optimize)?;
    let capacity = options.max_concurrent_requests.get();
    anyhow::ensure!(
        capacity <= Semaphore::MAX_PERMITS,
        "too many concurrent requests"
    );
    let admission = admission::Admission::new(
        capacity,
        options.read_reserve,
        options.write_queue,
        options.write_budget_mib,
    )?;
    let db = super::open_database(options.database, options.bucket)?.with_read_options(
        s3graph::tx::ReadOptions {
            rdf_cache_bytes: options
                .rdf_cache_mib
                .checked_mul(1 << 20)
                .ok_or_else(|| anyhow::anyhow!("RDF cache size overflow"))?,
            singleflight: options.singleflight,
            shared_pool: options.shared_prefetch_pool,
            skip_diagnostics: options.no_read_diagnostics,
        },
    )?;
    let mib = |size: usize| {
        size.checked_mul(1 << 20)
            .ok_or_else(|| anyhow::anyhow!("memory size overflow"))
    };
    let db = db.with_write_options(s3graph::tx::WriteOptions {
        shared_cache: options.writer_cache,
        selective: options.selective_updates,
    })?;
    let db = db.with_optimistic_write(options.optimistic_write)?;
    let db = db.with_writer_head_reuse(options.reuse_writer_head)?;
    let db = db.with_publication_options(s3graph::tx::PublicationOptions {
        writer_pin_idle: std::time::Duration::from_millis(options.writer_pin_idle_ms),
        put_checksum: options.put_checksum,
        parallel_uploads: options.parallel_uploads,
    })?;
    let db = db.with_reuse_options(s3graph::tx::ReuseOptions {
        query_bytes: mib(options.query_cache_mib)?,
        dictionary_bytes: mib(options.dictionary_cache_mib)?,
        verify_ibf_once: options.verify_ibf_once,
    })?;
    let db = db.with_catalog_cache_bytes(mib(options.catalog_cache_mib)?)?;
    let db = db.with_memory_options(s3graph::tx::MemoryOptions {
        indexed_counts: options.indexed_counts,
        compact_seen: options.compact_seen,
        decoded_bytes: mib(options.decoded_cache_mib)?,
        workspace_bytes: mib(options.workspace_mib)?,
    })?;
    let db = options
        .models
        .configure(db)?
        .with_query_pin_idle(Duration::from_millis(options.read_pin_idle_ms))?
        .with_pin_owner(options.pin_owner)?
        .with_writer_graph_pruning(true)?;
    let seed = if let Some(path) = options.graph_seed {
        anyhow::ensure!(
            std::fs::metadata(&path)?.len() == 96,
            "expected a 96-byte plain HEAD"
        );
        Some(std::fs::read(path)?)
    } else {
        None
    };
    let graphs = if options.persistent_reverse_index {
        db.into_routed_inserts(seed.as_deref())?
    } else if options.shared_inserts {
        db.into_shared_inserts(seed.as_deref())?
    } else {
        db.into_graph_tombstones_with_layout(
            seed.as_deref(),
            options.split_delta_prefixes,
            options.graph_delta_index,
        )?
    }
    .with_reverse_index(options.reverse_index)
    .with_direct_move(options.direct_move)
    .with_parallel_publish(options.parallel_publish)
    .with_deferred_fold(options.defer_fold)
    .with_shared_delete_reads(options.share_delete_reads);
    let graphs = Arc::new(
        graphs
            .with_insert_filter(
                options
                    .insert_filter_mib
                    .map(|v| mib(v as usize))
                    .transpose()?,
            )
            .with_incremental_membership(options.incremental_membership)
            .with_tombstone_packs(options.pack_tombstones)
            .with_delta_write_cache(true)
            .with_fast_delta_discovery(true),
    );
    anyhow::ensure!(
        !options.gc_reclaim_online || graphs.online_gc_enabled(),
        "run tx enable-online-gc with all clients stopped before --gc-reclaim-online"
    );
    if options.recover_graph_epoch {
        graphs.recover()?;
    }
    let db = graphs.database().clone();
    let group_limit = options.group_commit.min(capacity);
    let (sender, receiver) = std::sync::mpsc::channel();
    // Keep the last blocking client reference outside the Tokio runtime.
    let state = Arc::new(Server {
        graphs,
        db: db.clone(),
        batch_rows: options.no_read_diagnostics,
        group_limit,
        group_sender: (group_limit > 0).then_some(sender),
        capacity,
        slots: Arc::new(Semaphore::new(capacity)),
        admission,
        limit: if options.max_request_bytes == 0 {
            usize::MAX
        } else {
            options.max_request_bytes
        },
        timeout: Duration::from_millis(options.query_timeout_ms),
        upload_timeout: Duration::from_secs(options.upload_timeout_secs),
        max_update_retries: options.max_update_retries,
        union: options.union,
        optimizations,
        fast_json: options.fast_json,
        queries: Mutex::default(),
        metrics: Metrics::default(),
        dashboard: dashboard::Dashboard::default(),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let pool = runtime.handle().clone();
    let worker = (group_limit > 0)
        .then(|| {
            std::thread::Builder::new()
                .name("s3graph-dispatch".into())
                .spawn(move || group::run(receiver, group_limit, pool))
        })
        .transpose()?;
    // Use a dedicated blocking worker so a slow object store cannot stall
    // request dispatch. Never overlap passes or drop the last client in Tokio.
    let (gc_stop, gc_shutdown) = std::sync::mpsc::channel::<()>();
    let collector = options
        .gc_keep
        .map(|keep| {
            let graphs = state.graphs.clone();
            let interval = Duration::from_secs(options.gc_interval_secs.get());
            std::thread::Builder::new()
                .name("s3graph-gc".into())
                .spawn(move || {
                    while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                        gc_shutdown.recv_timeout(interval)
                    {
                        match graphs.gc(keep.get()) {
                            Ok(report) => {
                                if report.deleted > 0 {
                                    eprintln!(
                                        "GC retained from version {}, deleted {} bookmark objects",
                                        report.oldest, report.deleted
                                    );
                                }
                                if options.gc_reclaim_online {
                                    match graphs.reclaim_online() {
                                        Ok(n) => {
                                            eprintln!("Online GC reclaimed {n} physical objects")
                                        }
                                        Err(e) => eprintln!(
                                            "Online GC deferred until the next interval: {e:#}"
                                        ),
                                    }
                                }
                            }
                            Err(e) => {
                                eprintln!("Bookmark GC deferred until the next interval: {e:#}")
                            }
                        }
                    }
                })
        })
        .transpose()?;
    let result = runtime.block_on(async move {
        state.dashboard.start();
        let app = Router::new()
            .route("/", get(dashboard::page))
            .route("/ui", get(dashboard::page))
            .route("/dashboard.js", get(dashboard::script))
            .route("/api/activity/{minutes}", get(dashboard::activity))
            .route("/api/resources", get(dashboard::resources))
            .route("/api/diff", get(history::diff))
            .route("/api/restore", post(history::restore))
            .route("/api/snapshot", post(snapshot))
            .route("/api/compact-inserts", post(compact_inserts))
            .route("/sparql", get(operation).post(operation))
            .route("/query", get(operation).post(operation))
            .route("/update", post(operation))
            .route("/queries/{id}", delete(cancel))
            .route("/health", get(|| async { "ok\n" }))
            .route("/metrics", get(metrics))
            .with_state(state.clone());
        let listener = TcpListener::bind(options.bind).await?;
        println!("Listening on http://{}", listener.local_addr()?);
        axum::serve(http_listener(listener, options.tcp_nodelay), app)
            .with_graceful_shutdown(async move {
                #[cfg(unix)]
                {
                    use tokio::signal::unix::{SignalKind, signal};
                    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
                    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
                }
                #[cfg(not(unix))]
                let _ = tokio::signal::ctrl_c().await;
                state.slots.close();
                state.admission.close();
                for query in state.queries.lock().unwrap().values() {
                    query.stop(stream::Stop::Cancelled);
                }
            })
            .await?;
        Ok(())
    });
    drop(gc_stop);
    if let Some(worker) = collector {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("GC worker panicked"))?;
    }
    if let Some(worker) = worker {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("group writer panicked"))?;
    }
    // Disconnected clients may still have admitted work on the blocking pool.
    drop(runtime);
    result
}

async fn compact_inserts(State(s): State<Shared>, req: Request<Body>) -> Result<Response, Error> {
    check_origin(req.headers())?;
    let permit = slot(&s)?;
    let graphs = s.graphs.clone();
    let count = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        graphs.compact_inserts()
    })
    .await
    .map_err(|_| Error::INTERNAL)?
    .map_err(Error::database)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], count.to_string()).into_response())
}

async fn snapshot(State(s): State<Shared>, req: Request<Body>) -> Result<Response, Error> {
    check_origin(req.headers())?;
    let permit = slot(&s)?;
    let graphs = s.graphs.clone();
    let version = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        graphs.checkpoint()
    })
    .await
    .map_err(|_| Error::INTERNAL)?
    .map_err(Error::database)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], version.to_string()).into_response())
}

fn identifier(value: Option<&str>) -> Result<String, Error> {
    let Some(id) = value else {
        return Ok(hex::encode(rand::random::<[u8; 16]>()));
    };
    if id.is_empty()
        || id.len() > 1024
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    {
        return Err(Error::bad("invalid identifier"));
    }
    Ok(id.to_owned())
}

fn check_origin(headers: &axum::http::HeaderMap) -> Result<(), Error> {
    // Reject cross-site HTML form submissions to a local writable service.
    if let Some(origin) = header_value(headers, "origin")? {
        let host = header_value(headers, "host")?.unwrap_or("");
        if origin != format!("http://{host}") && origin != format!("https://{host}") {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "cross-origin updates are disabled",
            ));
        }
    }
    Ok(())
}

fn write_response(
    state: &Server,
    id: &str,
    numbered: bool,
    result: Result<(s3graph::tx::Commit, u32), Error>,
) -> Result<Response, Error> {
    let m = &state.metrics;
    match &result {
        Ok((commit, _)) => {
            m.replays.fetch_add(u64::from(commit.replayed), Relaxed);
        }
        Err(Error(StatusCode::CONFLICT, _)) => {
            m.conflicts.fetch_add(1, Relaxed);
        }
        Err(_) => {
            m.errors.fetch_add(1, Relaxed);
        }
    }
    let mut result = result
        .map(|(c, retries)| {
            (
                StatusCode::NO_CONTENT,
                [
                    (
                        if !numbered && c.version >> 63 != 0 {
                            "x-s3graph-delta-id"
                        } else if !numbered {
                            "x-s3graph-stream-version"
                        } else {
                            "x-s3graph-version"
                        },
                        c.version.to_string(),
                    ),
                    ("x-s3graph-replayed", c.replayed.to_string()),
                    (
                        "x-s3graph-conflicts",
                        (u64::from(c.conflicts) + u64::from(retries)).to_string(),
                    ),
                    ("x-s3graph-retries", retries.to_string()),
                ],
            )
                .into_response()
        })
        .unwrap_or_else(IntoResponse::into_response);
    result
        .headers_mut()
        .insert("idempotency-key", id.parse().map_err(|_| Error::INTERNAL)?);
    if result.status().is_success() && state.db.optimistic_write() {
        result.headers_mut().insert(
            "x-s3graph-durability",
            axum::http::HeaderValue::from_static("os-buffered"),
        );
    }
    Ok(result)
}

fn slot(state: &Server) -> Result<tokio::sync::OwnedSemaphorePermit, Error> {
    state.slots.clone().try_acquire_owned().map_err(|_| {
        state.metrics.rejected.fetch_add(1, Relaxed);
        Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "all operation slots are busy",
        )
    })
}

async fn operation(State(state): State<Shared>, req: Request<Body>) -> Result<Response, Error> {
    let (parts, body) = req.into_parts();
    let (permit, request) = tokio::time::timeout(state.upload_timeout, async {
        let (permit, limit) = state.admission.request(&state, &parts).await?;
        let request = protocol::Request::parse(&parts, body, limit, permit.bytes.clone()).await?;
        Ok::<_, Error>((permit, request))
    })
    .await
    .map_err(|_| Error(StatusCode::REQUEST_TIMEOUT, "request upload timed out"))??;
    match request.kind {
        Kind::Query => {
            let accept = protocol::accept(&parts.headers)?;
            let id = identifier(header_value(&parts.headers, "x-query-id")?)?;
            stream::query(state, request, id, accept, permit.slot).await
        }
        Kind::Update | Kind::NQuads | Kind::Batch => {
            check_origin(&parts.headers)?;
            let id = identifier(header_value(&parts.headers, "idempotency-key")?)?;
            state.metrics.updates.fetch_add(1, Relaxed);
            if let Some(Err(error)) = &request.upload {
                return write_response(&state, &id, !state.graphs.remote(), Err(*error));
            }
            let result = if let Some(sender) = &state.group_sender {
                group::submit(sender, state.clone(), id.clone(), request, permit).await
            } else {
                tokio::task::spawn_blocking({
                    let state = state.clone();
                    let id = id.clone();
                    move || {
                        let _permit = permit;
                        let update = request.update(&id)?;
                        let c = state
                            .graphs
                            .apply(&[update], state.max_update_retries)
                            .pop()
                            .ok_or(Error::INTERNAL)?
                            .map_err(Error::database)?;
                        Ok((c, 0))
                    }
                })
                .await
                .map_err(|_| Error::INTERNAL)?
            };
            write_response(&state, &id, !state.graphs.remote(), result)
        }
    }
}

async fn cancel(State(state): State<Shared>, Path(id): Path<String>) -> StatusCode {
    match state.queries.lock().unwrap().get(&id) {
        Some(query) if query.stop(stream::Stop::Cancelled) => StatusCode::ACCEPTED,
        _ => StatusCode::NOT_FOUND,
    }
}

async fn metrics(State(state): State<Shared>) -> impl IntoResponse {
    use std::fmt::Write;
    let m = &state.metrics;
    let reuse = state.db.reuse_metrics();
    let io = state.db.io();
    let [counts, hits, spills, spill_rows, used, peak] = state.db.memory_metrics();
    let mut text = String::new();
    for (name, value) in [
        (
            "active_operations",
            (state.capacity - state.slots.available_permits()) as u64,
        ),
        ("queued_writes", state.admission.queued() as u64),
        (
            "peak_queued_writes",
            state.admission.peak_waiting.load(Relaxed) as u64,
        ),
        ("write_reserved_bytes", state.admission.held() as u64),
        (
            "peak_write_reserved_bytes",
            state.admission.peak_bytes.load(Relaxed) as u64,
        ),
        ("active_queries", state.queries.lock().unwrap().len() as u64),
        ("group_commit_limit", state.group_limit as u64),
        ("queries_total", m.queries.load(Relaxed)),
        ("updates_total", m.updates.load(Relaxed)),
        ("update_retries_total", m.retries.load(Relaxed)),
        ("update_replays_total", m.replays.load(Relaxed)),
        ("conflict_responses_total", m.conflicts.load(Relaxed)),
        ("errors_total", m.errors.load(Relaxed)),
        ("rejected_total", m.rejected.load(Relaxed)),
        ("cancelled_queries_total", m.cancelled.load(Relaxed)),
        ("query_timeouts_total", m.timeouts.load(Relaxed)),
        ("result_rows_total", m.rows.load(Relaxed)),
        ("result_bytes_total", m.bytes.load(Relaxed)),
        ("metadata_cache_hits_total", io.metadata_hits),
        ("catalog_cache_hits_total", io.catalog_hits),
        (
            "catalog_cache_bytes",
            state.graphs.catalog_cache_bytes() as u64,
        ),
        ("rdf_cache_bytes", state.db.rdf_cache_bytes() as u64),
        ("query_cache_bytes", reuse.query_bytes as u64),
        ("query_cache_hits_total", reuse.query_hits),
        ("dictionary_cache_bytes", reuse.dictionary_bytes as u64),
        ("dictionary_cache_hits_total", reuse.dictionary_hits),
        (
            "shared_prefetch_ready",
            u64::from(state.db.shared_prefetch_ready()),
        ),
        ("indexed_counts_total", counts),
        ("decoded_hits_total", hits),
        ("workspace_spills_total", spills),
        ("workspace_spill_rows_total", spill_rows),
        ("workspace_bytes", used),
        ("workspace_peak_bytes", peak),
        ("rdf_cache_hits_total", io.rdf_cache_hits),
        ("rdf_coalesced_total", io.rdf_coalesced),
        ("rdf_reads_total", io.data_reads),
        ("rdf_read_bytes_total", io.data_read_bytes),
        ("storage_read_bytes_total", io.read_bytes),
        ("storage_put_bytes_total", io.put_bytes),
        ("s3_gets_total", io.gets),
        ("s3_puts_total", io.puts),
        ("s3_deletes_total", io.deletes),
        ("cas_conflicts_total", io.conflicts),
        ("head_puts_total", io.head_puts),
        ("checkpoint_failures_total", io.checkpoint_failures),
        ("deduplicated_bytes_total", io.deduplicated_bytes),
        ("deduplicated_triples_total", io.deduplicated_triples),
    ] {
        writeln!(text, "s3graph_{name} {value}").unwrap();
    }
    state.dashboard.metrics(&mut text);
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        text,
    )
}

#[cfg(test)]
mod read_defaults {
    use super::*;
    use clap::Parser;

    fn parse(extra: &[&str]) -> Options {
        let args = ["s3graph", "serve", "db"]
            .into_iter()
            .chain(extra.iter().copied());
        let super::super::Command::Serve(options) =
            super::super::Cli::try_parse_from(args).unwrap().command
        else {
            unreachable!()
        };
        options
    }

    #[test]
    fn retention_requires_explicit_positive_settings() {
        assert!(parse(&[]).gc_keep.is_none());
        assert_eq!(parse(&["--gc-keep=7"]).gc_interval_secs.get(), 300);
        for bad in [
            &["--gc-keep=0"][..],
            &["--gc-interval-secs=1"],
            &["--gc-keep=1", "--gc-interval-secs=0"],
        ] {
            assert!(
                super::super::Cli::try_parse_from(
                    ["s3graph", "serve", "db"]
                        .into_iter()
                        .chain(bad.iter().copied())
                )
                .is_err()
            );
        }
    }

    #[test]
    fn graph_mvcc_is_the_only_serve_engine() {
        for extra in [&[][..], &["--bucket", "b"], &["--group-commit", "0"]] {
            parse(extra);
        }
        for old in [
            "--independent-inserts",
            "--graph-local-updates",
            "--independent-deletes",
            "--s3-wal",
            "--s3-graph-mvcc",
            "--s3-graph-log",
            "--s3-graph-writers",
            "--s3-head-log-kib",
        ] {
            assert!(
                super::super::Cli::try_parse_from([
                    "s3graph", "serve", "prefix", "--bucket", "b", old
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn write_admission_and_pin_ownership_default_on_and_allow_opt_out() {
        let opts = parse(&[]);
        assert!(opts.pin_owner);
        assert_eq!(
            (opts.read_reserve, opts.write_queue, opts.write_budget_mib),
            (None, 256, 8)
        );
        let opts = parse(&[
            "--pin-owner=false",
            "--read-reserve=0",
            "--write-queue=0",
            "--write-budget-mib=0",
        ]);
        assert!(!opts.pin_owner);
        assert_eq!(
            (opts.read_reserve, opts.write_queue, opts.write_budget_mib),
            (Some(0), 0, 0)
        );
    }

    #[test]
    fn writer_defaults_match_the_library_and_allow_independent_opt_out() {
        let defaults = s3graph::tx::WriteOptions::default();
        assert!(defaults.shared_cache && defaults.selective);
        for args in [&[][..], &["--writer-cache", "--selective-updates"]] {
            let opts = parse(args);
            assert_eq!(opts.writer_cache, defaults.shared_cache);
            assert_eq!(opts.selective_updates, defaults.selective);
        }
        let opts = parse(&["--writer-cache=false"]);
        assert!(!opts.writer_cache && opts.selective_updates);
        let opts = parse(&["--selective-updates=false"]);
        assert!(opts.writer_cache && !opts.selective_updates);
        let opts = parse(&["--writer-cache=false", "--selective-updates=false"]);
        assert!(!opts.writer_cache && !opts.selective_updates);
    }

    #[test]
    fn publication_defaults_match_the_library_and_can_be_disabled() {
        let defaults = s3graph::tx::PublicationOptions::default();
        for args in [
            &[][..],
            &[
                "--put-checksum",
                "--parallel-uploads",
                "--reuse-writer-head",
            ],
        ] {
            let opts = parse(args);
            assert!(opts.reuse_writer_head);
            assert!(!opts.optimistic_write);
            assert_eq!(opts.writer_pin_idle_ms, 5000);
            assert_eq!(
                u128::from(opts.writer_pin_idle_ms),
                defaults.writer_pin_idle.as_millis()
            );
            assert!(opts.put_checksum && opts.parallel_uploads);
        }
        let opts = parse(&["--reuse-writer-head=false"]);
        assert!(!opts.reuse_writer_head && opts.put_checksum && opts.parallel_uploads);
        assert_eq!(opts.writer_pin_idle_ms, 5000);
        let opts = parse(&[
            "--writer-pin-idle-ms=0",
            "--put-checksum=false",
            "--parallel-uploads=false",
        ]);
        assert_eq!(opts.writer_pin_idle_ms, 0);
        assert!(!opts.put_checksum && !opts.parallel_uploads);
    }

    #[tokio::test]
    async fn defaults_and_opt_out_apply_to_accepted_connections() -> anyhow::Result<()> {
        for (options, enabled) in [
            (parse(&[]), true),
            (
                parse(&[
                    "--query-cache-mib=0",
                    "--verify-ibf-once=false",
                    "--fast-json=false",
                    "--tcp-nodelay=false",
                ]),
                false,
            ),
        ] {
            assert_eq!(options.query_cache_mib, if enabled { 64 } else { 0 });
            assert_eq!(options.dictionary_cache_mib, 0);
            assert_eq!(options.verify_ibf_once, enabled);
            assert_eq!(options.fast_json, enabled);
            assert_eq!(options.tcp_nodelay, enabled);
            let tcp = TcpListener::bind("127.0.0.1:0").await?;
            let addr = tcp.local_addr()?;
            let mut listener = http_listener(tcp, options.tcp_nodelay);
            let _client = tokio::net::TcpStream::connect(addr).await?;
            let (socket, _) = listener.accept().await;
            assert_eq!(socket.nodelay()?, enabled);
        }
        Ok(())
    }
}
