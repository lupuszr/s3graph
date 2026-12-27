//! Five fresh databases, no service setup, requests outside the timed region
//! for fixture creation, checking answers and verifying cleanup.
#[allow(dead_code)]
#[path = "support/minio.rs"]
mod minio;
#[path = "support/s3_probe.rs"]
mod s3_probe;
use anyhow::{Result, ensure};
use minio::LocalS3;
use reqwest::{Method, header};
use s3graph::{
    format::object,
    predicates::PredicateMode,
    prepare,
    query::Answer,
    reader::Reader,
    store::{Local, Store},
    tx::{Conflict, Database, Io},
    writer,
};
use serde_json::json;
use std::{fs, path::Path, sync::Barrier, thread, time::Instant};

const JOIN: &str =
    "SELECT ?s ?v WHERE { GRAPH <urn:g> { ?s <urn:kind> <urn:T> . ?s <urn:value> ?v } }";
const N: usize = 1500;
const MOVE: &str = "DELETE { GRAPH <urn:g> { ?s <urn:value> ?v } }
    INSERT { GRAPH <urn:h> { ?s <urn:moved> ?v } }
    WHERE { GRAPH <urn:g> { ?s <urn:value> ?v } FILTER (?v < 101) }";

struct Trial {
    db: Database,
    backend: &'static str,
    trial: usize,
}
impl Trial {
    fn output(&self, op: &str, start: Instant, io: Io) {
        println!(
            "{}",
            json!({"trial":self.trial,"backend":self.backend,"op":op,
            "us":start.elapsed().as_micros(),"io":io})
        );
    }
    fn measure<T>(&self, op: &str, f: impl FnOnce(&Database) -> Result<T>) -> Result<T> {
        self.db.take_io();
        let start = Instant::now();
        let v = f(&self.db)?;
        self.output(op, start, self.db.take_io());
        Ok(v)
    }
    fn legacy(&self, store: Box<dyn Store>, path: &Path) -> Result<()> {
        let anchor = serde_json::from_slice(&fs::read(path.join("pin.json"))?)?;
        let start = Instant::now();
        let mut reader = Reader::open(store, &anchor, Default::default())?;
        for op in ["legacy_open", "legacy_first", "legacy_warm"] {
            let (time, answer) = if op == "legacy_open" {
                (start, None)
            } else {
                let t = Instant::now();
                (t, Some(reader.query(JOIN)?))
            };
            let m = reader.metrics();
            self.output(
                op,
                time,
                Io {
                    reads: m.reads,
                    gets: m.gets,
                    read_bytes: m.bytes,
                    ..Default::default()
                },
            );
            if let Some(a) = answer {
                check(a, 0)?
            }
            reader.replay();
        }
        Ok(())
    }
    fn read(&self, label: &str, missing: usize) -> Result<()> {
        let snap = self.measure(&format!("{label}_open"), |db| db.snapshot(None))?;
        for suffix in ["first", "warm"] {
            let answer = self.measure(&format!("{label}_{suffix}"), |_| snap.query(JOIN))?;
            check(answer, missing)?;
        }
        ensure!(
            !snap.reader.catalog.is_materialized(),
            "query materialized the manifest"
        );
        self.measure(&format!("{label}_close"), |_| {
            drop(snap);
            Ok(())
        })
    }
    fn race(&self, label: &str, version: u64) -> Result<()> {
        self.measure(label, |db| {
            let mut a = db.begin(&format!("{label}-a"))?;
            let mut b = db.begin(&format!("{label}-b"))?;
            ensure!(a.base_version() == version && b.base_version() == version);
            let barrier = Barrier::new(2);
            let (x, y) = thread::scope(|s| {
                let x = s.spawn(|| {
                    barrier.wait();
                    a.apply(&format!(
                        "INSERT DATA {{ GRAPH <urn:a> {{ <urn:{label}> <urn:p> 1 }} }}"
                    ))?;
                    a.commit()
                });
                let y = s.spawn(|| {
                    barrier.wait();
                    b.apply(&format!(
                        "INSERT DATA {{ GRAPH <urn:b> {{ <urn:{label}> <urn:p> 2 }} }}"
                    ))?;
                    b.commit()
                });
                (x.join().unwrap(), y.join().unwrap())
            });
            let (x, y) = (x?, y?);
            ensure!(
                x.conflicts + y.conflicts == 1 && x.version != y.version,
                "lost CAS"
            );
            Ok(())
        })?;
        let snap = self.db.snapshot(None)?;
        let both = format!(
            "ASK {{ GRAPH <urn:a> {{ <urn:{label}> <urn:p> 1 }}
                                      GRAPH <urn:b> {{ <urn:{label}> <urn:p> 2 }} }}"
        );
        ensure!(snap.version == version + 2 && snap.query(&both)? == Answer::Ask(true));
        Ok(())
    }
    fn run(&self, text: &str) -> Result<()> {
        self.race("create_race", 0)?;
        self.race("replace_race", 2)?;
        self.measure("insert_one", |db| {
            db.update("one-add", "INSERT DATA { <urn:a> <urn:p> 1 }")
        })?;
        self.db.update("clean", "DROP ALL")?;
        let initial = self.measure("insert_6000", |db| db.update("load", text))?;
        self.read("tx", 0)?;
        let before = self.db.snapshot(None)?;
        self.measure("delete_one", |db| {
            db.update(
                "one",
                "DELETE DATA { GRAPH <urn:g> { <urn:s0> <urn:value> 0 } }",
            )
        })?;
        let mut stale = self.db.begin("stale")?;
        stale.apply(MOVE)?;
        self.measure("move_100", |db| db.update("move", MOVE))?;
        self.measure("reject_stale", |_| {
            ensure!(stale.commit().unwrap_err().is::<Conflict>());
            Ok(())
        })?;
        ensure!(
            self.measure("idempotent_retry", |db| db.update("move", MOVE))?
                .replayed
        );
        if self.backend == "disk" {
            ensure!(self.db.gc(1).is_err());
        } else {
            ensure!(self.db.gc(1)?.oldest == before.version);
        }
        check(before.query(JOIN)?, 0)?;
        drop(before);
        self.read("masked", 101)?;
        self.measure("compact", |db| db.compact("vacuum"))?;
        self.read("compacted", 101)?;
        check(self.db.snapshot(Some(initial.version))?.query(JOIN)?, 0)?;
        let check_count = |g: &str, count: usize| -> Result<()> {
            let Answer::Select { rows, .. } = self
                .db
                .snapshot(None)?
                .query(&format!("SELECT * WHERE {{ GRAPH <{g}> {{?s ?p ?o}} }}"))?
            else {
                anyhow::bail!("SELECT expected")
            };
            ensure!(rows.len() == count);
            Ok(())
        };
        check_count("urn:h", 2 * N + 100)?;
        self.measure("clear", |db| db.update("clear", "CLEAR GRAPH <urn:h>"))?;
        check_count("urn:h", 0)?;
        let gc = self.measure("gc_keep_2", |db| db.gc(2))?;
        ensure!(gc.deleted > 0 && self.db.snapshot(Some(initial.version)).is_err());
        check(self.db.snapshot(Some(gc.oldest))?.query(JOIN)?, 101)?;
        ensure!(self.db.update("move", MOVE)?.replayed && self.db.pins()?.is_empty());
        Ok(())
    }
}
fn check(a: Answer, missing: usize) -> Result<()> {
    let Answer::Select { mut rows, .. } = a else {
        anyhow::bail!("SELECT expected")
    };
    let mut expected: Vec<_> = (missing..N)
        .map(|i| {
            vec![
                Some(format!("<urn:s{i}>")),
                Some(format!(
                    "\"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer>"
                )),
            ]
        })
        .collect();
    rows.sort();
    expected.sort();
    ensure!(
        rows == expected,
        "wrong join answer: {} rows, expected {}",
        rows.len(),
        expected.len()
    );
    Ok(())
}
fn fixture(dir: &Path) -> Result<String> {
    let mut text = "INSERT DATA {".to_owned();
    let mut inputs = vec![];
    for g in ["urn:g", "urn:h"] {
        let mut data = String::new();
        for i in 0..N {
            data += &format!(
                "<urn:s{i}> <urn:kind> <urn:T> .\n<urn:s{i}> <urn:value> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            );
        }
        text += &format!("GRAPH <{g}> {{ {data} }} ");
        let path = dir.join(format!("{}.nt", inputs.len()));
        fs::write(&path, data)?;
        let prepared = dir.join(inputs.len().to_string());
        prepare::prepare(&path, &prepared, "fixture")?;
        inputs.push((prepared, g));
    }
    writer::from_prepared_with_index(
        inputs.iter().map(|(p, g)| (p.as_path(), *g)),
        &dir.join("legacy"),
        Default::default(),
        PredicateMode::Local,
    )?;
    text.push('}');
    Ok(text)
}
fn remote(requested: &str, trial: usize, path: &Path, text: &str) -> Result<()> {
    let backend = minio::require_backend(requested)?;
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let admin = LocalS3::config(&nonce)?;
    admin.unversioned()?;
    ensure!(admin.inventory()?.is_empty());
    eprintln!("trial {trial}: temporary namespace {nonce}");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        for key in ["catalog.z".to_owned(), object(0), object(1)] {
            let response = admin
                .s3
                .request(Method::PUT, &key, "")?
                .header(header::IF_NONE_MATCH, "*")
                .body(fs::read(path.join(&key))?)
                .send()
                .map_err(|_| anyhow::anyhow!("fixture PUT failed"))?;
            ensure!(response.status().is_success());
        }
        let t = Trial {
            db: Database::s3(LocalS3::config(&nonce)?.s3)?,
            backend,
            trial,
        };
        ensure!(t.db.pins()?.is_empty());
        let legacy = LocalS3::config(&nonce)?;
        legacy.inventory()?;
        t.legacy(Box::new(legacy.s3), path)?;
        t.run(text)?;
        // Model a client that left an uploaded object and a persistent pin.
        // No peer owns this synthetic pin. Only this trial can release it.
        let mut abandoned = t.db.begin("aborted")?;
        abandoned.apply("INSERT DATA { _:b <urn:p> 1 }")?;
        let restart = Database::s3(LocalS3::config(&nonce)?.s3)?;
        ensure!(restart.gc(1).is_err());
        drop(abandoned);
        let pin = format!("tx-pin-{}", hex::encode(rand::random::<[u8; 16]>()));
        let r = admin
            .s3
            .request(Method::PUT, &pin, "")?
            .header(header::IF_NONE_MATCH, "*")
            .body("active")
            .send()
            .map_err(|_| anyhow::anyhow!("pin fixture PUT failed"))?;
        ensure!(
            r.status().is_success() && restart.pins()? == [pin.clone()] && restart.gc(2).is_err()
        );
        restart.release_abandoned_pin(&pin)?;
        ensure!(restart.gc(2)?.deleted == 1);
        check(restart.snapshot(None)?.query(JOIN)?, 101)?;
        Ok(())
    }));
    for key in admin.inventory()?.keys() {
        ensure!(
            key == "HEAD"
                || key.starts_with("tx-")
                || key == "catalog.z"
                || *key == object(0)
                || *key == object(1)
        );
        let response = admin
            .s3
            .request(Method::DELETE, key, "")?
            .send()
            .map_err(|_| anyhow::anyhow!("cleanup DELETE failed"))?;
        ensure!(response.status().is_success());
    }
    ensure!(admin.inventory()?.is_empty());
    eprintln!("trial {trial}: verified empty");
    result.unwrap_or_else(|p| std::panic::resume_unwind(p))
}
fn main() -> Result<()> {
    let Some(mode) = std::env::args().nth(1) else {
        return Ok(());
    };
    if matches!(mode.as_str(), "probe" | "sizes") {
        return s3_probe::run(
            &std::env::args()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("expected minio or rustfs"))?,
            mode == "sizes",
        );
    }
    if mode.starts_with('-') {
        return Ok(());
    }
    ensure!(
        matches!(mode.as_str(), "minio" | "rustfs" | "disk"),
        "expected disk, minio or rustfs"
    );
    let fixture_dir = tempfile::tempdir()?;
    let text = fixture(fixture_dir.path())?;
    let path = fixture_dir.path().join("legacy");
    for trial in 1..=5 {
        if mode != "disk" {
            remote(&mode, trial, &path, &text)?
        } else {
            let dir = tempfile::tempdir()?;
            let t = Trial {
                db: Database::local(dir.path())?,
                backend: "disk",
                trial,
            };
            t.legacy(Box::new(Local(path.clone())), &path)?;
            t.run(&text)?;
        }
    }
    Ok(())
}
