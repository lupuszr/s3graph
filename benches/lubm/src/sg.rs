//! Run a supplied query sequence on one default reader.
use anyhow::{Result, bail};
use s3graph::{query::Answer, reader::Reader, store::Local};
use std::{env, fs, io, time::Instant};

fn main() -> Result<()> {
    let mut args = env::args().skip(1).peekable();
    let static_plan = args.next_if(|arg| arg == "--static").is_some();
    let large = args.next_if(|arg| arg == "--large-results").is_some();
    let queries = args
        .map(fs::read_to_string)
        .collect::<io::Result<Vec<_>>>()?;
    let start = Instant::now();
    let pin = serde_json::from_slice(&fs::read("snapshot/pin.json")?)?;
    let mut reader = Reader::open(Box::new(Local("snapshot".into())), &pin, Default::default())?;
    if large {
        reader.policy.max_select_rows = 131_072;
    }
    if static_plan {
        reader.policy.adaptive_joins = false;
    }
    println!("{}", start.elapsed().as_nanos());
    for (i, query) in queries.iter().enumerate() {
        if i != 0 {
            reader.replay();
        }
        let start = Instant::now();
        let result = reader.query(query)?;
        let ns = start.elapsed().as_nanos();
        let Answer::Select { vars, rows } = result else {
            bail!("SELECT expected")
        };
        serde_json::to_writer(io::stdout().lock(), &(ns, vars, rows, reader.metrics()))?;
        println!();
    }
    Ok(())
}
