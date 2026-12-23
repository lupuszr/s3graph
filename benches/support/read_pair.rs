//! Measure a first and repeated streaming SELECT. Stage outside the measured
//! process and send every binding to the independent verifier on stdout.
use super::{Database, LocalS3, keys, memory, minio, staged};
use anyhow::{Result, bail, ensure};
use s3graph::query::QueryStream;
use serde_json::json;
use std::{
    env, fs,
    io::{self, BufWriter, Write},
    path::Path,
    process::Command,
    time::Instant,
};

pub(super) fn stage(backend: &str, dir: &Path, query: &Path) -> Result<()> {
    staged(backend, dir, &keys(dir)?, 1, |nonce| {
        let status = Command::new(env::current_exe()?)
            .args(["read-worker", backend, nonce])
            .arg(query)
            .status()?;
        ensure!(status.success(), "read worker failed");
        Ok(())
    })
}

pub(super) fn worker(backend: &str, source: &str, query: &Path) -> Result<()> {
    let text = fs::read_to_string(query)?;
    if backend != "disk" {
        minio::require_backend(backend)?;
    }
    let mut out = BufWriter::new(io::stdout().lock());
    let start = Instant::now();
    let db = if backend == "disk" {
        Database::local(source)?
    } else {
        Database::s3(LocalS3::config(source)?.s3)?
    };
    let mut snap = db.snapshot(None)?;
    ensure!(snap.version == 1);
    match env::var("DKG_READ_VARIANT").as_deref() {
        Ok("baseline") => {
            snap.reader.policy.graph_dedup = false;
            snap.reader.policy.share_terms = false;
        }
        Ok("dedup") => snap.reader.policy.share_terms = false,
        Ok("terms") => snap.reader.policy.graph_dedup = false,
        Ok("both") | Err(env::VarError::NotPresent) => {}
        _ => bail!("unknown DKG_READ_VARIANT"),
    }
    writeln!(out, "{}", start.elapsed().as_nanos())?;
    let open = db.take_io();
    for _ in 0..2 {
        // Keep result serialization outside the query timer without saving
        // all the rows. Include the first pull and the final EOF check.
        let start = Instant::now();
        let QueryStream::Select { vars, mut rows } = snap.query_stream(&text)? else {
            bail!("expected SELECT");
        };
        let mut row = rows.next().transpose()?;
        let first = start.elapsed();
        let mut eval = first;
        out.write_all(b"[")?;
        serde_json::to_writer(&mut out, &vars)?;
        out.write_all(b",[")?;
        let mut comma = false;
        while let Some(values) = row {
            if comma {
                out.write_all(b",")?;
            }
            serde_json::to_writer(&mut out, &values)?;
            comma = true;
            let t = Instant::now();
            drop(values);
            row = rows.next().transpose()?;
            eval += t.elapsed();
        }
        drop(rows);
        let extra = json!({"open":open,"io":db.take_io(),"metrics":snap.reader.metrics(),
                           "first_ns":first.as_nanos()});
        writeln!(out, "],{},{}]", eval.as_nanos(), extra)?;
        snap.reader.replay();
    }
    out.flush()?;
    eprintln!("worker maxrss {}", memory::rss());
    Ok(())
}
