//! Run a supplied query sequence on one reader.
#[cfg(feature = "trace")]
mod manual;
use anyhow::{Result, bail, ensure};
use s3graph::{
    planner::Planner,
    query::{Answer, QueryStream},
    reader::Reader,
    s3::S3,
    store::{Local, Store},
};
use std::{env, fs, io, time::Instant};

// Run the real compact bindings path with S3 costs but no network.
// The traced RDF-term adapter has different deduplication and I/O costs.
struct Simulated(Local);
impl Store for Simulated {
    fn remote(&self) -> bool {
        true
    }
    fn get(&self, name: &str, offset: u64, n: usize, total: u64) -> Result<bytes::Bytes> {
        self.0.get(name, offset, n, total)
    }
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1).peekable();
    let static_plan = args.next_if(|arg| arg == "--static").is_some();
    let mode = if args.next_if(|a| a == "--planner").is_some() {
        ensure!(!static_plan, "cannot combine --static and --planner");
        match args.next().as_deref() {
            Some("legacy") => Planner::Legacy,
            Some("adaptive") => Planner::Adaptive,
            Some("stock") => Planner::Stock,
            Some("hg-base") => Planner::HypergraphBase,
            Some("hg-stats") => Planner::HypergraphStats,
            Some("hg-switch") => Planner::HypergraphSwitch,
            Some("hypergraph") => Planner::Hypergraph,
            Some("pos-estimate") => Planner::PosEstimate,
            Some("fixed") => Planner::Fixed,
            Some("greedy") => Planner::Greedy,
            Some("left-dp") => Planner::LeftDp,
            Some("adaptive-reordered") => Planner::AdaptiveReordered,
            _ => bail!("unknown planner"),
        }
    } else if static_plan || args.peek().is_some_and(|a| a == "--manual-q9") {
        Planner::Legacy
    } else {
        Planner::default()
    };
    #[cfg(feature = "trace")]
    let manual = if args.next_if(|a| a == "--manual-q9").is_some() {
        ensure!(mode == Planner::Legacy && !static_plan);
        Some(
            args.next()
                .ok_or_else(|| anyhow::anyhow!("missing Q9 plan"))?,
        )
    } else {
        None
    };
    #[cfg(feature = "trace")]
    let explain = args.next_if(|a| a == "--explain").is_some();
    let simulated = args.next_if(|a| a == "--s3-cost").is_some();
    let remote = args.next_if(|a| a == "--s3").is_some();
    ensure!(!(remote && simulated));
    let stream = args.next_if(|a| a == "--stream").is_some();
    #[cfg(feature = "trace")]
    ensure!(
        (!explain || manual.is_some()) && !(stream && manual.is_some()),
        "manual EXPLAIN is only supported in materialized Q9 mode"
    );
    let queries = args
        .map(fs::read_to_string)
        .collect::<io::Result<Vec<_>>>()?;
    ensure!(!queries.is_empty());
    let start = Instant::now();
    let pin = serde_json::from_slice(&fs::read("snapshot/pin.json")?)?;
    let src: Box<dyn Store> = if remote {
        ensure!(env::var("AWS_ENDPOINT_URL_S3")?.starts_with("https://127.0.0.1:"));
        Box::new(S3::from_env(
            env::var("RFC226_BUCKET")?,
            env::var("HG_PREFIX")?,
        )?)
    } else if simulated {
        Box::new(Simulated(Local("snapshot".into())))
    } else {
        Box::new(Local("snapshot".into()))
    };
    let mut reader = Reader::open(src, &pin, Default::default())?;
    if static_plan {
        reader.policy.adaptive_joins = false;
    }
    reader.set_planner(mode)?;
    println!("{}", start.elapsed().as_nanos());
    let opening = reader.metrics();
    for (i, query) in queries.iter().enumerate() {
        if i != 0 || remote || stream || mode != Planner::Legacy {
            reader.replay();
        }
        let start = Instant::now();
        let mut first = None;
        let result = if stream {
            let QueryStream::Select { vars, rows } = reader.query_stream(query)? else {
                bail!("SELECT expected")
            };
            let mut result = Vec::new();
            for row in rows {
                let row = row?;
                if first.is_none() {
                    first = Some(start.elapsed().as_nanos() as u64);
                }
                result.push(row);
            }
            Answer::Select { vars, rows: result }
        } else {
            #[cfg(feature = "trace")]
            let result = if let Some(shape) = &manual {
                manual::run(&reader, query, shape, explain)?
            } else {
                reader.query(query)?
            };
            #[cfg(not(feature = "trace"))]
            let result = reader.query(query)?;
            result
        };
        let ns = start.elapsed().as_nanos();
        let Answer::Select { vars, rows } = result else {
            bail!("SELECT expected")
        };
        let mut io = serde_json::to_value(reader.metrics())?;
        if stream {
            io["first_ns"] = first.into();
        }
        if i == 0 {
            io["open_io"] = serde_json::json!({"gets":opening.gets,"reads":opening.reads,"bytes":opening.bytes});
        }
        #[cfg(feature = "trace")]
        if let Some(shape) = &manual {
            io["planner_used"] = shape.as_str().into();
            io["executor_used"] = "spareval".into();
        }
        serde_json::to_writer(io::stdout().lock(), &(ns, vars, rows, io))?;
        println!();
    }
    Ok(())
}
