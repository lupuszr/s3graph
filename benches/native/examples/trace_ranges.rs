//! Explain physical reads for one query on a local immutable snapshot.
//! Tracing is outside the timed driver. Only offsets and sizes are retained.
use anyhow::{Context, Result};
use bytes::Bytes;
use clap::Parser;
use s3graph::{
    query::Answer,
    reader::{Policy, ReadLimits, Reader, persistent::OBJECT},
    store::{Local, Store},
    writer::Anchor,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Parser)]
struct Args {
    snapshot: PathBuf,
    query: PathBuf,
    #[arg(long)]
    union: bool,
    #[arg(long)]
    no_ibf: bool,
    #[arg(long)]
    max_mib: Option<u64>,
    #[arg(long)]
    seconds: Option<u64>,
}

struct Range {
    id: Option<usize>,
    start: u64,
    bytes: usize,
}
struct Trace(Local, Arc<Mutex<Vec<Range>>>);
impl Store for Trace {
    fn get(&self, name: &str, start: u64, bytes: usize, total: u64) -> Result<Bytes> {
        let data = self.0.get(name, start, bytes, total)?;
        if name != "catalog.z" {
            let id = if name == OBJECT {
                None
            } else {
                Some(
                    name.strip_suffix(".bin")
                        .context("unknown object")?
                        .parse()?,
                )
            };
            self.1.lock().unwrap().push(Range { id, start, bytes });
        }
        Ok(data)
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let anchor: Anchor = serde_json::from_slice(&fs::read(args.snapshot.join("pin.json"))?)?;
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut reader = Reader::open(
        Box::new(Trace(Local(args.snapshot), log.clone())),
        &anchor,
        Policy {
            union: args.union,
            ..Default::default()
        },
    )?;
    reader.set_adaptive_ibf(!args.no_ibf);
    let mut limits = ReadLimits::default();
    if let Some(mib) = args.max_mib {
        limits.bytes = mib.checked_mul(1 << 20).context("byte limit overflow")?;
    }
    if let Some(seconds) = args.seconds {
        limits.seconds = seconds;
    }
    reader.set_read_limits(limits);
    let query = fs::read_to_string(args.query)?;
    reader.replay();
    let answer = reader.query(&query);

    // Physical positions include the placement offset of packed segments.
    let cat = &reader.catalog;
    let mut regions = BTreeMap::new();
    for i in 0..cat.segment_count() {
        for s in cat.sections(i) {
            let root = s.root();
            let dict = s.index(2).end()?;
            for (start, end, kind) in [
                (s.start, dict, "index"),
                (dict, root.0, "terms"),
                (root.0, root.end()?, "root"),
            ] {
                if start < end {
                    let r = cat.range(i, start, end - start)?;
                    regions.insert((r.id, r.start), (r.end, kind));
                }
            }
        }
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    writeln!(out, "object_id,offset,bytes,kind")?;
    for r in log.lock().unwrap().iter() {
        if let Some(id) = r.id {
            let kind = regions
                .range((id, 0)..=(id, r.start))
                .next_back()
                .filter(|(_, (end, _))| r.start + r.bytes as u64 <= *end)
                .map_or("mixed", |(_, (_, kind))| *kind);
            writeln!(out, "{id},{},{},{kind}", r.start, r.bytes)?;
        } else {
            writeln!(out, "{OBJECT},{},{},ibf", r.start, r.bytes)?;
        }
    }
    out.flush()?;
    let m = reader.metrics();
    eprintln!("{} reads, {} bytes", m.reads, m.bytes);
    match answer? {
        Answer::Ask(value) => eprintln!("ASK {value}"),
        Answer::Select { rows, .. } => eprintln!("{} rows", rows.len()),
        Answer::Graph(_) => eprintln!("graph result"),
    }
    Ok(())
}
