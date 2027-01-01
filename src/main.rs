mod server;

use anyhow::Result;
use clap::{Parser, Subcommand};
use s3graph::{
    prepare,
    writer::{self, BuildOptions},
};
use std::{
    io::{self, BufWriter, Write},
    path::PathBuf,
};
#[derive(Parser)]
#[command(
    name = "s3graph",
    version,
    about = "Build and query immutable RDF segments"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(clap::ValueEnum, Clone, Copy)]
enum Strategy {
    /// Disable the four read strategies while retaining the selected planner.
    None,
    Partitions,
    Aggregates,
    #[cfg(feature = "lateral")]
    Joins,
    /// Include cost planning and price physical reads for anchored joins.
    #[cfg(feature = "lateral")]
    IoJoins,
}

fn strategies(selected: &[Strategy]) -> Result<s3graph::reader::ReadOptimizations> {
    use s3graph::reader::ReadOptimizations;
    if selected.is_empty() {
        return Ok(ReadOptimizations::default());
    }
    let mut result = ReadOptimizations::NONE;
    for strategy in selected {
        match strategy {
            Strategy::None => anyhow::ensure!(selected.len() == 1, "use --optimize none alone"),
            Strategy::Partitions => result.partition_probes = true,
            Strategy::Aggregates => result.index_aggregates = true,
            #[cfg(feature = "lateral")]
            Strategy::Joins => result.cost_joins = true,
            #[cfg(feature = "lateral")]
            Strategy::IoJoins => result.io_joins = true,
        }
    }
    Ok(result)
}

#[derive(Subcommand)]
enum Command {
    /// Serve SPARQL Query and Update over HTTP without authentication.
    Serve(server::Options),
    /// Work with a versioned database on disk or under a dedicated S3 prefix.
    Tx {
        /// Local database directory, or the object key prefix with --bucket.
        database: String,
        #[arg(long)]
        bucket: Option<String>,
        #[command(flatten)]
        models: Models,
        #[command(subcommand)]
        op: TransactionCommand,
    },
    /// Build a paged interleaved Bloom index alongside a local snapshot.
    ReindexIbf {
        source: PathBuf,
        out: PathBuf,
        /// Target physical rows per hash partition per role.
        #[arg(long, default_value_t = 400_000)]
        rows_per_partition: u64,
    },
    /// Concatenate immutable segments into a fresh snapshot without re-encoding.
    Compact {
        source: PathBuf,
        out: PathBuf,
        /// Target object length in bytes. Larger segments stand alone.
        #[arg(long, default_value_t = 8 << 20)]
        object_bytes: u64,
    },
    /// Read catalog and directory ranges and report inclusive byte offsets.
    Inspect {
        #[command(flatten)]
        source: Input,
        #[arg(long, default_value_t = 0)]
        segment: usize,
    },
    /// Execute a SPARQL query file.
    Query {
        #[command(flatten)]
        source: Input,
        query: PathBuf,
        #[arg(long)]
        union: bool,
        /// Choose a planner for basic SELECT graph patterns.
        #[arg(long, value_enum, default_value_t)]
        planner: s3graph::planner::Planner,
        /// Enable only these comma-separated read strategies. Defaults to all. Use none to disable.
        #[arg(long, value_enum, value_delimiter = ',')]
        optimize: Vec<Strategy>,
        /// Limit retained page buffers in MiB. Memory is allocated on demand.
        #[arg(long, default_value_t = s3graph::reader::DEFAULT_CACHE_MIB)]
        cache_mib: usize,
        /// Maximum intervening bytes per gap in a grouped read.
        #[arg(long, default_value_t = s3graph::reader::DEFAULT_GAP)]
        max_gap_bytes: u64,
        /// Maximum grouped request length. Zero disables merging.
        #[arg(long, default_value_t = s3graph::reader::DEFAULT_RANGE, value_parser=clap::value_parser!(u64).range(..=s3graph::reader::PREFETCH_BYTES))]
        max_range_bytes: u64,
    },

    /// Import one or more default or named documents (IRI=path).
    Build {
        out: PathBuf,
        /// Choose how the catalog indexes predicates.
        #[arg(long,value_enum,default_value_t=s3graph::predicates::PredicateMode::default())]
        predicate_index: s3graph::predicates::PredicateMode,
        #[arg(required = true)]
        inputs: Vec<String>,
        #[command(flatten)]
        options: BuildOptions,
    },
}
#[derive(Subcommand)]
enum TransactionCommand {
    /// Build and search RDF triple projections.
    Projection {
        #[command(subcommand)]
        action: ProjectionAction,
    },
    /// Commit a SPARQL Update file. Reuse the same ID for an uncertain retry.
    Update {
        #[arg(long)]
        id: String,
        file: PathBuf,
        /// Local only. Skip commit fsync. A system crash can lose or corrupt the database.
        #[arg(long)]
        optimistic_write: bool,
        /// Set a per-request INSERT overlap filter budget.
        #[arg(long)]
        insert_filter_mib: Option<u32>,
    },
    /// Read a consistent snapshot. Omit --version for the current version.
    Query {
        file: PathBuf,
        #[arg(long)]
        version: Option<u64>,
        /// RFC 3339 instant, for example 2026-01-21T12:00:00Z.
        #[arg(long, conflicts_with = "version")]
        at: Option<String>,
        #[arg(long)]
        union: bool,
        /// Choose a planner for basic SELECT graph patterns.
        #[arg(long, value_enum, default_value_t)]
        planner: s3graph::planner::Planner,
        /// Enable only these comma-separated read strategies. Defaults to all. Use none to disable.
        #[arg(long, value_enum, value_delimiter = ',')]
        optimize: Vec<Strategy>,
    },
    /// Show the version, graph names and number of immutable segments.
    Status {
        #[arg(long)]
        version: Option<u64>,
        /// RFC 3339 instant, for example 2026-01-21T12:00:00Z.
        #[arg(long, conflicts_with = "version")]
        at: Option<String>,
    },
    /// Compare two retained versions. Output includes empty graph changes.
    Diff { from: u64, to: u64 },
    /// Publish a retained snapshot as a new commit, keeping later history.
    Restore {
        #[arg(long)]
        id: String,
        version: u64,
    },
    /// Copy a legacy local snapshot into a new database.
    Import {
        #[arg(long)]
        id: String,
        source: PathBuf,
    },
    /// Merge a fragmented graph or repack active catalog pages. Zero disables a pass.
    Maintain {
        #[arg(long)]
        id: String,
        #[arg(long, default_value_t = 8)]
        small_segments: u32,
        #[arg(long, default_value_t = 4)]
        catalog_packs: u32,
    },
    /// Pack loose RDF segments across graphs. Existing packs stay immutable.
    Pack {
        #[arg(long)]
        id: String,
        #[arg(long,default_value_t = s3graph::tx::DEFAULT_OBJECT_BYTES)]
        object_bytes: u32,
    },
    /// Rewrite visible triples into fresh segments.
    Compact {
        #[arg(long)]
        id: String,
        /// Only rewrite this graph IRI. An empty argument selects the default graph.
        #[arg(long)]
        graph: Option<String>,
    },
    /// Retain the current set of immutable graph versions and return a bookmark.
    Snapshot,
    /// Conditionally abort a stranded cross-graph fence. Stop its coordinator first.
    Recover,
    /// Start a new graph store from a plain HEAD after copying immutable dependencies.
    Seed { head: PathBuf },
    /// Upgrade the storage protocol once. Stop every client before running this command.
    EnableOnlineGc,
    /// Reclaim unreachable objects without expiring numbered snapshots.
    ReclaimOnline,
    /// Expire older numbered bookmarks and optionally reclaim storage.
    Gc {
        #[arg(long)]
        keep: u64,
        /// Also reclaim unreachable graph storage. Stop ALL other clients first, including readers.
        #[arg(long)]
        reclaim_offline: bool,
        /// Also reclaim objects using registered graph readers and writers.
        #[arg(long, conflicts_with = "reclaim_offline")]
        reclaim_online: bool,
    },
    /// List persistent S3 reader/writer pins.
    Pins,
    /// Offline recovery only. Releasing a live pin can destroy a snapshot.
    ReleaseAbandonedPin {
        name: String,
        #[arg(long, required = true)]
        owner_stopped: bool,
    },
}
#[derive(clap::Args)]
struct Models {
    /// Trusted local embedding executable. Repeat for multiple revisions.
    #[arg(long)]
    embedder: Vec<PathBuf>,
    /// JSON file of precomputed vectors. Repeat for multiple revisions.
    #[arg(long)]
    vectors: Vec<PathBuf>,
}
impl Models {
    fn configure(self, mut db: s3graph::tx::Database) -> Result<s3graph::tx::Database> {
        use s3graph::tx::projection::{LocalModel, Vectors};
        for path in self.embedder {
            db = db.with_embedder(LocalModel::open(path)?)?;
        }
        for path in self.vectors {
            db = db.with_embedder(Vectors::load(path)?)?;
        }
        Ok(db)
    }
}
#[derive(Subcommand)]
enum ProjectionAction {
    /// Preview deterministic input text and evidence without running a model.
    Contexts {
        #[arg(long)]
        graph: String,
        #[arg(long)]
        ontology: String,
        #[arg(long)]
        ontology_version: u64,
        #[arg(long)]
        version: Option<u64>,
    },
    /// Create or replace a named projection in one transaction.
    Create {
        name: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        graph: String,
        #[arg(long)]
        ontology: String,
        #[arg(long)]
        ontology_version: u64,
        #[arg(long)]
        model: String,
        #[arg(long, value_enum, default_value = "f32")]
        encoding: s3graph::tx::projection::VectorEncoding,
    },
    /// Preview model inputs for the ontology index.
    Concepts {
        name: String,
        #[arg(long)]
        version: Option<u64>,
    },
    /// Preview the second query input for masked search (null when unnecessary).
    Mask {
        name: String,
        question: String,
        #[arg(long)]
        version: Option<u64>,
    },
    /// Enable automatic entity linking and ontology-aware search on a projection.
    Ground {
        name: String,
        #[arg(long)]
        id: String,
    },
    /// Convert a current f32 projection without re-embedding.
    Quantize {
        name: String,
        #[arg(long)]
        id: String,
    },
    List {
        #[arg(long)]
        version: Option<u64>,
    },
    Search {
        name: String,
        question: String,
        #[arg(long)]
        version: Option<u64>,
        #[arg(long, default_value_t = 5)]
        top_k: usize,
        #[arg(long, value_enum, default_value = "configured")]
        candidates: s3graph::tx::projection::Candidates,
        /// Transform the full question for embedding, preserving RDF lookup text.
        #[arg(long, value_enum, default_value_t = s3graph::tx::projection::QueryNormalization::None)]
        normalization: s3graph::tx::projection::QueryNormalization,
    },
    Drop {
        name: String,
        #[arg(long)]
        id: String,
    },
}
impl ProjectionAction {
    fn execute(self, db: &s3graph::tx::GraphDatabase) -> Result<serde_json::Value> {
        use serde_json::json;
        Ok(match self {
            Self::Contexts {
                graph,
                ontology,
                ontology_version,
                version,
            } => json!(db.read(version)?.triple_contexts(
                &graph,
                &db.read(Some(ontology_version))?,
                &ontology
            )?),
            Self::Create {
                name,
                id,
                graph,
                ontology,
                ontology_version,
                model,
                encoding,
            } => {
                json!(db.put_projection_with_encoding(
                    &id,
                    s3graph::tx::projection::ProjectionSpec {
                        name: &name,
                        graph: &graph,
                        ontology: &ontology,
                        ontology_version,
                        model: &model
                    },
                    encoding
                )?)
            }
            Self::Concepts { name, version } => {
                json!(db.read(version)?.projection_concepts(&name)?)
            }
            Self::Mask {
                name,
                question,
                version,
            } => json!(db.read(version)?.masked_question(&name, &question)?),
            Self::Ground { name, id } => json!(db.ground_projection(&id, &name)?),
            Self::Quantize { name, id } => json!(db.quantize_projection(&id, &name)?),
            Self::List { version } => json!(db.read(version)?.projections()?),
            Self::Search {
                name,
                question,
                version,
                top_k,
                candidates,
                normalization,
            } => json!(db.read(version)?.search_with_normalization(
                &name,
                &question,
                top_k,
                candidates,
                normalization
            )?),
            Self::Drop { name, id } => json!(db.drop_projection(&id, &name)?),
        })
    }
}
fn open_database(database: String, bucket: Option<String>) -> Result<s3graph::tx::Database> {
    use s3graph::{s3::S3, tx::Database};
    if let Some(bucket) = bucket {
        Database::s3(S3::from_env(bucket, database)?)
    } else {
        Database::local(&database)
    }
}
fn parse_timestamp(text: &str) -> Result<u64> {
    Ok(chrono::DateTime::parse_from_rfc3339(text)?
        .timestamp_micros()
        .try_into()?)
}
fn timestamp(t: Option<u64>) -> Option<String> {
    t.and_then(|n| chrono::DateTime::from_timestamp_micros(n.try_into().ok()?))
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
}
fn transact(
    database: String,
    bucket: Option<String>,
    models: Models,
    op: TransactionCommand,
) -> Result<()> {
    use serde_json::json;
    let optimistic = matches!(
        &op,
        TransactionCommand::Update {
            optimistic_write: true,
            ..
        }
    );
    anyhow::ensure!(
        !optimistic || bucket.is_none(),
        "--optimistic-write requires a local database"
    );
    let db =
        models.configure(open_database(database, bucket)?.with_optimistic_write(optimistic)?)?;
    let filter = match &op {
        TransactionCommand::Update {
            insert_filter_mib: Some(n),
            ..
        } => Some(usize::try_from(u64::from(*n) << 20)?),
        _ => None,
    };
    let db = match &op {
        TransactionCommand::Seed { head } => {
            anyhow::ensure!(
                std::fs::metadata(head)?.len() == 96,
                "expected a 96-byte plain HEAD"
            );
            db.into_graph_tombstones(Some(&std::fs::read(head)?))?
        }
        _ => db.into_graph_store()?,
    }
    .with_insert_filter(filter);
    let open = |version, at: Option<String>| -> Result<s3graph::tx::Snapshot> {
        if let Some(time) = at {
            return db.read_at(parse_timestamp(&time)?);
        }
        db.read(version)
    };
    if matches!(op, TransactionCommand::EnableOnlineGc) {
        let db = db.enable_online_gc()?;
        println!("{}", json!({"online_gc":db.online_gc_enabled()}));
        return Ok(());
    }
    let result = match op {
        TransactionCommand::EnableOnlineGc => unreachable!(),
        TransactionCommand::ReclaimOnline => json!({"deleted": db.reclaim_online()?}),
        TransactionCommand::Projection { action } => action.execute(&db)?,
        TransactionCommand::Diff { from, to } => json!(db.diff(from, Some(to))?),
        TransactionCommand::Restore { id, version } => json!(db.restore(&id, version, None)?),
        TransactionCommand::Update { id, file, .. } => {
            let text = std::fs::read_to_string(file)?;
            json!(db.update_recorded(
                s3graph::tx::GroupUpdate::Sparql {
                    id: &id,
                    text: &text
                },
                16
            )?)
        }
        TransactionCommand::Query {
            file,
            version,
            at,
            union,
            planner,
            optimize,
        } => {
            let text = std::fs::read_to_string(file)?;
            let mut prepared = db.query(
                version,
                at.as_deref().map(parse_timestamp).transpose()?,
                &text,
                union,
            )?;
            prepared.set_planner(planner)?;
            prepared.set_optimizations(strategies(&optimize)?);
            let stream = prepared.execute_stream()?;
            let mut out = BufWriter::new(io::stdout().lock());
            write!(out, "{{\"version\":{},\"timestamp\":", prepared.version)?;
            serde_json::to_writer(&mut out, &timestamp(prepared.timestamp_micros))?;
            out.write_all(br#","answer":"#)?;
            stream.write_json(&mut out)?;
            out.write_all(br#","metrics":"#)?;
            serde_json::to_writer(&mut out, &prepared.metrics())?;
            writeln!(out, "}}")?;
            out.flush()?;
            drop(prepared);
            eprintln!("{}", serde_json::to_string(&db.database().take_io())?);
            return Ok(());
        }
        TransactionCommand::Status { version, at } => {
            let snapshot = open(version, at)?;
            let catalog = &snapshot.reader.catalog;
            json!({"version":snapshot.version,"timestamp":timestamp(snapshot.timestamp_micros),"graphs":catalog.graph_names().collect::<Vec<_>>(),"segments":catalog.segment_count(),"objects":catalog.object_count()})
        }
        TransactionCommand::Import { id, source } => json!(db.import(&id, &source)?),
        TransactionCommand::Maintain {
            id,
            small_segments,
            catalog_packs,
        } => json!(db.maintain(
            &id,
            s3graph::tx::Maintenance {
                small_segments,
                catalog_packs
            }
        )?),
        TransactionCommand::Pack { id, object_bytes } => json!(db.pack(&id, object_bytes)?),
        TransactionCommand::Compact { id, graph } => json!(db.compact(&id, graph.as_deref())?),
        TransactionCommand::Recover => json!({"recovered":db.recover()?}),
        TransactionCommand::Snapshot | TransactionCommand::Seed { .. } => {
            json!({"version":db.checkpoint()?})
        }
        TransactionCommand::Gc {
            keep,
            reclaim_offline,
            reclaim_online,
        } => {
            anyhow::ensure!(
                !reclaim_online || db.online_gc_enabled(),
                "run enable-online-gc offline before online reclamation"
            );
            anyhow::ensure!(
                !reclaim_offline || !db.online_gc_enabled(),
                "use --reclaim-online on an upgraded store"
            );
            let mut report = db.gc(keep)?;
            if reclaim_offline {
                report.deleted += db.reclaim_offline()?;
            } else if reclaim_online {
                report.deleted += db.reclaim_online()?;
            }
            json!(report)
        }
        TransactionCommand::Pins => json!(db.database().pins()?),
        TransactionCommand::ReleaseAbandonedPin {
            name,
            owner_stopped,
        } => {
            anyhow::ensure!(owner_stopped);
            db.database().release_abandoned_pin(&name)?;
            json!({"released":name})
        }
    };
    println!("{result}");
    eprintln!("{}", serde_json::to_string(&db.database().take_io())?);
    Ok(())
}
#[derive(clap::Args)]
struct Input {
    /// Snapshot directory, or original .bin when --pins is supplied.
    path: PathBuf,
    #[arg(long)]
    pins: Option<PathBuf>,
    #[arg(long, default_value = "prefix-front-zstd")]
    variant: String,
    #[arg(long, conflicts_with = "pins")]
    bucket: Option<String>,
    #[arg(long, requires = "bucket")]
    prefix: Option<String>,
}
impl Input {
    fn open(self) -> Result<s3graph::reader::Reader> {
        use s3graph::{
            reader::Reader,
            s3::S3,
            store::{Local, Store},
        };
        if let Some(pins) = self.pins {
            return s3graph::inspect::original(&self.path, &pins, &self.variant);
        }
        let anchor = serde_json::from_slice(&std::fs::read(self.path.join("pin.json"))?)?;
        let src: Box<dyn Store> = if let Some(b) = self.bucket {
            Box::new(S3::from_env(b, self.prefix.unwrap_or_default())?)
        } else {
            Box::new(Local(self.path))
        };
        Reader::open(src, &anchor, Default::default())
    }
}
fn main() -> Result<()> {
    let sizes = match Cli::parse().command {
        Command::Serve(args) => return server::run(args),
        Command::Tx {
            database,
            bucket,
            models,
            op,
        } => return transact(database, bucket, models, op),
        Command::ReindexIbf {
            source,
            out,
            rows_per_partition,
        } => {
            let bytes = s3graph::reader::persistent::reindex_with_target(
                &source,
                &out,
                rows_per_partition,
            )?;
            println!("{}", serde_json::json!({"ibf_bytes":bytes}));
            return Ok(());
        }
        Command::Compact {
            source,
            out,
            object_bytes,
        } => {
            let summary = s3graph::compact::compact(&source, &out, object_bytes)?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            return Ok(());
        }
        Command::Inspect { source, segment } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&s3graph::inspect::inspect(
                    &source.open()?,
                    segment
                )?)?
            );
            return Ok(());
        }
        Command::Query {
            source,
            query,
            union,
            planner,
            optimize,
            cache_mib,
            max_gap_bytes,
            max_range_bytes,
        } => {
            let mut rd = source.open()?;
            rd.set_planner(planner)?;
            rd.set_optimizations(strategies(&optimize)?);
            rd.set_cache_mib(cache_mib)?;
            rd.policy.union = union;
            rd.policy.max_gap_bytes = max_gap_bytes;
            rd.policy.max_range_bytes = max_range_bytes;
            let stream = rd.query_stream(&std::fs::read_to_string(query)?)?;
            let mut out = BufWriter::new(io::stdout().lock());
            stream.write_json(&mut out)?;
            writeln!(out)?;
            out.flush()?;
            eprintln!("{}", serde_json::to_string(&rd.metrics())?);
            return Ok(());
        }
        Command::Build {
            out,
            predicate_index,
            inputs,
            options,
        } => {
            let options = options.resolve()?;
            let tmp = tempfile::tempdir()?;
            let mut dirs = vec![];
            for (i, input) in inputs.iter().enumerate() {
                let (g, p) = input.split_once('=').unwrap_or(("", input));
                let dir = tmp.path().join(i.to_string());
                prepare::prepare(p.as_ref(), &dir, &format!("d{i}"))?;
                dirs.push((dir, g));
            }
            writer::from_prepared_with_index(
                dirs.iter().map(|(dir, g)| (dir.as_path(), *g)),
                &out,
                options,
                predicate_index,
            )?
        }
    };
    println!("{}", serde_json::to_string_pretty(&sizes)?);
    Ok(())
}

#[cfg(test)]
mod strategy_tests {
    use super::*;
    use s3graph::reader::ReadOptimizations;

    #[test]
    fn read_strategy_selection_is_an_allowlist() -> Result<()> {
        assert_eq!(strategies(&[])?, ReadOptimizations::ALL);
        assert_eq!(strategies(&[Strategy::None])?, ReadOptimizations::NONE);
        assert_eq!(
            strategies(&[Strategy::Aggregates])?,
            ReadOptimizations {
                index_aggregates: true,
                ..ReadOptimizations::NONE
            }
        );
        assert!(strategies(&[Strategy::Partitions, Strategy::None]).is_err());
        Ok(())
    }
}
