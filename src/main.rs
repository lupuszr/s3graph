use anyhow::Result;
use clap::{Parser, Subcommand};
use s3graph::{
    prepare,
    writer::{self, BuildOptions},
};
use std::path::PathBuf;
#[derive(Parser)]
#[command(version, about = "Build and query immutable RDF segments")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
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
        /// Add exact predicate postings to the catalog.
        #[arg(long,value_enum,default_value_t=s3graph::predicates::PredicateMode::default())]
        predicate_index: s3graph::predicates::PredicateMode,
        #[arg(required = true)]
        inputs: Vec<String>,
        #[command(flatten)]
        options: BuildOptions,
    },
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
            cache_mib,
            max_gap_bytes,
            max_range_bytes,
        } => {
            let mut rd = source.open()?;
            rd.set_cache_mib(cache_mib)?;
            rd.policy.union = union;
            rd.policy.max_gap_bytes = max_gap_bytes;
            rd.policy.max_range_bytes = max_range_bytes;
            let a = rd.query(&std::fs::read_to_string(query)?)?;
            println!("{}", serde_json::to_string(&a)?);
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
