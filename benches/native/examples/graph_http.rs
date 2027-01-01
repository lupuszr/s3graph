//! HTTP parity tests for one directed relationship type on loopback Linux servers.
//! See GRAPH_HTTP.md for the isolated runner, phases and measurement boundaries.
use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    env,
    fmt::Write,
    fs,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

#[path = "graph_http/common.rs"]
mod common;
use common::{Edge, layered, observe, stage, vertex};
const P: &str = "<urn:follows>";
const GRAPH: &str = "<urn:edges>";
#[derive(Clone)]
struct Db {
    engine: String,
    client: Client,
    token: String,
}
impl Db {
    fn hydra(&self) -> bool {
        self.engine == "hydra"
    }
    fn insert(&self, edges: &[Edge]) -> String {
        if self.hydra() {
            if let [(s, o)] = edges {
                return cypher(format!(
                    "CREATE (a {{id: {s}}})-[:FOLLOWS]->(b {{id: {o}}})"
                ));
            }
            return json!({"cell_id":"cell-0","query":"UNWIND $rows AS row CREATE (a {id: row.src})-[:FOLLOWS]->(b {id: row.dst})","parameters":{"rows":edges.iter().map(|(s,o)|json!({"src":s,"dst":o})).collect::<Vec<_>>()}}).to_string();
        }
        let mut out = format!("INSERT DATA {{ GRAPH {GRAPH} {{ ");
        for (s, o) in edges {
            write!(&mut out, "<urn:v:{s}> {P} <urn:v:{o}> . ").unwrap();
        }
        out.push_str("} }");
        out
    }
    fn remove(&self, (s, o): Edge) -> String {
        if self.hydra() {
            cypher(format!(
                "MATCH (a {{id: {s}}})-[e:FOLLOWS]->(b {{id: {o}}}) DELETE e"
            ))
        } else {
            format!("DELETE DATA {{ GRAPH {GRAPH} {{ <urn:v:{s}> {P} <urn:v:{o}> }} }}")
        }
    }
    fn path(&self, n: usize) -> String {
        if self.hydra() {
            cypher(format!(
                "MATCH (a {{id: 1}})-[:FOLLOWS*{n}..{n}]->(b) RETURN b.id AS id"
            ))
        } else {
            let path = vec![P; n].join("/");
            format!("SELECT ?id WHERE {{ GRAPH {GRAPH} {{ <urn:v:1> {path} ?id }} }}")
        }
    }
    fn query(&self, body: &str, read: bool) -> Result<(u64, Vec<u8>)> {
        let route = if read { "query" } else { "update" };
        let mut req = if self.hydra() {
            self.client
                .post("http://127.0.0.1:18443/v1/graphs/default/query")
                .bearer_auth(&self.token)
                .header("x-graph-namespace", "bench")
                .header("Content-Type", "application/json")
        } else {
            let path = if self.engine == "fluree" {
                format!("v1/fluree/{route}/bench:main")
            } else {
                route.into()
            };
            self.client
                .post(format!("http://127.0.0.1:18443/{path}"))
                .header("Content-Type", format!("application/sparql-{route}"))
        };
        if read && self.hydra() {
            req = req.header("Accept", "application/x-ndjson");
        } else if read {
            req = req.header("Accept", "application/sparql-results+json");
        }
        if !read && self.engine == "sg" {
            req = req.header(
                "Idempotency-Key",
                format!("bench-{:016x}", rand::random::<u64>()),
            );
        }
        let req = req.body(body.to_owned()).build()?;
        let now = Instant::now();
        let resp = self.client.execute(req)?;
        let status = resp.status();
        let bytes = resp.bytes()?;
        let us = now.elapsed().as_micros() as u64;
        ensure!(
            status.is_success(),
            "HTTP {status} {}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(280)])
        );
        if !read {
            match self.engine.as_str() {
                "hydra" => ensure!(
                    serde_json::from_slice::<Value>(&bytes)?["bookmark"].is_string(),
                    "missing HydraDB bookmark"
                ),
                "fluree" => {
                    let j: Value = serde_json::from_slice(&bytes)?;
                    ensure!(
                        j["ledger_id"] == "bench:main" && j["t"].is_u64(),
                        "missing ledger receipt"
                    )
                }
                _ => ensure!(status == 204, "expected HTTP 204"),
            }
        }
        Ok((us, bytes.to_vec()))
    }
    fn ids(&self, bytes: &[u8], cols: &[&str]) -> Result<Vec<Vec<u64>>> {
        let v: Value = if self.hydra() {
            let mut lines = bytes
                .split(|&b| b == b'\n')
                .filter(|line| !line.is_empty())
                .map(serde_json::from_slice::<Value>);
            let mut header = lines.next().context("missing header")??;
            ensure!(header["type"] == "header", "unexpected response");
            let end = lines.next_back().context("missing summary")??;
            ensure!(
                end["type"] == "summary" && end["has_more"] == false,
                "incomplete stream"
            );
            let mut values = Vec::new();
            for row in lines {
                let mut row = row?;
                ensure!(row["type"] == "row", "error in row stream");
                values.push(row["values"].take());
            }
            header["rows"] = Value::Array(values);
            header
        } else {
            serde_json::from_slice(bytes)?
        };
        ensure!(v["next_cursor"].is_null(), "page truncated");
        let rows = if self.hydra() {
            ensure!(v["columns"] == json!(cols), "bad columns");
            &v["rows"]
        } else {
            &v["results"]["bindings"]
        };
        let mut ids = Vec::new();
        for row in rows.as_array().context("missing rows")? {
            let mut tuple = Vec::new();
            for (i, k) in cols.iter().enumerate() {
                let n = if self.hydra() {
                    row[i]["value"].as_u64().context("expected vertex ID")?
                } else {
                    row[*k]["value"]
                        .as_str()
                        .and_then(|s| s.strip_prefix("urn:v:"))
                        .context("expected vertex IRI")?
                        .parse()?
                };
                tuple.push(n);
            }
            ids.push(tuple);
        }
        ids.sort_unstable();
        Ok(ids)
    }
    fn write(&self, name: &str, jobs: &[String], threads: usize) -> Result<()> {
        let next = AtomicUsize::new(0);
        let input = jobs.iter().map(String::len).sum::<usize>();
        let samples = observe(name, || {
            thread::scope(|scope| {
                let handles = (0..threads)
                    .map(|_| {
                        scope.spawn(|| -> Result<Vec<u64>> {
                            let mut us = vec![];
                            while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                                us.push(self.query(job, false)?.0);
                            }
                            Ok(us)
                        })
                    })
                    .collect::<Vec<_>>();
                let mut samples = vec![];
                for h in handles {
                    samples.extend(h.join().unwrap()?);
                }
                Ok(samples)
            })
        })?;
        ensure!(samples.len() == jobs.len(), "incomplete workload");
        println!(
            "{}",
            json!({"write":name,"clients":threads,"request_bytes":input,"us":samples})
        );
        Ok(())
    }
    fn verify(&self, expected: &[Edge]) -> Result<()> {
        let q = if self.hydra() {
            cypher("MATCH (a)-[:FOLLOWS]->(b) RETURN a.id AS src,b.id AS dst".into())
        } else {
            format!("SELECT ?src ?dst WHERE {{ GRAPH {GRAPH} {{ ?src {P} ?dst }} }}")
        };
        let data = self.ids(&self.query(&q, true)?.1, &["src", "dst"])?;
        let mut want = expected
            .iter()
            .map(|(s, o)| vec![*s, *o])
            .collect::<Vec<_>>();
        want.sort_unstable();
        ensure!(
            data == want,
            "wrong edge multiset, {} vs {}",
            data.len(),
            want.len()
        );
        println!("{}", json!({"verified_edges":data.len()}));
        Ok(())
    }
    fn read(&self, width: u64, depth: usize, passes: usize) -> Result<()> {
        self.read_query(
            width,
            depth,
            passes,
            &self.path(depth),
            &format!("hop{depth}"),
        )
    }
    fn read_query(
        &self,
        width: u64,
        depth: usize,
        passes: usize,
        q: &str,
        name: &str,
    ) -> Result<()> {
        let wanted = (0..width)
            .map(|n| vec![vertex(depth, n)])
            .collect::<Vec<_>>();

        let samples = observe(name, || {
            let mut samples = vec![];
            for _ in 0..passes {
                let (us, bytes) = self.query(q, true)?;
                ensure!(
                    self.ids(&bytes, &["id"])? == wanted,
                    "incorrect endpoints for depth {depth}"
                );
                samples.push((us, bytes.len()));
            }
            Ok(samples)
        })?;
        println!("{}", json!({"read":name,"rows":width,"us_bytes":samples}));
        Ok(())
    }
}
fn cypher(s: String) -> String {
    json!({"query":s,"cell_id":"cell-0"}).to_string()
}
fn mutations(db: &Db, check: bool) -> Result<()> {
    let mut expected = vec![];
    for (name, start, n, threads) in [
        ("first12", 0, 12, 1),
        ("seq256", 12, 256, 1),
        ("parallel256", 268, 256, 8),
    ] {
        let edges = stage(start, n);
        if !check {
            db.write(
                name,
                &edges.iter().map(|&e| db.insert(&[e])).collect::<Vec<_>>(),
                threads,
            )?;
        }
        expected.extend(edges);
    }
    let mut jobs = vec![];
    for (taken, added) in stage(0, 128).into_iter().zip(stage(524, 128)) {
        jobs.push(db.remove(taken));
        jobs.push(db.insert(&[added]));
    }
    if !check {
        db.write("mixed256", &jobs, 1)?;
    }
    expected.drain(..128);
    expected.extend(stage(524, 128));
    db.verify(&expected)
}
fn main() -> Result<()> {
    let args = env::args().collect::<Vec<_>>();
    ensure!(
        args.len() >= 3,
        "graph_http <sg|hydra|fluree> <write|check|load|read|direct|probe> [width] [batch]"
    );
    let engine = args[1].clone();
    ensure!(matches!(engine.as_str(), "hydra" | "sg" | "fluree"));
    let token = if engine == "hydra" {
        fs::read_to_string("token")?.trim().to_owned()
    } else {
        String::new()
    };
    let db = Db {
        engine,
        token,
        client: Client::builder()
            .timeout(Duration::from_secs(120))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
    };
    let width = args.get(3).map_or(Ok(256), |s| s.parse::<u64>())?;
    let batch = args.get(4).map_or(Ok(1024), |s| s.parse::<usize>())?;
    match args[2].as_str() {
        "write" => mutations(&db, false)?,
        "check" => mutations(&db, true)?,
        "load" => {
            ensure!(
                (1..=1_000_000).contains(&width) && batch > 0,
                "invalid graph width or batch size"
            );
            let jobs = layered(width, 20)
                .chunks(batch)
                .map(|chunk| db.insert(chunk))
                .collect::<Vec<_>>();
            db.write("layered", &jobs, 1)?;
        }
        "read" => {
            for depth in [1, 5, 10, 20] {
                db.read(width, depth, 6)?;
            }
        }
        "direct" if !db.hydra() => db.read_query(width, 1, 6, &db.path(1), "direct")?,
        "direct" => {
            ensure!(db.hydra(), "direct is the Cypher spelling control");
            let q = cypher("MATCH (a {id: 1})-[:FOLLOWS]->(b) RETURN b.id AS id".into());
            db.read_query(width, 1, 6, &q, "direct")?;
            db.read(width, 1, 6)?;
        }
        "probe" => {
            let edges = layered(3, 3);
            db.write("smoke", &[db.insert(&edges)], 1)?;
            db.verify(&edges)?;
            db.read(3, 2, 2)?;
        }
        _ => anyhow::bail!("unknown phase"),
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinct_paths() {
        assert_eq!(
            layered(2, 2),
            vec![
                (1, 1000001),
                (1000001, 2000001),
                (1, 1000002),
                (1000002, 2000002)
            ]
        );
    }

    fn decoder(engine: &str) -> Db {
        Db {
            engine: engine.to_owned(),
            token: String::new(),
            client: Client::new(),
        }
    }

    #[test]
    fn duplicate_endpoints_survive_both_decoders() -> Result<()> {
        let ndjson = br#"{"type":"header","columns":["id"]}
{"type":"row","values":[{"type":"vertex_id","value":7}]}
{"type":"row","values":[{"type":"vertex_id","value":7}]}
{"type":"summary","has_more":false}
"#;
        let bindings=br#"{"results":{"bindings":[{"id":{"type":"uri","value":"urn:v:7"}},{"id":{"type":"uri","value":"urn:v:7"}}]}}"#;
        let expected = vec![vec![7], vec![7]];
        assert_eq!(decoder("hydra").ids(ndjson, &["id"])?, expected);
        assert_eq!(decoder("sg").ids(bindings, &["id"])?, expected);
        Ok(())
    }

    #[test]
    fn reject_partial_or_invalid_streams() {
        let db = decoder("hydra");
        let head = r#"{"type":"header","columns":["id"]}"#;
        for last in [
            "",
            r#"{"type":"summary","has_more":true}"#,
            r#"{"type":"error"}"#,
        ] {
            assert!(
                db.ids(format!("{head}\n{last}").as_bytes(), &["id"])
                    .is_err()
            );
        }
    }

    #[test]
    fn exact_depth_in_both_languages() {
        assert!(decoder("hydra").path(5).contains("FOLLOWS*5..5"));
        assert_eq!(decoder("sg").path(5).matches(P).count(), 5);
    }
}
