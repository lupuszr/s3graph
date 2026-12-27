//! One process per treatment for separate high-water memory measurements.
#[allow(dead_code)]
#[path = "support/minio.rs"]
mod minio;
use anyhow::{Result, ensure};
use minio::LocalS3;
use reqwest::Method;
use s3graph::{
    query::Answer,
    tx::{Database, Maintenance, Options},
};
use serde_json::json;
use std::time::Instant;

const HOT: &str = "SELECT ?v WHERE { GRAPH <urn:hot> { <urn:s> <urn:value> ?v } }";
const STABLE: &str = "SELECT ?o WHERE { GRAPH <urn:g7> { <urn:s7> <urn:kind> ?o } }";
const PRED: &str = "SELECT ?g ?o WHERE { GRAPH ?g { ?s <urn:kind> ?o } }";
const MISS: &str = "SELECT ?g ?o WHERE { GRAPH ?g { ?s <urn:missing> ?o } }";

struct Trial<'a> {
    db: Database,
    backend: &'a str,
    mode: &'a str,
    trial: usize,
}
impl Trial<'_> {
    fn measure<T>(
        &self,
        op: &str,
        v: usize,
        phase: &str,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.db.take_io();
        let start = Instant::now();
        let out = f()?;
        let us = start.elapsed().as_micros();
        let io = self.db.take_io();
        println!(
            "{}",
            json!({"backend":self.backend,"mode":self.mode,"trial":self.trial,"op":op,"v":v,"phase":phase,"us":us,"io":io})
        );
        Ok(out)
    }
    fn read(&self, op: &str, v: usize, query: &str, cold: bool) -> Result<u64> {
        if cold {
            self.db.clear_metadata_cache();
        }
        let mut prepared = self.measure(op, v, "open", || {
            self.db.prepare_query(Some(v as u64), query, false)
        })?;
        ensure!(prepared.version == v as u64);
        let t = prepared.timestamp_micros.unwrap();
        for phase in ["first", "warm"] {
            let answer = self.measure(op, v, phase, || prepared.execute())?;
            check(answer, query, v)?;
            prepared.replay();
        }
        self.measure(op, v, "close", || {
            drop(prepared);
            Ok(())
        })?;
        Ok(t)
    }
    fn run(&self) -> Result<()> {
        let db = &self.db;
        let policy = Maintenance {
            small_segments: if matches!(self.mode, "rdf" | "all") {
                8
            } else {
                0
            },
            catalog_packs: if matches!(self.mode, "metadata" | "all") {
                4
            } else {
                0
            },
        };
        let maintain = policy.small_segments != 0 || policy.catalog_packs != 0;
        let mut seed = String::from("INSERT DATA { GRAPH <urn:hot> { <urn:s> <urn:value> 1 }");
        for i in 0..96 {
            seed += &format!(" GRAPH <urn:g{i}> {{ <urn:s{i}> <urn:kind> <urn:Type> }}");
        }
        seed += " }";
        let append = |i| format!("INSERT DATA {{ GRAPH <urn:hot> {{ <urn:s> <urn:value> {i} }} }}");
        for i in 1..=129 {
            let text = if i == 1 { seed.clone() } else { append(i) };
            let id = format!("history-{i}");
            let c = if i == 129 {
                let mut tx = self.measure("last", i, "prepare", || {
                    let mut tx = db.begin(&id)?;
                    tx.apply(&text)?;
                    Ok(tx)
                })?;
                if maintain {
                    ensure!(self.measure("last", i, "maintain", || tx.maintain(policy))?);
                }
                self.measure("last", i, "commit", || tx.commit())?
            } else {
                self.measure(if i == 1 { "seed" } else { "append" }, i, "total", || {
                    db.update(&id, &text)
                })?
            };
            ensure!(c.version == i as u64 && !c.replayed);
        }
        let t = self.read("latest", 129, HOT, true)?;
        self.read("reopen", 129, HOT, false)?;
        for v in [128, 65, 1] {
            self.read("history", v, HOT, true)?;
        }
        self.read("fixed", 129, STABLE, true)?;
        self.read("predicate", 129, PRED, true)?;
        self.read("absent", 129, MISS, true)?;
        // Prime v129 immediately before publishing with the same handle.
        db.clear_metadata_cache();
        let old = db.prepare_query_at(t, HOT, false)?;
        ensure!(old.version == 129);
        check(old.execute()?, HOT, 129)?;
        self.measure("advance", 130, "total", || db.update("next", &append(130)))?;
        self.read("newer", 130, HOT, false)?;
        check(old.execute()?, HOT, 129)?;
        if self.backend == "disk" {
            ensure!(db.gc(3).is_err());
        } else {
            ensure!(db.gc(3)?.oldest == 128);
            check(old.execute()?, HOT, 129)?;
        }
        drop(old);
        let delta = db.diff(128, 129)?;
        ensure!(delta.added.len() == 1 && delta.removed.is_empty());
        ensure!(db.update("history-1", &seed)?.replayed);
        db.gc(3)?;
        ensure!(db.snapshot(Some(1)).is_err());
        let restored = db.restore("roll", 128)?;
        ensure!(restored.version == 131);
        // Independent maintenance cost over the same 128-value fragmented
        // graph, including CAS, pins and verification of all new objects.
        if maintain {
            let c = self
                .measure("standalone", 132, "total", || {
                    db.maintain("standalone", policy)
                })?
                .unwrap();
            ensure!(c.version == 132 && db.maintain("standalone", policy)?.unwrap().replayed);
            let delta = db.diff(128, 132)?;
            ensure!(delta.added.is_empty() && delta.removed.is_empty());
        }
        db.gc(1)?;
        ensure!(db.prepare_query_at(t, HOT, false).is_err());
        check(db.prepare_query(None, HOT, false)?.execute()?, HOT, 128)?;
        check(
            db.prepare_query(None, STABLE, false)?.execute()?,
            STABLE,
            128,
        )?;
        Ok(())
    }
}
fn check(answer: Answer, query: &str, n: usize) -> Result<()> {
    let Answer::Select { mut rows, .. } = answer else {
        anyhow::bail!("expected SELECT")
    };
    let mut expected: Vec<Vec<Option<String>>> = match query {
        HOT => (1..=n)
            .map(|i| {
                vec![Some(format!(
                    "\"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer>"
                ))]
            })
            .collect(),
        STABLE => vec![vec![Some("<urn:Type>".into())]],
        PRED => (0..96)
            .map(|i| vec![Some(format!("<urn:g{i}>")), Some("<urn:Type>".into())])
            .collect(),
        MISS => vec![],
        _ => unreachable!(),
    };
    rows.sort();
    expected.sort();
    ensure!(rows == expected, "wrong bindings for {query} at {n}");
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let Some(backend) = args.get(1).filter(|s| !s.starts_with('-')) else {
        return Ok(());
    };
    let mode = args.get(2).map(String::as_str).unwrap_or("base");
    ensure!(matches!(
        mode,
        "base" | "cache" | "lazy" | "rdf" | "metadata" | "all"
    ));
    let opts = Options {
        cache_bytes: if matches!(mode, "cache" | "all") {
            8 << 20
        } else {
            0
        },
        lazy: matches!(mode, "lazy" | "all"),
    };
    for trial in 1..=3 {
        let run = |db| {
            Trial {
                db,
                backend,
                mode,
                trial,
            }
            .run()
        };
        if backend == "disk" {
            let tmp = tempfile::tempdir()?;
            run(Database::local_with_options(tmp.path(), opts)?)?;
            continue;
        }
        ensure!(backend == "minio" && minio::backend()? == "minio");
        let nonce = hex::encode(rand::random::<[u8; 16]>());
        let admin = LocalS3::config(&nonce)?;
        admin.unversioned()?;
        ensure!(admin.inventory()?.is_empty());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            run(Database::s3_with_options(
                LocalS3::config(&nonce)?.s3,
                opts,
            )?)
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
        eprintln!("{mode} trial {trial}: verified empty");
        result.unwrap_or_else(|p| std::panic::resume_unwind(p))?;
    }
    Ok(())
}
