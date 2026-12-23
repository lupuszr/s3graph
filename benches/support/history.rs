//! Reopen a growing catalog at several distances. No cached reader between opens.
#[allow(dead_code)]
#[path = "minio.rs"]
mod minio;
use anyhow::{Result, ensure};
use minio::LocalS3;
use reqwest::Method;
use s3graph::{
    query::Answer,
    tx::{Commit, Database, Options},
};
use serde_json::json;
use std::time::Instant;

// Keep the original B+ history control independent of the new defaults.
const CONTROL: Options = Options {
    cache_bytes: 0,
    lazy: false,
};
const STEPS: usize = 128;
const REPEATS: usize = 3;

pub type Update = fn(&Database, &str, &str) -> Result<Commit>;
fn run(db: Database, backend: &str, trial: usize, update: Update) -> Result<()> {
    let timed = |op: &str, version: usize, start: Instant| {
        let us = start.elapsed().as_micros();
        println!(
            "{}",
            json!({"backend":backend,"trial":trial,"op":op,"version":version,"us":us,"io":db.take_io()})
        );
    };
    // Stable background graphs plus a hot graph with a new segment per commit.
    let mut stamps = Vec::new();
    let mut seed = String::from("INSERT DATA { GRAPH <urn:hot> { <urn:s> <urn:value> 1 }");
    for i in 0..96 {
        seed += &format!(" GRAPH <urn:g{i}> {{ <urn:s{i}> <urn:kind> <urn:Type> }}");
    }
    seed += " }";
    db.take_io();
    for i in 1..=STEPS + 1 {
        let text = if i == 1 {
            seed.clone()
        } else {
            format!("INSERT DATA {{ GRAPH <urn:hot> {{ <urn:s> <urn:value> {i} }} }}")
        };
        let id = format!("history-{i}");
        let start = Instant::now();
        let c = update(&db, &id, &text)?;
        timed(if i == 1 { "seed" } else { "append" }, i, start);
        ensure!(!c.replayed && c.version == i as u64);
    }
    let query = "SELECT ?v WHERE { GRAPH <urn:hot> { <urn:s> <urn:value> ?v } }";
    for v in [STEPS + 1, STEPS, STEPS / 2 + 1, 1] {
        let start = Instant::now();
        let mut s = db.snapshot(Some(v as u64))?;
        timed("open", v, start);
        ensure!(s.version == v as u64);
        if let Some(t) = s.timestamp_micros {
            stamps.push((v, t));
        }
        ensure!(!s.reader.catalog.is_materialized());
        let mut expected: Vec<_> = (1..=v)
            .map(|i| {
                vec![Some(format!(
                    "\"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer>"
                ))]
            })
            .collect();
        expected.sort();
        for op in ["first", "warm"] {
            let start = Instant::now();
            let out = s.query(query)?;
            timed(op, v, start);
            let Answer::Select { mut rows, .. } = out else {
                anyhow::bail!("expected SELECT")
            };
            rows.sort();
            ensure!(rows == expected, "incorrect historical results");
            s.reader.replay();
        }
        ensure!(
            s.query("ASK { GRAPH <urn:g7> { <urn:s7> <urn:kind> <urn:Type> } }")?
                == Answer::Ask(true)
        );
        drop(s);
        db.take_io();
    }
    for &(version, t) in &stamps {
        let start = Instant::now();
        let s = db.snapshot_at(t)?;
        timed("open_at", version, start);
        ensure!(s.version == version as u64);
        drop(s);
        db.take_io();
    }
    let start = Instant::now();
    ensure!(update(&db, "history-1", &seed)?.replayed);
    timed("retry", 1, start);
    let start = Instant::now();
    let gc = db.gc(3)?;
    timed("gc", STEPS + 1, start);
    ensure!(gc.oldest as usize == STEPS - 1 && db.snapshot(Some(1)).is_err());
    ensure!(update(&db, "history-1", &seed)?.replayed);
    for v in STEPS - 1..=STEPS + 1 {
        let Answer::Select { rows, .. } = db.snapshot(Some(v as u64))?.query(query)? else {
            anyhow::bail!("invalid query")
        };
        ensure!(rows.len() == v);
    }
    if !stamps.is_empty() {
        ensure!(db.snapshot_at(stamps.last().unwrap().1).is_err());
        let previous = (STEPS - 1) as u64;
        let d = db.diff(previous, previous + 2)?;
        ensure!(d.added.len() == 2 && d.removed.is_empty());
        db.take_io();
        let start = Instant::now();
        let c = db.restore("rollback", previous)?;
        timed("restore", c.version as usize, start);
        ensure!(c.version == previous + 3 && db.restore("rollback", previous)?.replayed);
        let d = db.diff(previous, c.version)?;
        ensure!(d.added.is_empty() && d.removed.is_empty());
        db.gc(1)?;
        let Answer::Select { rows, .. } = db.snapshot(None)?.query(query)? else {
            anyhow::bail!("invalid restored result")
        };
        ensure!(rows.len() == STEPS - 1);
    }
    Ok(())
}
fn remote(trial: usize, update: Update) -> Result<()> {
    ensure!(minio::backend()? == "minio");
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let admin = LocalS3::config(&nonce)?;
    admin.unversioned()?;
    ensure!(admin.inventory()?.is_empty());
    eprintln!("history trial {trial}: temporary namespace {nonce}");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        run(
            Database::s3_with_options(LocalS3::config(&nonce)?.s3, CONTROL)?,
            "minio",
            trial,
            update,
        )
    }));
    for key in admin.inventory()?.keys() {
        ensure!(key == "HEAD" || key.starts_with("tx-"));
        let r = admin
            .s3
            .request(Method::DELETE, key, "")?
            .send()
            .map_err(|_| anyhow::anyhow!("cleanup DELETE failed"))?;
        ensure!(r.status().is_success());
    }
    ensure!(admin.inventory()?.is_empty());
    eprintln!("history trial {trial}: verified empty");
    result.unwrap_or_else(|p| std::panic::resume_unwind(p))
}
pub fn bench(mode: &str, update: Update) -> Result<()> {
    for trial in 1..=REPEATS {
        match mode {
            "disk" => {
                let tmp = tempfile::tempdir()?;
                run(
                    Database::local_with_options(tmp.path(), CONTROL)?,
                    "disk",
                    trial,
                    update,
                )?;
            }
            "minio" => remote(trial, update)?,
            _ => anyhow::bail!("expected disk or minio"),
        }
    }
    Ok(())
}
