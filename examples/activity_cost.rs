//! Local, reproducible activity cost control. Run the same source on both builds.
use anyhow::{Result, ensure};
use s3graph::{
    query::Answer,
    tx::{ActivityCache, Database, WindowEnd},
};
use serde_json::json;
use std::{fmt::Write, time::Instant};

const N: usize = 204_429;
const GRAPH: &str = "urn:activity:large";
const COUNT: &str = "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:activity:large> { ?s ?p ?o } }";

fn batch(start: usize, end: usize) -> String {
    let mut s = format!("INSERT DATA {{ GRAPH <{GRAPH}> {{");
    for i in start..end {
        write!(s, "<urn:subject:{i:06}> <urn:p> <urn:value:{}> .", i % 1031).unwrap();
    }
    s.push_str("} }");
    s
}

fn main() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    for start in (0..N).step_by(15_000) {
        let text = batch(start, (start + 15_000).min(N));
        db.take_io();
        let t = Instant::now();
        let c = db.update(&format!("seed{start}"), &text)?;
        println!(
            "{}",
            json!({"phase":"seed","v":c.version,"us":t.elapsed().as_micros(),"io":db.take_io()})
        );
    }
    db.gc(1)?;
    let mut count = N;
    for cycle in 0..4 {
        let a = N + 3 * cycle;
        let ops = [
            ("insert", batch(a, a + 1), 1),
            ("repeat", batch(a, a + 1), 0),
            ("overlap", batch(a, a + 3), 2),
            (
                "cancel",
                batch(a, a + 1).replacen("INSERT", "DELETE", 1),
                -1,
            ),
            (
                "delete",
                batch(cycle, cycle + 1).replacen("INSERT", "DELETE", 1),
                -1,
            ),
        ];
        for (kind, text, delta) in ops {
            db.take_io();
            let t = Instant::now();
            let c = db.update(&format!("{cycle}-{kind}"), &text)?;
            println!(
                "{}",
                json!({"phase":"edit","kind":kind,"v":c.version,"us":t.elapsed().as_micros(),"io":db.take_io()})
            );
            count = count.checked_add_signed(delta).unwrap();
        }
    }
    let Answer::Select { rows, .. } = db.snapshot(None)?.query(COUNT)? else {
        unreachable!()
    };
    ensure!(
        rows[0][0]
            .as_ref()
            .unwrap()
            .starts_with(&format!("\"{count}\""))
    );
    for trial in 0..5 {
        db.clear_metadata_cache();
        let mut cache = ActivityCache::default();
        for phase in ["cold", "warm"] {
            db.take_io();
            let t = Instant::now();
            let report = db.activity_with_cache(10, WindowEnd::LastCommit, &mut cache)?;
            let bytes = serde_json::to_vec(&report)?;
            let us = t.elapsed().as_micros();
            let g = &report.graphs[GRAPH];
            ensure!(report.from_version == 14 && report.version == 34);
            ensure!(
                !g.changes.partial
                    && (g.changes.added, g.changes.removed, g.quads) == (8, 4, Some(count as u64))
            );
            println!(
                "{}",
                json!({"phase":phase,"trial":trial,"us":us,"io":db.take_io(),"result":g,"response_bytes":bytes.len(),"inventory":report.total_bytes})
            );
        }
    }
    Ok(())
}
