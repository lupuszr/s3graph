#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/frames.rs"]
mod frames;
#[path = "support/legacy.rs"]
mod legacy;
#[path = "support/minio.rs"]
mod minio;
#[path = "support/pair.rs"]
mod pair;
#[path = "support/predicates.rs"]
mod predicates;
#[path = "support/prefixes.rs"]
mod prefixes;
#[path = "support/real.rs"]
mod real;
#[path = "support/report.rs"]
mod report;
#[path = "support/verify.rs"]
mod verify;
use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use s3graph::writer::BuildOptions;
use std::{path::PathBuf, time::Instant};
#[derive(Parser)]
#[command(version, about = "Build and query immutable RDF segments")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Legacy {
        old: PathBuf,
        new: PathBuf,
    },
    Report {
        dir: PathBuf,
    },
    Verify {
        dir: PathBuf,
        prepared: PathBuf,
        #[arg(long)]
        pins: Option<PathBuf>,
    },
    Small {
        prepared: PathBuf,
    },
    Pair(pair::Pair),
    FrameTrace {
        base: PathBuf,
        query: PathBuf,
        #[arg(long, default_value_t = s3graph::reader::DEFAULT_CACHE_MIB)]
        cache_mib: usize,
    },
    FrameBuild {
        source: PathBuf,
        out: PathBuf,
    },
    PredicateBuild {
        #[arg(long)]
        joins: bool,
        source: PathBuf,
        out: PathBuf,
    },
    PredicateStorage {
        #[arg(long)]
        joins: bool,
        base: PathBuf,
    },
    Prefixes {
        dir: PathBuf,
        map: String,
    },
    Criterion {
        dir: PathBuf,
    },
    Stage {
        dir: PathBuf,
    },
    Cleanup {
        dir: PathBuf,
    },
    Synthetic {
        n: usize,
        out: PathBuf,
        #[command(flatten)]
        options: BuildOptions,
    },
    /// Validate and externally sort the three pinned documents.
    Prepare {
        inputs: PathBuf,
        out: PathBuf,
    },
    /// Write the three prepared graphs.
    Real {
        src: PathBuf,
        out: PathBuf,
        #[command(flatten)]
        options: BuildOptions,
    },
}
fn main() -> Result<()> {
    if std::env::args()
        .skip(1)
        .all(|x| matches!(x.as_str(), "--bench" | "--test" | "--quiet"))
    {
        if std::env::args().any(|s| s == "--bench") {
            codecs();
        }
        return Ok(());
    }
    let start = Instant::now();
    let sizes = match Cli::parse_from(std::env::args().filter(|s| s != "--bench")).command {
        Command::Verify {
            dir,
            prepared,
            pins,
        } => return verify::verify(&dir, &prepared, pins.as_deref()),
        Command::Small { prepared } => return verify::small(&prepared),
        Command::Report { dir } => return report::report(&dir),
        Command::Legacy { old, new } => return legacy::compare(&old, &new),
        Command::Pair(args) => return pair::run(args),
        Command::FrameTrace {
            base,
            query,
            cache_mib,
        } => return frames::trace(&base, &query, cache_mib),
        Command::FrameBuild { source, out } => return frames::build(&source, &out),
        Command::PredicateBuild { source, out, joins } => {
            return predicates::build(&source, &out, joins);
        }
        Command::PredicateStorage { base, joins } => return predicates::storage(&base, joins),
        Command::Prefixes { dir, map } => return prefixes::run(&dir, &map),
        Command::Criterion { dir } => return micro(&dir),
        Command::Stage { dir } => return minio::stage(&dir, false),
        Command::Cleanup { dir } => return minio::stage(&dir, true),
        Command::Synthetic { n, out, options } => fixture::generate(n, &out, options.resolve()?)?,
        Command::Prepare { inputs, out } => return real::reference(&inputs, &out),
        Command::Real { src, out, options } => real::real(&src, &out, options.resolve()?)?,
    };
    let peak = crate::rss();
    println!(
        "{}",
        serde_json::json!({"sizes":sizes,"seconds":start.elapsed().as_secs_f64(),"peak_bytes":peak})
    );
    ensure!(peak <= 256 << 20, "build peak above 256 MiB");
    Ok(())
}

fn micro(dir: &std::path::Path) -> Result<()> {
    use criterion::Criterion;
    use s3graph::{
        reader::{Policy, Reader},
        store::Local,
    };
    let mut c = Criterion::default()
        .sample_size(20)
        .warm_up_time(std::time::Duration::from_secs(1))
        .measurement_time(std::time::Duration::from_secs(2));
    let anchor = serde_json::from_slice(&std::fs::read(dir.join("pin.json"))?)?;
    for copy in [false, true] {
        let mut rd = Reader::open(
            Box::new(Local(dir.into())),
            &anchor,
            Policy {
                copy,
                ..Default::default()
            },
        )?;
        let expected = rd.query(pair::REAL_QUERY)?;
        c.bench_function(if copy { "warm-copy" } else { "warm-borrow" }, |b| {
            b.iter(|| {
                rd.replay();
                std::hint::black_box(rd.query(pair::REAL_QUERY).unwrap())
            })
        });
        rd.replay();
        ensure!(expected == rd.query(pair::REAL_QUERY)?);
    }
    c.final_summary();
    Ok(())
}

pub fn rss() -> u64 {
    // SAFETY: getrusage initializes this POD value on success.
    unsafe {
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()), 0);
        let n = r.assume_init().ru_maxrss as u64;
        if cfg!(target_os = "macos") {
            n
        } else {
            n * 1024
        }
    }
}

fn codecs() {
    use criterion::{Criterion, Throughput};
    use s3graph::{
        format::{Codec, ROWS},
        pack,
    };
    use std::hint::black_box;
    let mut c = Criterion::default().sample_size(20);
    let mut group = c.benchmark_group("index");
    group.throughput(Throughput::Elements(ROWS as u64));
    let rows: Vec<_> = (0..ROWS as u32)
        .map(|i| [i, 17 + i % 11, i / 1000])
        .collect();
    let encoded = pack::encode(&rows, Codec::AdaptiveV1);
    group.bench_function("adaptive-encode", |b| {
        b.iter(|| pack::encode(black_box(&rows), Codec::AdaptiveV1))
    });
    group.bench_function("adaptive-decode", |b| {
        b.iter(|| pack::decode(black_box(&encoded.data), 12 * ROWS, Codec::AdaptiveV1).unwrap())
    });
    group.finish();
    c.final_summary();
}
