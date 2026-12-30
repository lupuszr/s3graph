//! Native benchmark driver. All stores and listeners are disposable and local.
use anyhow::{Context, Result, anyhow, bail, ensure};
use bytes::Bytes;
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
mod answer;
mod compare;
mod embedded;
mod fixtures;
mod http;
mod ibf;
mod jurij;
mod measure;
mod reports;
mod store;
mod suite;
mod suites;
mod transitions;

fn sha(input: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(input))
}
fn checksum(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(
        &mut File::open(path).with_context(|| path.display().to_string())?,
        &mut hash,
    )?;
    Ok(hex::encode(hash.finalize()))
}
fn json_file(path: &Path) -> Result<Value> {
    Ok(serde_json::from_reader(
        File::open(path).with_context(|| path.display().to_string())?,
    )?)
}
fn bin(name: &str) -> Result<PathBuf> {
    Ok(env::current_exe()?.with_file_name(name))
}
fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned()
}
fn create(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create new file {}", path.display()))
}
fn emit(out: &mut File, record: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, record)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Run paired HTTP, transaction and storage regression checks.
    Suite(suite::Options),
    /// Run one or more suites on a single disposable RustFS. Separate option groups with --.
    RustfsJob {
        #[arg(last = true, required = true)]
        suites: Vec<std::ffi::OsString>,
    },
    /// Compare in-process transition policies and a local Bekko model on disposable RustFS.
    Transitions(transitions::Options),
    /// Compare plain SELECT and ASK queries with and without interleaved section filters on RustFS.
    Ibf(ibf::Comparison),
    /// Compare named-graph HTTP reads on two release builds and fail on regressions.
    Jurij(jurij::Options),
    /// Run a verified HTTP suite in new, isolated stores.
    Run(Run),
    /// Rebuild the pinned UBA ground graph and/or verify the independent oracle.
    Fixture(fixtures::Fixture),
    /// Write a checked DKG request and its N-Triples source for insert-audit.
    Request {
        dkg: PathBuf,
        output: PathBuf,
        #[arg(long, default_value="large",value_parser=["base","single","large"])]
        case: String,
    },
    /// Run the standalone query, compaction and update workers.
    Embedded(embedded::Matrix),
    /// Check a complete planner matrix and compare matched trials.
    Compare(compare::Comparison),
    /// Check the answer multisets and summarize JSONL samples.
    Report {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Also write a standalone HTML table to a new file.
        #[arg(long)]
        html: Option<PathBuf>,
    },
    /// Replay anonymous range traces through a byte-bounded LRU.
    Ranges {
        input: PathBuf,
        #[arg(long, value_delimiter = ',', default_value = "0,1,4,8,16,32,64")]
        mib: Vec<u64>,
    },
    #[command(hide = true)]
    Bucket { action: String },
}
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Engine {
    Disk,
    Rustfs,
    Oxigraph,
    OxigraphSerial,
    Blazegraph,
}
impl Engine {
    fn sg(self) -> bool {
        matches!(self, Self::Disk | Self::Rustfs)
    }
}
#[derive(Args)]
struct Run {
    #[arg(value_enum)]
    suite: suites::Suite,
    /// A new JSONL file. Each run records answers as digests, never RDF values.
    output: PathBuf,
    #[arg(long, value_delimiter = ',', default_value = "disk")]
    engines: Vec<Engine>,
    #[arg(long,default_value="1",value_parser=clap::value_parser!(u32).range(1..))]
    rounds: u32,
    #[arg(long,default_value="1",value_delimiter=',',value_parser=clap::value_parser!(u8).range(1..=16))]
    clients: Vec<u8>,
    #[arg(long, default_value = "8", value_delimiter = ',')]
    groups: Vec<u16>,
    #[arg(long)]
    rustfs: Option<PathBuf>,
    #[arg(long)]
    jar: Option<PathBuf>,
    #[arg(long)]
    s3graph: Option<PathBuf>,
    #[arg(long)]
    inputs: Option<PathBuf>,
    #[arg(long)]
    lubm: Option<PathBuf>,
    #[arg(long)]
    dkg: Option<PathBuf>,
    #[arg(
        long,
        default_value = "base,single,split,replicas,large",
        value_delimiter = ','
    )]
    cases: Vec<String>,
    #[arg(long, default_value = "default", value_delimiter = ',')]
    profiles: Vec<String>,
    /// Additional s3graph serve options for a paired experiment.
    #[arg(long, allow_hyphen_values = true)]
    server_arg: Vec<String>,
    #[arg(long)]
    idle: bool,
    #[arg(long)]
    optimize: bool,
    #[arg(long)]
    trace: bool,
    /// Force an agents scan using COUNT(?s), including at one client.
    #[arg(long)]
    scan: bool,
    #[arg(long, default_value = "3")]
    warm: u32,
    #[arg(long,default_value="136",value_parser=clap::value_parser!(u32).range(1..))]
    operations: u32,
}
fn main() -> Result<()> {
    match Cli::parse().command {
        Action::Suite(opts) => suite::run(vec![opts], false),
        Action::RustfsJob { suites } => suite::run(suite::rustfs_suites(&suites)?, true),
        Action::Ibf(opts) => ibf::run(opts),
        Action::Jurij(opts) => jurij::run(opts),
        Action::Transitions(opts) => transitions::run(opts),
        Action::Run(opts) => suites::run(opts),
        Action::Report { files, html } => reports::report(&files, html.as_deref()),
        Action::Ranges { input, mib } => reports::ranges(&input, &mib),
        Action::Fixture(opts) => fixtures::prepare(opts),
        Action::Request { dkg, output, case } => {
            let body = fixtures::scale(&dkg, &case)?;
            let start = body
                .iter()
                .position(|b| *b == b'\n')
                .context("missing graph")?
                + 1;
            fs::create_dir(&output)?;
            create(&output.join(format!("{case}.ru")))?.write_all(&body)?;
            create(&output.join(format!("{case}.nt")))?.write_all(&body[start..body.len() - 3])?;
            Ok(())
        }
        Action::Embedded(opts) => embedded::run(opts),
        Action::Compare(opts) => compare::run(opts),
        Action::Bucket { action } => store::bucket(&action),
    }
}
