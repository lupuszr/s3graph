//! End-to-end checks through the CLI, TCP listener and response body.
use anyhow::{Result, ensure};
use reqwest::blocking::{Client, RequestBuilder, Response};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

struct Server {
    process: Child,
    base: String,
    http: Client,
    dir: TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
impl Server {
    fn start(args: &[&str]) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut process = Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("serve")
            .arg(dir.path())
            .args(["--bind", "127.0.0.1:0"])
            .args(args)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap()).read_line(&mut line)?;
        let base = line
            .trim()
            .strip_prefix("Listening on ")
            .expect("listener address")
            .to_owned();
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            process,
            base,
            http,
            dir,
        })
    }
    fn get(&self, path: &str) -> RequestBuilder {
        self.http.get(format!("{}{path}", self.base))
    }
    fn post(&self, path: &str, media: &str, body: &str) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.base))
            .header("content-type", media)
            .body(body.to_owned())
    }
    fn update(&self, body: &str) -> RequestBuilder {
        self.post("/update", "application/sparql-update", body)
    }
    fn query(&self, body: &str) -> RequestBuilder {
        self.post("/sparql", "application/sparql-query", body)
    }
    fn json(&self, body: &str) -> Result<Value> {
        Ok(serde_json::from_slice(
            &self.query(body).send()?.error_for_status()?.bytes()?,
        )?)
    }
    fn metric(&self, name: &str) -> Result<u64> {
        let key = format!("s3graph_{name} ");
        let body = self.get("/metrics").send()?.error_for_status()?.text()?;
        Ok(body
            .lines()
            .find_map(|s| s.strip_prefix(&key))
            .unwrap()
            .parse()?)
    }
    fn await_idle(&self) -> Result<()> {
        let start = Instant::now();
        while self.metric("active_operations")? > 0 {
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "query did not release its slot"
            );
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

#[test]
fn http_read_strategies_keep_snapshot_results() -> Result<()> {
    let query = "SELECT (MAX(?v) AS ?highest) WHERE {GRAPH <urn:g> { ?s <urn:score> ?v }}";
    for args in [
        &[][..],
        &["--optimize", "none"],
        &["--optimize", "partitions,aggregates"],
    ] {
        let server = Server::start(args)?;
        for score in [2, 11] {
            server
                .update(&format!(
                    "INSERT DATA {{ GRAPH <urn:g> {{ <urn:s> <urn:score> {score} }} }}"
                ))
                .send()?
                .error_for_status()?;
        }
        let old: Value = serde_json::from_slice(
            &server
                .post("/query?version=1", "application/sparql-query", query)
                .send()?
                .error_for_status()?
                .bytes()?,
        )?;
        let latest = server.json(query)?;
        assert_eq!(old["results"]["bindings"][0]["highest"]["value"], "2");
        assert_eq!(latest["results"]["bindings"][0]["highest"]["value"], "11");
    }
    Ok(())
}

#[test]
fn http_protocol_rdf_types_graphs_and_replays() -> Result<()> {
    let s = Server::start(&[])?;
    assert_eq!(s.get("/health").send()?.text()?, "ok\n");
    let add = r#"INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> "Ž+%"@sr ; <urn:n> 42 . } }"#;
    for replay in ["false", "true"] {
        let r = s
            .post("/sparql", "application/sparql-update; charset=UTF-8", add)
            .header("Idempotency-Key", "write-1")
            .send()?;
        assert_eq!(r.status(), 204);
        assert_eq!(r.headers()["x-s3graph-version"], "1");
        assert_eq!(r.headers()["x-s3graph-replayed"], replay);
        assert_eq!(r.headers()["idempotency-key"], "write-1");
    }
    assert_eq!(
        s.update("DROP ALL")
            .header("idempotency-key", "write-1")
            .send()?
            .status(),
        409
    );
    let fixed =
        s.json("SELECT ?name ?n WHERE { GRAPH <urn:g> { ?s <urn:p> ?name ; <urn:n> ?n } }")?;
    let q = "SELECT ?g ?s ?name ?n ?missing WHERE {GRAPH ?g { ?s <urn:p> ?name ; <urn:n> ?n }}";
    let r = s.json(q)?;
    let row = &r["results"]["bindings"][0];
    let fixed_rows = fixed["results"]["bindings"].as_array().unwrap();
    assert_eq!(fixed_rows.len(), 1);
    assert_eq!(fixed_rows[0]["name"], row["name"]);
    assert_eq!(fixed_rows[0]["n"], row["n"]);
    assert_eq!(row["name"]["xml:lang"], "sr");
    assert_eq!(row["name"]["value"], "Ž+%");
    assert_eq!(
        row["n"]["datatype"],
        "http://www.w3.org/2001/XMLSchema#integer"
    );
    assert_eq!(row["g"]["value"], "urn:g");
    assert_eq!(row["s"]["type"], "uri");
    assert!(row.get("missing").is_none());
    let r = s.get("/query?query=ASK+%7B%3Fs+%3Fp+%3Fo%7D").send()?;
    assert_eq!(
        serde_json::from_slice::<Value>(&r.bytes()?)?["boolean"],
        false
    );
    let form = "application/x-www-form-urlencoded";
    assert_eq!(
        s.post(
            "/sparql",
            form,
            "update=INSERT+DATA+%7B%3Curn%3Aa%3E+%3Curn%3Ap%3E+%22a%2Bb%22%7D"
        )
        .send()?
        .status(),
        204
    );
    let r = s
        .post(
            "/sparql",
            form,
            "query=SELECT+%3Fo+WHERE+%7B%3Fs+%3Fp+%3Fo%7D",
        )
        .header("accept", "text/csv;q=0.5, text/tab-separated-values")
        .send()?;
    assert_eq!(r.text()?, "?o\n\"a+b\"\n");
    let r = s
        .query("ASK { ?s ?p ?o }")
        .header("accept", "application/sparql-results+xml")
        .send()?;
    assert!(r.text()?.contains("<boolean>true</boolean>"));
    let graph = s
        .query("CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o VALUES ?v {1 2} }")
        .send()?;
    assert_eq!(graph.headers()["content-type"], "application/n-triples");
    assert_eq!(graph.text()?, "<urn:a> <urn:p> \"a+b\" .\n");
    let modify = "DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:copy> ?o } WHERE { ?s <urn:p> ?o }";
    assert_eq!(s.update(modify).send()?.status(), 204);
    assert_eq!(s.json("ASK { <urn:a> <urn:copy> ?o }")?["boolean"], true);
    assert_eq!(s.json("ASK { <urn:a> <urn:p> ?o }")?["boolean"], false);
    assert_eq!(s.metric("update_replays_total")?, 1);
    assert!(s.metric("metadata_cache_hits_total")? > 0);
    Ok(())
}

#[test]
fn nquads_preserve_graph_scope_and_stream_graph_results() -> Result<()> {
    let s = Server::start(&[])?;
    let doc = r#"<urn:s> <urn:p> "Ž\n\"ika"@sr .
<urn:s> <urn:p> "Ž\n\"ika"@sr <urn:g> .
_:b <urn:id> <urn:one> <urn:g> .
_:b <urn:id> <urn:two> <urn:h> .
"#;
    for replay in ["false", "true"] {
        let r = s
            .post("/update", "application/n-quads; charset=utf-8", doc)
            .header("idempotency-key", "nq")
            .send()?;
        assert_eq!(r.status(), 204);
        assert_eq!(r.headers()["x-s3graph-version"], "1");
        assert_eq!(r.headers()["x-s3graph-replayed"], replay);
        assert_eq!(r.headers()["x-s3graph-retries"], "0");
    }
    let join = "SELECT ?b WHERE { GRAPH <urn:g> { ?b <urn:id> <urn:one> } GRAPH <urn:h> { ?b <urn:id> <urn:two> } }";
    assert_eq!(
        s.json(join)?["results"]["bindings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(s.post("/sparql", "text/n-quads", doc).send()?.status(), 204);
    assert_eq!(
        s.json(join)?["results"]["bindings"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for (query, accept, mime) in [
        (
            "CONSTRUCT { <urn:s> <urn:p> ?o } WHERE { GRAPH <urn:g> { <urn:s> <urn:p> ?o } VALUES ?v { 1 2 } }",
            "application/n-quads, text/n-quads, text/x-nquads",
            "application/n-quads",
        ),
        ("DESCRIBE <urn:s>", "text/x-nquads", "text/x-nquads"),
    ] {
        let r = s
            .query(query)
            .header("accept", accept)
            .send()?
            .error_for_status()?;
        assert_eq!(r.headers()["content-type"], mime);
        let body = r.bytes()?;
        let quads = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads)
            .for_slice(&body)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0].graph_name, oxrdf::GraphName::DefaultGraph);
        assert_eq!(
            quads[0].object,
            oxrdf::Literal::new_language_tagged_literal("Ž\n\"ika", "sr")?.into()
        );
    }
    assert_eq!(
        s.query(join)
            .header("accept", "application/n-quads")
            .send()?
            .status(),
        406
    );
    assert_eq!(
        s.post("/query", "application/n-quads", doc)
            .send()?
            .status(),
        400
    );
    assert_eq!(
        s.update("DROP ALL")
            .header("idempotency-key", "nq")
            .send()?
            .status(),
        409
    );
    assert_eq!(s.metric("update_retries_total")?, 0);
    Ok(())
}

#[test]
fn sparql_dataset_clauses_isolate_swm_graphs_even_in_union_mode() -> Result<()> {
    let s = Server::start(&["--union"])?;
    s.update(
        r#"INSERT DATA {
        <urn:s> <urn:name> "default" .
        GRAPH <urn:alpha> { <urn:s> <urn:name> "Žika"@sr ; <urn:knows> <urn:t> }
        GRAPH <urn:beta> { <urn:s> <urn:name> "Petar"@sr ; <urn:knows> <urn:t> }
        GRAPH <urn:friends> { <urn:t> <urn:name> "Друг"@sr }
    }"#,
    )
    .send()?
    .error_for_status()?;
    let q = "SELECT ?name ?friend ?g FROM <urn:alpha> FROM NAMED <urn:friends>
        WHERE { <urn:s> <urn:name> ?name ; <urn:knows> ?t . GRAPH ?g { ?t <urn:name> ?friend } }";
    let answer = s.json(q)?;
    let rows = answer["results"]["bindings"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"]["value"], "Žika");
    assert_eq!(rows[0]["name"]["xml:lang"], "sr");
    assert_eq!(rows[0]["friend"]["value"], "Друг");
    assert_eq!(rows[0]["g"]["value"], "urn:friends");
    for query in [
        "ASK FROM <urn:alpha> WHERE { GRAPH <urn:alpha> { ?s ?p ?o } }",
        "ASK FROM NAMED <urn:alpha> WHERE { ?s ?p ?o }",
        "ASK FROM <urn:alpha> FROM NAMED <urn:beta> WHERE { GRAPH <urn:alpha> {} }",
        "ASK FROM <urn:missing> WHERE { ?s ?p ?o }",
    ] {
        assert_eq!(s.json(query)?["boolean"], false, "{query}");
    }
    let merged =
        s.json("SELECT ?s FROM <urn:alpha> FROM <urn:beta> WHERE { ?s <urn:knows> ?friend }")?;
    assert_eq!(merged["results"]["bindings"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn nquads_reject_invalid_documents_atomically() -> Result<()> {
    let s = Server::start(&[])?;
    let first = "<urn:s> <urn:p> <urn:o> .\n";
    for tail in ["bad trailing input", "<urn:s> <urn:p> <urn:o> _:graph ."] {
        let r = s
            .post("/sparql", "application/n-quads", &format!("{first}{tail}"))
            .header("idempotency-key", "doc")
            .send()?;
        assert_eq!(r.status(), 400);
        assert_eq!(s.json("ASK { ?s ?p ?o }")?["boolean"], false);
    }
    let r = s
        .post("/update", "application/n-quads", first)
        .header("idempotency-key", "doc")
        .send()?;
    assert_eq!(r.status(), 204);
    assert_eq!(r.headers()["x-s3graph-version"], "1");
    Ok(())
}

#[test]
fn invalid_requests_are_atomic_and_limits_are_explicit() -> Result<()> {
    let s = Server::start(&["--max-request-bytes", "128"])?;
    for (r, status) in [
        (s.get("/sparql?update=DROP+ALL"), 405),
        (s.get("/update"), 405),
        (s.get("/sparql?query=x&query=y"), 400),
        (s.get("/sparql?query=%xx"), 400),
        (s.get("/sparql?query=%ff"), 400),
        (
            s.get("/sparql?query=ASK%7B%7D&default-graph-uri=urn:g"),
            400,
        ),
        (s.query("SELECT BAD"), 400),
        (s.update("INSERT BROKEN"), 400),
        (s.query("ASK {}").header("accept", "text/plain"), 406),
        (s.query("ASK {}").header("accept", "*/*;q=0"), 406),
        (s.post("/sparql", "text/plain", "ASK {}"), 415),
        (
            s.post("/query", "application/sparql-update", "DROP ALL"),
            400,
        ),
        (
            s.update("DROP ALL").header("origin", "https://example.org"),
            403,
        ),
        (s.update(&"x".repeat(129)), 413),
        (
            s.update(
                "INSERT DATA { <urn:a> <urn:p> 1 }; CREATE GRAPH <urn:g>; CREATE GRAPH <urn:g>",
            ),
            409,
        ),
    ] {
        assert_eq!(r.send()?.status(), status);
    }
    let r = s.query("ASK { ?s ?p ?o }").send()?;
    assert_eq!(r.headers()["x-s3graph-version"], "0");
    Ok(())
}

// A VALUES cross product makes a result much larger than the HTTP buffers.
// A client can stop reading after the first row while a writer publishes.
fn slow(s: &Server) -> Result<Response> {
    let input = format!(
        "INSERT DATA {{ <urn:a> <urn:p> \"{}\" . }}",
        "a".repeat(8192)
    );
    s.update(&input).send()?.error_for_status()?;
    large_result(s, "/sparql")
}

fn large_result(s: &Server, path: &str) -> Result<Response> {
    let values = (0..4096)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let r = s
        .post(
            path,
            "application/sparql-query",
            &format!("SELECT ?o ?i WHERE {{ ?s <urn:p> ?o VALUES ?i {{ {values} }} }}"),
        )
        .header("accept", "text/tab-separated-values")
        .header("x-query-id", "slow-1")
        .send()?
        .error_for_status()?;
    assert_eq!(r.headers()["x-query-id"], "slow-1");
    assert_eq!(r.headers()["x-s3graph-version"], "1");
    Ok(r)
}

#[test]
fn stalled_stream_keeps_one_snapshot_across_an_http_commit() -> Result<()> {
    let s = Server::start(&[])?;
    let mut body = BufReader::new(slow(&s)?);
    let mut line = String::new();
    body.read_line(&mut line)?;
    assert_eq!(line, "?o\t?i\n");
    let header_bytes = line.len();
    let r = s
        .update("DELETE WHERE { ?s <urn:p> ?o }")
        .send()?
        .error_for_status()?;
    assert_eq!(r.headers()["x-s3graph-version"], "2");
    assert_eq!(s.json("ASK { ?s <urn:p> ?o }")?["boolean"], false);
    let db = s3graph::tx::Database::local(s.dir.path())?.into_graph_store()?;
    assert!(db.gc(1).is_err());
    let mut rows = 0;
    let mut bytes = 0;
    while {
        line.clear();
        body.read_line(&mut line)? > 0
    } {
        assert!(line.starts_with("\"aaaa"));
        bytes += line.len();
        rows += 1;
    }
    assert_eq!(rows, 4096);
    assert!(bytes > 32 << 20);
    s.await_idle()?;
    // Reopen the same data as an explicitly historical read after the delete.
    let mut historical = large_result(&s, "/query?version=1")?;
    assert!(db.gc(1).is_err());
    assert_eq!(
        std::io::copy(&mut historical, &mut std::io::sink())?,
        (header_bytes + bytes) as u64
    );
    s.await_idle()?;
    db.gc(1)?;
    assert_eq!(
        s.get("/query?version=1&query=ASK%7B%7D").send()?.status(),
        410
    );
    Ok(())
}

#[test]
fn cancellation_and_disconnect_release_blocked_producers() -> Result<()> {
    let s = Server::start(&["--max-concurrent-requests", "1"])?;
    let mut stalled = slow(&s)?;
    assert_eq!(s.query("ASK {}").send()?.status(), 503);
    assert_eq!(
        s.http
            .delete(format!("{}/queries/slow-1", s.base))
            .send()?
            .status(),
        202
    );
    s.await_idle()?;
    assert!(std::io::copy(&mut stalled, &mut std::io::sink()).is_err());
    assert_eq!(s.metric("cancelled_queries_total")?, 1);
    assert_eq!(s.query("ASK {}").send()?.status(), 200);
    let s = Server::start(&[])?;
    let stalled = slow(&s)?;
    assert_eq!(
        s.query("ASK {}")
            .header("x-query-id", "slow-1")
            .send()?
            .status(),
        409
    );
    drop(stalled);
    s.await_idle()?;
    assert_eq!(s.metric("cancelled_queries_total")?, 1);
    Ok(())
}

#[test]
fn query_deadline_cancels_before_first_result() -> Result<()> {
    let s = Server::start(&["--query-timeout-ms", "5"])?;
    let values = "1 ".repeat(40000);
    let r = s
        .query(&format!(
            "SELECT (COUNT(*) AS ?n) WHERE {{ VALUES ?x {{ {values} }} }}"
        ))
        .send()?;
    assert_eq!(r.status(), 504);
    s.await_idle()?;
    assert_eq!(s.metric("query_timeouts_total")?, 1);
    Ok(())
}

#[test]
fn simultaneous_http_writers_publish_distinct_versions() -> Result<()> {
    let s = Server::start(&["--union"])?;
    let start = std::sync::Barrier::new(4);
    let mut versions = thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let (s, start) = (&s, &start);
                scope.spawn(move || -> Result<u64> {
                    let statement =
                        format!("INSERT DATA {{ GRAPH <urn:g{i}> {{ <urn:s{i}> <urn:p> {i} }} }}");
                    start.wait();
                    let response = s.update(&statement).send()?.error_for_status()?;
                    Ok(response.headers()["x-s3graph-version"].to_str()?.parse()?)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Result<Vec<_>>>()
    })?;
    versions.sort();
    assert_eq!(versions, [1, 2, 3, 4]);
    let rows = s.json("SELECT * WHERE { ?s <urn:p> ?i }")?;
    assert_eq!(rows["results"]["bindings"].as_array().unwrap().len(), 4);
    Ok(())
}

#[test]
fn independent_http_increments_observe_every_committed_value() -> Result<()> {
    increments(&["--group-commit", "0"], 0)
}

#[test]
fn default_grouped_http_increments_observe_every_committed_value() -> Result<()> {
    increments(&[], 8)
}

#[test]
fn group_limit_respects_capacity_and_serial_mode() -> Result<()> {
    let capped = Server::start(&["--max-concurrent-requests", "3"])?;
    assert_eq!(capped.metric("group_commit_limit")?, 3);
    let serial = Server::start(&["--group-commit", "1"])?;
    assert_eq!(serial.metric("group_commit_limit")?, 1);
    Ok(())
}

fn increments(options: &[&str], group_limit: u64) -> Result<()> {
    let s = Server::start(options)?;
    assert_eq!(s.metric("group_commit_limit")?, group_limit);
    s.update("INSERT DATA { <urn:s> <urn:p> 0 }")
        .send()?
        .error_for_status()?;
    let start = std::sync::Barrier::new(8);
    let increment = "DELETE { <urn:s> <urn:p> ?n } INSERT { <urn:s> <urn:p> ?next }
                     WHERE { <urn:s> <urn:p> ?n BIND(?n + 1 AS ?next) }";
    let mut versions = Vec::new();
    let mut retries = 0;
    thread::scope(|scope| -> Result<()> {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let (s, start) = (&s, &start);
                scope.spawn(move || {
                    start.wait();
                    s.update(increment)
                        .header("idempotency-key", format!("inc-{i}"))
                        .send()?
                        .error_for_status()
                })
            })
            .collect();
        for handle in handles {
            let r = handle.join().unwrap()?;
            assert_eq!(r.status(), 204);
            let headers = r.headers();
            assert_eq!(headers["x-s3graph-conflicts"], headers["x-s3graph-retries"]);
            retries += headers["x-s3graph-retries"].to_str()?.parse::<u64>()?;
            versions.push(headers["x-s3graph-version"].to_str()?.parse::<u64>()?);
        }
        Ok(())
    })?;
    versions.sort_unstable();
    assert_eq!(versions, (2..=9).collect::<Vec<_>>());
    assert_eq!(s.metric("update_retries_total")?, retries);
    if group_limit > 0 {
        assert_eq!(s.metric("cas_conflicts_total")?, 0);
        assert_eq!(retries, 0);
    }
    let replay = s
        .update(increment)
        .header("idempotency-key", "inc-1")
        .send()?;
    assert_eq!(replay.headers()["x-s3graph-replayed"], "true");
    let result = s.json("SELECT ?n WHERE { <urn:s> <urn:p> ?n }")?;
    let rows = result["results"]["bindings"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["n"]["value"], "8");
    Ok(())
}

#[test]
fn direct_post_and_stream_have_no_implicit_small_limits() -> Result<()> {
    let s = Server::start(&[])?;
    let update = format!(
        "#{}\nINSERT DATA {{ <urn:s> <urn:p> 1 }}",
        "x".repeat(2 << 20)
    );
    assert_eq!(s.update(&update).send()?.status(), 204);
    let values = (0..260)
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let query =
        format!("SELECT ?i ?j WHERE {{ VALUES ?i {{ {values} }} VALUES ?j {{ {values} }} }}");
    let response = s
        .query(&query)
        .header("accept", "text/csv")
        .send()?
        .error_for_status()?;
    let mut lines = BufReader::new(response).lines();
    assert_eq!(lines.next().unwrap()?, "i,j");
    let n = lines.try_fold(0, |n, row| row.map(|_| n + 1))?;
    assert_eq!(n, 67600);
    Ok(())
}

#[test]
fn dashboard_reports_inventory_duplicate_savings_and_process_samples() -> Result<()> {
    let server = Server::start(&[])?;
    for path in ["/", "/ui"] {
        let response = server.get(path).send()?.error_for_status()?;
        assert!(
            response.headers()["content-security-policy"]
                .to_str()?
                .contains("script-src 'self'")
        );
        let html = response.text()?;
        for label in [
            "Writes &amp; RDF data",
            "Resident RAM",
            "CPU usage",
            "Run query",
            "Time travel",
            "Compare with latest",
            "Restore database",
            "/dashboard.js",
        ] {
            assert!(html.contains(label));
        }
    }
    let js = server
        .get("/dashboard.js")
        .send()?
        .error_for_status()?
        .text()?;
    assert!(js.contains("createElementNS") && js.contains("/query"));
    assert_eq!(server.get("/api/activity/2").send()?.status(), 400);
    let insert = "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1,2 } }";
    for _ in 0..2 {
        server.update(insert).send()?.error_for_status()?;
    }
    let read = |path: &str| -> Result<Value> {
        let response = server.get(path).send()?.error_for_status()?;
        assert_eq!(response.headers()["cache-control"], "no-store");
        Ok(serde_json::from_slice(&response.bytes()?)?)
    };
    for minutes in [1, 5, 10] {
        let path = format!("/api/activity/{minutes}");
        let report = read(&path)?;
        assert_eq!(report["version"], 2);
        assert_eq!(report["oldest_version"], 0);
        assert_eq!(report["storage"], "Local");
        assert_eq!(report["total_objects"], 7); // gate, two deltas, cuts and bookmarks
        assert_eq!(report["indexed"], false); // blind deltas use the exact endpoint comparison
        assert_eq!(report["graphs"]["urn:g"]["partial"], false);
        assert_eq!(report["graphs"]["urn:g"]["added"], 2);
        assert_eq!(report["graphs"]["urn:g"]["quads"], 2);
        assert_eq!(report["bins"].as_array().unwrap().len(), 10);
        assert_eq!(read(&path)?, report);
    }
    let last = read("/api/activity/10?end=commit")?;
    assert_eq!(last["version"], 2);
    assert_eq!(last["changes"]["added"], 2);
    assert_eq!(
        server.get("/api/activity/10?end=unknown").send()?.status(),
        400
    );
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let usage = read("/api/resources")?;
        let samples = usage["samples"].as_array().unwrap();
        let skipped = usage["deduplicated_bytes"].as_u64().unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(usage["deduplicated_triples"], 0);
        assert_eq!(server.metric("deduplicated_triples_total")?, 0);
        assert_eq!(skipped, server.metric("deduplicated_bytes_total")?);
        if samples.len() >= 2 {
            assert!(samples[0]["cpu"].is_null());
            assert!(samples.last().unwrap()["cpu"].as_f64().unwrap() >= 0.);
            assert!(samples.last().unwrap()["rss"].as_u64().unwrap() > 0);
            assert!(server.metric("process_resident_memory_bytes")? > 0);
            assert!(
                server
                    .get("/metrics")
                    .send()?
                    .text()?
                    .contains("s3graph_process_cpu_percent ")
            );
            break;
        }
        ensure!(Instant::now() < until, "no process samples");
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[test]
fn dashboard_keeps_graph_iris_distinct_for_scoped_queries() -> Result<()> {
    let server = Server::start(&[])?;
    let names = [
        "urn:catalog:items",
        "urn:catalog:items/_meta",
        "urn:catalog:items/_verifiable_memory/a",
        "urn:catalog:items/_verifiable_memory/b",
        "https://example.org/sales?tag=a&lang=日本語",
    ];
    let mut insert = String::from("INSERT DATA { <urn:x> <urn:p> 0 .");
    for (i, name) in names.iter().enumerate() {
        insert.push_str(&format!(" GRAPH <{name}> {{ <urn:x> <urn:p> {} }}", i + 1));
    }
    insert.push('}');
    server.update(&insert).send()?.error_for_status()?;
    let report: Value = serde_json::from_slice(
        &server
            .get("/api/activity/1")
            .send()?
            .error_for_status()?
            .bytes()?,
    )?;
    let graphs = report["graphs"].as_object().unwrap();
    assert_eq!(graphs.len(), names.len() + 1);
    assert_eq!(graphs[""]["quads"], 1);
    for (i, name) in names.iter().enumerate() {
        assert_eq!(graphs[*name]["added"], 1);
        let select = format!("SELECT ?s ?p ?o WHERE {{ GRAPH <{name}> {{ ?s ?p ?o }} }} LIMIT 25");
        let response = server.json(&select)?;
        let rows = response["results"]["bindings"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["o"]["value"], (i + 1).to_string());
    }
    let doc = server.get("/").send()?.text()?;
    assert!(doc.contains("Filter by graph IRI") && doc.contains("All named graphs"));
    let script = server.get("/dashboard.js").send()?.text()?;
    assert!(!script.contains("did:dkg:") && !script.contains("_verifiable_memory"));
    Ok(())
}

#[test]
fn partial_overlap_across_http_formats() -> Result<()> {
    for (flags, expected) in [
        (&[][..], 3),
        (&["--insert-filter-mib", "2"], 3),
        (&["--insert-filter-mib", "0"], 4),
    ] {
        let server = Server::start(flags)?;
        server
            .update("INSERT DATA {GRAPH <urn:g>{<urn:s> <urn:p> <urn:a>, <urn:b>}}")
            .send()?
            .error_for_status()?;
        server
            .post(
                "/update",
                "application/n-quads",
                "<urn:s> <urn:p> <urn:b> <urn:g> .\n<urn:s> <urn:p> <urn:c> <urn:g> .",
            )
            .send()?
            .error_for_status()?;
        let db = s3graph::tx::Database::local(server.dir.path())?.into_graph_store()?;
        let snapshot = db.read(None)?;
        let c = &snapshot.reader.catalog;
        assert_eq!(
            (0..c.segment_count())
                .flat_map(|i| c.sections(i))
                .map(|s| s.triples)
                .sum::<u64>(),
            expected
        );
    }
    Ok(())
}

#[test]
fn grouped_http_mixed_requests_keep_individual_status_and_keys() -> Result<()> {
    for filter in [None, Some("0"), Some("64")] {
        let mut args = vec!["--group-commit", "4"];
        if let Some(size) = filter {
            args.extend(["--insert-filter-mib", size]);
        }
        let s = Server::start(&args)?;
        let seed = "INSERT DATA { <urn:s> <urn:p> 1 }";
        let jobs = [
            ("a", "application/sparql-update", seed, 204),
            ("b", "application/n-quads", "<urn:s> <urn:p> <urn:b> .", 204),
            (
                "syntax",
                "application/sparql-update",
                "INSERT DATA { ?oops",
                400,
            ),
            ("invalid", "application/n-quads", "bad", 400),
            ("a", "application/sparql-update", seed, 204),
        ];
        let gate = std::sync::Barrier::new(jobs.len());
        let mut versions = Vec::new();
        thread::scope(|scope| -> Result<()> {
            let tasks = jobs
                .into_iter()
                .map(|(key, mime, body, code)| {
                    let (s, gate) = (&s, &gate);
                    scope.spawn(move || -> Result<_> {
                        gate.wait();
                        let res = s
                            .post("/update", mime, body)
                            .header("idempotency-key", key)
                            .send()?;
                        assert_eq!(res.status(), code);
                        assert_eq!(res.headers()["idempotency-key"], key);
                        Ok(res)
                    })
                })
                .collect::<Vec<_>>();
            for task in tasks {
                let res = task.join().unwrap()?;
                if res.status() == 204 && res.headers()["x-s3graph-replayed"] == "false" {
                    versions.push(
                        res.headers()["x-s3graph-version"]
                            .to_str()?
                            .parse::<u64>()?,
                    );
                }
            }
            Ok(())
        })?;
        versions.sort();
        assert_eq!(versions, [1, 2]);
        assert_eq!(s.metric("update_replays_total")?, 1);
        assert_eq!(s.metric("cas_conflicts_total")?, 0);
        assert!((1..=2).contains(&s.metric("head_puts_total")?));
        assert_eq!(
            s.update("CLEAR ALL")
                .header("idempotency-key", "a")
                .send()?
                .status(),
            409
        );
        assert_eq!(
            s.json("SELECT * WHERE { ?s ?p ?o }")?["results"]["bindings"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    Ok(())
}

#[test]
fn shared_reads_keep_rows_and_fresh_snapshots() -> Result<()> {
    let server = Server::start(&[
        "--rdf-cache-mib",
        "1",
        "--singleflight",
        "--shared-prefetch-pool",
        "--no-read-diagnostics",
    ])?;
    server
        .update("INSERT DATA { <urn:s> <urn:p> 1,2 }")
        .send()?
        .error_for_status()?;
    let q = "SELECT * WHERE { ?s ?p ?o } ORDER BY ?o";
    let first = server.json(q)?;
    assert_eq!(first["results"]["bindings"].as_array().unwrap().len(), 2);
    let reads = server.metric("rdf_reads_total")?;
    assert_eq!(server.json(q)?, first);
    server.await_idle()?;
    assert_eq!(server.metric("rdf_reads_total")?, reads);
    assert!(server.metric("rdf_cache_hits_total")? > 0);
    assert!(server.metric("rdf_cache_bytes")? <= 1 << 20);
    assert_eq!(server.metric("catalog_cache_hits_total")?, 1);
    assert_eq!(server.metric("result_rows_total")?, 4);
    server
        .update("DELETE DATA { <urn:s> <urn:p> 2 }")
        .send()?
        .error_for_status()?;
    assert_eq!(
        server.json(q)?["results"]["bindings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    server.await_idle()?;
    assert_eq!(server.metric("result_rows_total")?, 5);
    assert_eq!(server.metric("catalog_cache_hits_total")?, 1);
    Ok(())
}

#[test]
fn read_memory_defaults_and_explicit_opt_out() -> Result<()> {
    for (args, enabled) in [
        (&[][..], true),
        (
            &[
                "--indexed-counts=false",
                "--compact-seen=false",
                "--catalog-cache-mib",
                "0",
                "--decoded-cache-mib",
                "0",
            ][..],
            false,
        ),
    ] {
        let server = Server::start(args)?;
        server
            .update("INSERT DATA { <urn:s> <urn:p> 1,2 }")
            .send()?
            .error_for_status()?;
        let count = server.json("SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }")?;
        assert_eq!(count["results"]["bindings"][0]["n"]["value"], "2");
        assert_eq!(server.metric("indexed_counts_total")?, u64::from(enabled));
        for _ in 0..2 {
            assert_eq!(
                server.json("SELECT * WHERE { ?s ?p ?o }")?["results"]["bindings"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }
        assert_eq!(server.metric("decoded_hits_total")? > 0, enabled);
        assert_eq!(server.metric("catalog_cache_hits_total")? > 0, enabled);
        assert_eq!(server.metric("catalog_cache_bytes")? > 0, enabled);
        assert_eq!(server.metric("workspace_peak_bytes")?, 0);
    }
    Ok(())
}

fn large_document(nquads: bool) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    if !nquads {
        text.push_str("INSERT DATA { GRAPH <urn:g> {\n");
    }
    let suffix = if nquads { " <urn:g>" } else { "" };
    let long = "ž.".repeat(8200);
    for i in 0..24 {
        writeln!(text, "_:b <urn:p> \"{long}{i}\"@sr{suffix} .").unwrap();
    }
    if !nquads {
        text.push_str("} }");
    }
    text
}

#[test]
fn streamed_uploads_share_receipts_across_transfer_encodings() -> Result<()> {
    use reqwest::blocking::Body;
    use std::io::Cursor;
    for args in [
        vec![],
        vec!["--group-commit", "0", "--insert-filter-mib", "8"],
        vec!["--insert-filter-mib", "0"],
    ] {
        let s = Server::start(&args)?;
        for (i, media) in ["application/n-quads", "application/sparql-update"]
            .into_iter()
            .enumerate()
        {
            let text = large_document(i == 0);
            for replay in [false, true] {
                let req = s
                    .post("/update", media, "")
                    .header("idempotency-key", format!("large-{i}"));
                let res = if replay == (i == 0) {
                    req.body(Body::new(Cursor::new(text.clone()))).send()?
                } else {
                    req.body(text.clone()).send()?
                };
                assert_eq!(res.status(), 204);
                assert_eq!(res.headers()["x-s3graph-replayed"], replay.to_string());
                assert_eq!(res.headers()["x-s3graph-version"], (i + 1).to_string());
            }
            assert_eq!(
                s.post("/update", media, &format!("{text} "))
                    .header("idempotency-key", format!("large-{i}"))
                    .send()?
                    .status(),
                409
            );
        }
        let count = s.json("SELECT (COUNT(*) AS ?n) (COUNT(DISTINCT ?s) AS ?b) WHERE { GRAPH <urn:g> { ?s ?p ?o } }")?;
        assert_eq!(count["results"]["bindings"][0]["n"]["value"], "48");
        assert_eq!(count["results"]["bindings"][0]["b"]["value"], "2");
    }
    Ok(())
}

#[test]
fn rejected_or_disconnected_stream_never_publishes_a_prefix() -> Result<()> {
    use std::io::{Cursor, Write};
    use std::net::{Shutdown, TcpStream};
    let text = large_document(false);
    let s = Server::start(&["--max-request-bytes", &(text.len() + 512).to_string()])?;
    let mut conn = TcpStream::connect(s.base.strip_prefix("http://").unwrap())?;
    write!(
        conn,
        "POST /update HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/sparql-update\r\nContent-Length: {}\r\n\r\n{text}",
        text.len() + 1
    )?;
    conn.shutdown(Shutdown::Write)?;
    std::io::copy(&mut conn, &mut std::io::sink())?;
    let chunked = reqwest::blocking::Body::new(Cursor::new(format!("{text}{}", " ".repeat(1024))));
    assert_eq!(s.update("").body(chunked).send()?.status(), 413);
    assert_eq!(s.update(&format!("{text} BAD")).send()?.status(), 400);
    assert_eq!(
        s.post(
            "/update",
            "application/n-quads",
            &format!("{}BAD", large_document(true))
        )
        .send()?
        .status(),
        400
    );
    s.await_idle()?;
    assert_eq!(s.json("ASK { GRAPH ?g { ?s ?p ?o } }")?["boolean"], false);
    let res = s.update(&format!("{text}; CLEAR GRAPH <urn:g>")).send()?;
    assert_eq!(res.status(), 204);
    assert_eq!(res.headers()["x-s3graph-version"], "1");
    assert_eq!(s.json("ASK { GRAPH ?g { ?s ?p ?o } }")?["boolean"], false);
    Ok(())
}

#[test]
fn utf8_split_at_parser_chunk_boundary_keeps_all_graphs() -> Result<()> {
    use std::io::Cursor;
    let s = Server::start(&[])?;
    let mut text =
        String::from("PREFIX ex: <urn:ex:> INSERT DATA { _:b ex:p \"first\" . GRAPH ex:g {\n");
    // Put the first byte of ž at the end of the ninth 64 KiB window.
    let token = "_:b ex:q \"";
    while text.len() + token.len() + 8_100 < (9 << 16) {
        text.push_str(&format!("#{}\n", "x".repeat(7_980)));
        text.push_str("_:b ex:q 1 .\n");
    }
    text.push_str(&" ".repeat((9 << 16) - 1 - text.len() - token.len()));
    text.push_str(token);
    text.push_str("ž\"@sr ; ex:ok true . } }");
    let request = reqwest::blocking::Body::new(Cursor::new(text));
    assert_eq!(s.update("").body(request).send()?.status(), 204);
    assert_eq!(
        s.json(
            r#"PREFIX ex: <urn:ex:> ASK {
        ?s ex:p "first" . GRAPH ex:g { ?s ex:q "ž"@sr ; ex:ok true }
    }"#
        )?["boolean"],
        true
    );
    Ok(())
}

#[test]
fn historical_get_post_and_forms_resolve_the_same_pinned_commit() -> Result<()> {
    let s = Server::start(&["--rdf-cache-mib", "4"])?;
    let ask = "ASK { GRAPH <urn:g> { ?s ?p ?o } }";
    let empty = s.query(ask).send()?.error_for_status()?;
    assert_eq!(empty.headers()["x-s3graph-version"], "0");
    assert!(!empty.headers().contains_key("x-s3graph-timestamp"));
    s.update("INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }")
        .send()?
        .error_for_status()?;
    let first = s.query(ask).send()?.error_for_status()?;
    let stamp = first.headers()["x-s3graph-timestamp"].to_str()?.to_owned();
    let time = chrono::DateTime::parse_from_rfc3339(&stamp)?;
    assert_eq!(
        stamp,
        time.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
    );
    s.update("DROP GRAPH <urn:g>").send()?.error_for_status()?;
    assert_eq!(s.json(ask)?["boolean"], false);

    let form = "application/x-www-form-urlencoded";
    let sparql = "application/sparql-query";
    let encoded = "query=ASK+%7B+GRAPH+%3Curn%3Ag%3E+%7B+%3Fs+%3Fp+%3Fo+%7D+%7D";
    for request in [
        s.get(&format!("/query?version=1&{encoded}")),
        s.get(&format!("/sparql?{encoded}&at={stamp}")),
        s.post("/query?version=1", sparql, ask),
        s.post(
            &format!("/sparql?at={}", stamp.replace('Z', "%2B00%3A00")),
            sparql,
            ask,
        ),
        s.post("/sparql?version=1", form, encoded),
        s.post("/query", form, &format!("{encoded}&at={stamp}")),
    ] {
        let r = request.send()?.error_for_status()?;
        assert_eq!(r.headers()["x-s3graph-version"], "1");
        assert_eq!(r.headers()["x-s3graph-timestamp"], stamp);
        assert_eq!(r.headers()["cache-control"], "no-store");
        assert_eq!(
            serde_json::from_slice::<Value>(&r.bytes()?)?["boolean"],
            true
        );
    }
    let before = (time - chrono::Duration::microseconds(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    for selector in ["version=0".to_owned(), format!("at={before}")] {
        let r = s
            .post(&format!("/query?{selector}"), sparql, ask)
            .send()?
            .error_for_status()?;
        assert_eq!(r.headers()["x-s3graph-version"], "0");
        assert!(!r.headers().contains_key("x-s3graph-timestamp"));
    }
    let count = "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:g> { ?s ?p ?o } }";
    for (version, n) in [(1, "1"), (2, "0")] {
        let r = s
            .post(&format!("/query?version={version}"), sparql, count)
            .send()?
            .error_for_status()?;
        assert_eq!(
            serde_json::from_slice::<Value>(&r.bytes()?)?["results"]["bindings"][0]["n"]["value"],
            n
        );
    }
    let graph = "CONSTRUCT { ?s ?p ?o } WHERE { GRAPH <urn:g> { ?s ?p ?o } }";
    let r = s
        .post("/query?version=1", sparql, graph)
        .send()?
        .error_for_status()?;
    assert!(r.text()?.contains("<urn:s> <urn:p>"));
    assert_eq!(s.query(graph).send()?.error_for_status()?.text()?, "");
    assert_eq!(
        s.post("/query?version=3", sparql, ask).send()?.status(),
        404
    );
    s.await_idle()?;
    s3graph::tx::Database::local(s.dir.path())?
        .into_graph_store()?
        .gc(1)?;
    for sel in [
        "version=0".to_owned(),
        "version=1".to_owned(),
        format!("at={stamp}"),
    ] {
        assert_eq!(
            s.post(&format!("/query?{sel}"), sparql, ask)
                .send()?
                .status(),
            410
        );
    }
    assert_eq!(s.get("/api/diff?from=1").send()?.status(), 410);
    assert_eq!(s.json(ask)?["boolean"], false);
    Ok(())
}

#[test]
fn selectors_reject_ambiguous_reads_and_all_writes() -> Result<()> {
    let s = Server::start(&[])?;
    for selector in [
        "version=",
        "version=-1",
        "version=1.0",
        "version=18446744073709551616",
        "at=not-a-date",
        "at=1969-12-31T12:00:00Z",
        "at=2026-01-01T10:00:00",
        "version=1&version=1",
        "version=0&at=2026-01-01T10:00:00Z",
        "at=2026-01-01T10:00:00Z&at=2026-01-01T10:00:01Z",
        "typo=1",
    ] {
        assert_eq!(
            s.get(&format!("/query?query=ASK%7B%7D&{selector}"))
                .send()?
                .status(),
            400,
            "{selector}"
        );
    }
    let form = "application/x-www-form-urlencoded";
    for request in [
        s.post("/sparql?version=0", form, "query=ASK%7B%7D&version=0"),
        s.post("/sparql?query=ASK%7B%7D", form, "query=ASK%7B%7D"),
        s.post("/sparql?version=0", "application/sparql-update", "DROP ALL"),
        s.post(
            "/update?at=2026-01-01T10:00:00Z",
            "application/n-quads",
            "<urn:s> <urn:p> <urn:o> .",
        ),
        s.post("/sparql", form, "version=0&update=CLEAR+ALL"),
    ] {
        assert_eq!(request.send()?.status(), 400);
    }
    assert_eq!(s.metric("updates_total")?, 0);
    assert_eq!(
        s.query("ASK {}").send()?.headers()["x-s3graph-version"],
        "0"
    );
    Ok(())
}

#[test]
fn http_diff_and_guarded_restore_check_head_and_replay_receipts() -> Result<()> {
    let s = Server::start(&[])?;
    let restore = |args: &str| s.http.post(format!("{}/api/restore?{args}", s.base));
    let args = "version=1&expected=2";
    let attempt = || restore(args).header("idempotency-key", "restore-v1");
    s.update("INSERT DATA { <urn:a> <urn:p> 1 }")
        .send()?
        .error_for_status()?;
    s.update("CREATE GRAPH <urn:empty>; INSERT DATA { <urn:b> <urn:p> 2 }")
        .send()?
        .error_for_status()?;
    let diff = |path: &str| -> Result<Value> {
        Ok(serde_json::from_slice(
            &s.get(path).send()?.error_for_status()?.bytes()?,
        )?)
    };
    let delta = diff("/api/diff?from=1")?;
    assert_eq!(delta, diff("/api/diff?to=2&from=1")?);
    assert_eq!(delta["to"], 2);
    assert_eq!(delta["created_graphs"][0], "urn:empty");
    assert!(delta["added"][0].as_str().unwrap().starts_with("<urn:b>"));
    assert_eq!(s.get("/api/diff?from=1&from=2").send()?.status(), 400);
    assert_eq!(
        s.get("/api/restore?version=1&expected=2").send()?.status(),
        405
    );
    assert_eq!(restore(args).send()?.status(), 400);
    assert_eq!(attempt().body("unexpected").send()?.status(), 400);
    assert_eq!(
        attempt()
            .header("origin", "https://example.org")
            .send()?
            .status(),
        403
    );
    assert_eq!(
        restore("version=1")
            .header("idempotency-key", "missing")
            .send()?
            .status(),
        400
    );
    s.update("INSERT DATA { <urn:c> <urn:p> 3 }")
        .send()?
        .error_for_status()?;
    assert_eq!(attempt().send()?.status(), 409);
    assert_eq!(s.json("ASK { <urn:c> ?p ?o }")?["boolean"], true);
    let reviewed = || restore("version=1&expected=3").header("idempotency-key", "reviewed");
    let ok = reviewed().send()?.error_for_status()?;
    assert_eq!(ok.status(), 204);
    assert_eq!(ok.headers()["x-s3graph-version"], "4");
    assert_eq!(ok.headers()["x-s3graph-replayed"], "false");
    assert_eq!(s.json("ASK { <urn:c> ?p ?o }")?["boolean"], false);
    let same = diff("/api/diff?from=1&to=4")?;
    for key in ["added", "removed", "created_graphs", "dropped_graphs"] {
        assert!(same[key].as_array().unwrap().is_empty());
    }
    s.update("INSERT DATA { <urn:d> <urn:p> 4 }")
        .send()?
        .error_for_status()?;
    s.await_idle()?;
    s3graph::tx::Database::local(s.dir.path())?
        .into_graph_store()?
        .gc(1)?;
    let replay = reviewed().send()?.error_for_status()?;
    assert_eq!(replay.headers()["x-s3graph-replayed"], "true");
    assert_eq!(replay.headers()["x-s3graph-version"], "4");
    assert_eq!(
        restore("version=1&expected=5")
            .header("idempotency-key", "reviewed")
            .send()?
            .status(),
        409
    );
    assert_eq!(
        restore("version=1&expected=5")
            .header("idempotency-key", "expired")
            .send()?
            .status(),
        410
    );
    assert_eq!(s.json("ASK { <urn:d> ?p ?o }")?["boolean"], true);
    Ok(())
}

#[test]
fn triple_projection_cli_and_http_share_the_pinned_graph() -> Result<()> {
    let v = tempfile::NamedTempFile::new()?;
    let data = include_str!("../examples/projection/people.ru");
    let q = include_str!("../examples/projection/trips.rq");
    let dir = tempfile::tempdir()?;
    let db = s3graph::tx::Database::local(dir.path())?;
    db.update("seed", data)?;
    let snapshot = db.snapshot(None)?;
    let mut vectors =
        serde_json::json!({"model":"http-r1","dimensions":2,"vectors":{"Pera went to work":[1,0]}});
    for entry in snapshot.triple_contexts("urn:people", &snapshot, "urn:movement")? {
        let value = if entry.statement.predicate.as_str() == "urn:R3" {
            [1, 0]
        } else {
            [0, 1]
        };
        vectors["vectors"][entry.text] = serde_json::json!(value);
    }
    vectors["vectors"]["Pera je otišao na posao"] = serde_json::json!([1, 0]);
    vectors["vectors"]["person je otišao na posao"] = serde_json::json!([0, 1]);
    serde_json::to_writer(v.as_file(), &vectors)?;
    let args = ["--vectors", v.path().to_str().unwrap()];
    let server = Server::start(&args)?;
    server.update(data).send()?.error_for_status()?;
    let out = Command::new(env!("CARGO_BIN_EXE_s3graph"))
        .arg("tx")
        .arg(server.dir.path())
        .args(args)
        .args([
            "projection",
            "create",
            "urn:trips",
            "--graph",
            "urn:people",
            "--ontology",
            "urn:movement",
            "--ontology-version",
            "1",
            "--model",
            "http-r1",
            "--id",
            "build",
        ])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result = server.json(q)?;
    let bindings = result["results"]["bindings"].as_array().unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0]["trip"]["value"], "urn:e1");
    assert_eq!(
        bindings[0]["context"]["value"],
        "Pera went to Acme. Pera's employer is Acme."
    );
    let scoped = include_str!("../examples/projection/scoped.rq");
    assert_eq!(server.json(scoped)?, result);
    // Use the same HTTP query endpoint as the dashboard, including plan replay.
    let qa = server.json(
        r#"PREFIX vec: <urn:s3graph:vector:>
      SELECT ?answer ?plan WHERE {
        SERVICE vec:answer { ?answer vec:projection <urn:trips> ;
          vec:query "Pera went to work" ; vec:plan ?plan . }
      }"#,
    )?;
    let results = qa["results"]["bindings"].as_array().unwrap();
    assert!(!results.is_empty());
    let plan = results[0]["plan"]["value"].as_str().unwrap();
    assert!(plan.contains("GRAPH <urn:people>"));
    let replay = server.json(plan)?;
    let bindings = replay["results"]["bindings"].as_array().unwrap();
    assert_eq!(bindings.len(), results.len());
    assert!(
        results
            .iter()
            .all(|v| bindings.iter().any(|r| r["answer"] == v["answer"]))
    );
    // The service is already running. Publish the extra concept rows in
    // a new snapshot with a separate passage-side provider.
    let passage = tempfile::NamedTempFile::new()?;
    let binding = s3graph::tx::Database::local(server.dir.path())?
        .into_graph_store()?
        .read(None)?;
    for text in binding.projection_concepts("urn:trips")?.values() {
        vectors["vectors"][text] = serde_json::json!([0, 1]);
    }
    serde_json::to_writer(passage.as_file(), &vectors)?;
    let out = Command::new(env!("CARGO_BIN_EXE_s3graph"))
        .arg("tx")
        .arg(server.dir.path())
        .arg("--vectors")
        .arg(passage.path())
        .args(["projection", "ground", "urn:trips", "--id", "ground"])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let automatic = include_str!("../examples/projection/grounded.rq");
    let live = server.json(automatic)?;
    let ids: Vec<_> = live["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .take(2)
        .map(|row| row["s"]["value"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["urn:e0", "urn:e1"]);
    let explicit = automatic.replace("vec:topK 5", "vec:candidates vec:grounded ; vec:topK 5");
    assert_eq!(server.json(&explicit)?, live);
    assert_eq!(binding.projections()?[0].concepts, 0);
    let masked = include_str!("../examples/projection/masked.rq");
    let masked_live = server.json(masked)?;
    let normalized = masked
        .replace("Pera je otišao na posao", "Pera je otišao na posao?")
        .replace(
            "vec:topK",
            "vec:normalization vec:stripQuestionMark ; vec:topK",
        );
    assert_eq!(server.json(&normalized)?, masked_live);
    assert_eq!(
        masked_live["results"]["bindings"][0]["p"]["value"],
        "urn:R3"
    );
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("tx")
            .arg(server.dir.path())
            .arg("--vectors")
            .arg(v.path())
            .arg("projection")
            .args(args)
            .output()
    };
    let mask = cli(&["mask", "urn:trips", "Pera je otišao na posao"])?;
    ensure!(
        mask.status.success(),
        "{}",
        String::from_utf8_lossy(&mask.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&mask.stdout)?,
        "person je otišao na posao"
    );
    let hits = cli(&[
        "search",
        "urn:trips",
        "Pera je otišao na posao",
        "--candidates",
        "masked",
    ])?;
    ensure!(
        hits.status.success(),
        "{}",
        String::from_utf8_lossy(&hits.stderr)
    );
    let hits = serde_json::from_slice::<Value>(&hits.stdout)?;
    assert_eq!(hits[0]["statement"]["predicate"], "<urn:R3>");
    let stripped = cli(&[
        "search",
        "urn:trips",
        "Pera je otišao na posao?",
        "--candidates",
        "masked",
        "--normalization",
        "strip-question-mark",
    ])?;
    ensure!(
        stripped.status.success(),
        "{}",
        String::from_utf8_lossy(&stripped.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&stripped.stdout)?, hits);
    server
        .update("CLEAR GRAPH <urn:people>")
        .send()?
        .error_for_status()?;
    assert_eq!(
        server.json(q)?["results"]["bindings"],
        serde_json::json!([])
    );
    assert_eq!(
        server.json(scoped)?["results"]["bindings"],
        serde_json::json!([])
    );
    assert_eq!(
        server.json(automatic)?["results"]["bindings"],
        serde_json::json!([])
    );
    assert_eq!(
        server.json(masked)?["results"]["bindings"],
        serde_json::json!([])
    );
    let old = server
        .post("/query?version=3", "application/sparql-query", masked)
        .send()?
        .error_for_status()?;
    assert_eq!(serde_json::from_slice::<Value>(&old.bytes()?)?, masked_live);
    let old = server
        .post("/query?version=3", "application/sparql-query", &normalized)
        .send()?
        .error_for_status()?;
    assert_eq!(serde_json::from_slice::<Value>(&old.bytes()?)?, masked_live);
    let old = server
        .post("/query?version=3", "application/sparql-query", automatic)
        .send()?
        .error_for_status()?;
    assert_eq!(serde_json::from_slice::<Value>(&old.bytes()?)?, live);
    let old = server
        .post("/query?version=2", "application/sparql-query", scoped)
        .send()?
        .error_for_status()?;
    assert_eq!(serde_json::from_slice::<Value>(&old.bytes()?)?, result);
    let r = server
        .post("/query?version=2", "application/sparql-query", q)
        .send()?
        .error_for_status()?;
    assert_eq!(serde_json::from_slice::<Value>(&r.bytes()?)?, result);
    Ok(())
}

#[test]
fn read_reuse_preserves_explicit_datasets_and_pinned_versions() -> Result<()> {
    let s = Server::start(&[
        "--fast-json",
        "--verify-ibf-once",
        "--query-cache-mib",
        "1",
        "--dictionary-cache-mib",
        "1",
    ])?;
    s.update(
        r#"INSERT DATA {
        GRAPH <urn:g> { <urn:a> <urn:p> "old"@en, "keep"@en }
        GRAPH <urn:h> { <urn:b> <urn:p> "unrelated"@en }
    }"#,
    )
    .send()?
    .error_for_status()?;
    let query = "SELECT ?g ?o FROM NAMED <urn:g> WHERE { GRAPH ?g { ?s <urn:p> ?o } } ORDER BY ?o";
    let a = s.json(query)?;
    assert_eq!(a["results"]["bindings"].as_array().unwrap().len(), 2);
    assert_eq!(s.json(query)?, a);
    assert_eq!(s.metric("query_cache_hits_total")?, 1);
    assert!(s.metric("dictionary_cache_hits_total")? > 0);
    assert_eq!(
        s.json(&query.replace("urn:g", "urn:h"))?["results"]["bindings"][0]["o"]["value"],
        "unrelated"
    );
    assert_eq!(s.metric("query_cache_hits_total")?, 1);
    s.update(
        r#"DELETE DATA { GRAPH <urn:g> { <urn:a> <urn:p> "old"@en } };
        INSERT DATA { GRAPH <urn:g> { <urn:c> <urn:p> "new"@en } }"#,
    )
    .send()?
    .error_for_status()?;
    let b = s.json(query)?;
    assert_eq!(b["results"]["bindings"].as_array().unwrap().len(), 2);
    assert_eq!(b["results"]["bindings"][1]["o"]["value"], "new");
    let old: Value = serde_json::from_slice(
        &s.post("/query?version=1", "application/sparql-query", query)
            .send()?
            .error_for_status()?
            .bytes()?,
    )?;
    assert_eq!(old, a);
    assert_eq!(s.json(query)?, b);
    assert_eq!(s.metric("query_cache_hits_total")?, 4);
    let tsv = s
        .query(query)
        .header("accept", "text/tab-separated-values")
        .send()?
        .error_for_status()?
        .text()?;
    assert!(tsv.starts_with("?g\t?o"));
    assert!(tsv.contains("new"));
    Ok(())
}

#[test]
fn server_defaults_reuse_queries_without_retaining_dictionary_roots() -> Result<()> {
    let q = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    let mut reference = None;
    for (flags, enabled) in [
        (&[][..], true),
        (
            &[
                "--query-cache-mib=0",
                "--verify-ibf-once=false",
                "--fast-json=false",
                "--tcp-nodelay=false",
            ][..],
            false,
        ),
    ] {
        let s = Server::start(flags)?;
        s.update(r#"INSERT DATA { <urn:s> <urn:p> "Ž"@sr }"#)
            .send()?
            .error_for_status()?;
        let answer = s.json(q)?;
        assert_eq!(answer["results"]["bindings"][0]["o"]["value"], "Ž");
        assert_eq!(reference.get_or_insert_with(|| answer.clone()), &answer);
        assert_eq!(s.json(q)?, answer);
        assert_eq!(s.metric("query_cache_hits_total")?, u64::from(enabled));
        assert_eq!(s.metric("query_cache_bytes")? > 0, enabled);
        assert_eq!(s.metric("dictionary_cache_bytes")?, 0);
        assert_eq!(s.metric("dictionary_cache_hits_total")?, 0);
    }
    Ok(())
}

#[test]
fn atomic_sparql_documents_have_one_version_and_one_receipt() -> Result<()> {
    let media = "application/vnd.s3graph.sparql-batch+json";
    for group in ["0", "8"] {
        let s = Server::start(&["--group-commit", group])?;
        let submit = |id: &str, body: &str| {
            s.post("/update", media, body)
                .header("idempotency-key", id)
                .send()
        };
        let batch = r#"["PREFIX ex: <urn:a:> INSERT DATA { ex:s ex:p 1 }","PREFIX ex: <urn:b:> INSERT { ex:s ex:q ?o } WHERE { <urn:a:s> <urn:a:p> ?o }"]"#;
        for _ in 0..2 {
            let r = submit("one", batch)?;
            assert_eq!(r.status(), 204);
            assert_eq!(r.headers()["x-s3graph-version"], "1");
        }
        assert_eq!(s.json("ASK { <urn:b:s> <urn:b:q> 1 }")?["boolean"], true);
        assert_eq!(submit("one", r#"["CLEAR ALL"]"#)?.status(), 409);
        for bad in ["[]", "[1]", r#"[""]"#, r#"["CLEAR ALL","INVALID"]"#] {
            assert_eq!(submit("bad", bad)?.status(), 400);
        }
        assert_eq!(s.post("/query", media, batch).send()?.status(), 400);
        assert_eq!(
            s.post("/update?version=1", media, batch).send()?.status(),
            400
        );
        assert_eq!(
            submit("fail", r#"["CLEAR ALL","DROP GRAPH <urn:absent>"]"#)?.status(),
            409
        );
        assert_eq!(s.json("ASK { <urn:a:s> <urn:a:p> 1 }")?["boolean"], true);
        assert_eq!(
            submit("two", r#"["CLEAR ALL"]"#)?.headers()["x-s3graph-version"],
            "2"
        );
    }
    Ok(())
}

fn pending_update(s: &Server, length: Option<usize>) -> Result<std::net::TcpStream> {
    use std::io::Write;
    let mut stream = std::net::TcpStream::connect(s.base.trim_start_matches("http://"))?;
    let framing = match length {
        Some(n) => format!("Content-Length: {n}"),
        None => "Transfer-Encoding: chunked".to_owned(),
    };
    write!(
        stream,
        "POST /update HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/sparql-update\r\n{framing}\r\nConnection: close\r\n\r\n"
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    Ok(stream)
}

fn await_metric(s: &Server, name: &str, value: u64) -> Result<()> {
    let start = Instant::now();
    while s.metric(name)? != value {
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "expected {name} = {value}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn queued_uploads_leave_a_query_slot_and_publish_once() -> Result<()> {
    use std::io::Write;
    let s = Server::start(&[
        "--max-concurrent-requests=2",
        "--read-reserve=1",
        "--write-queue=1",
        "--write-budget-mib=1",
        "--pin-owner",
    ])?;
    let add = "INSERT DATA { <urn:x> <urn:p> 1 }";
    let mut first = pending_update(&s, Some(add.len()))?;
    await_metric(&s, "active_operations", 1)?;
    let second = s
        .update("INSERT DATA { <urn:y> <urn:p> 2 }")
        .header("idempotency-key", "two");
    let join = thread::spawn(move || second.send());
    await_metric(&s, "queued_writes", 1)?;
    assert_eq!(s.update(add).send()?.status(), 503);
    assert_eq!(s.json("ASK { ?s ?p ?o }")?["boolean"], false);
    first.write_all(add.as_bytes())?;
    let mut status = String::new();
    BufReader::new(first).read_line(&mut status)?;
    assert!(status.starts_with("HTTP/1.1 204"), "{status}");
    let r = join.join().unwrap()?;
    assert_eq!(r.status(), 204);
    assert_eq!(r.headers()["x-s3graph-version"], "2");
    assert_eq!(
        s.json("ASK { <urn:x> <urn:p> 1 . <urn:y> <urn:p> 2 }")?["boolean"],
        true
    );
    assert_eq!(s.metric("peak_queued_writes")?, 1);
    await_metric(&s, "queued_writes", 0)?;
    await_metric(&s, "write_reserved_bytes", 0)
}

#[test]
fn default_write_budget_queues_large_uploads_without_limiting_their_size() -> Result<()> {
    let s = Server::start(&[])?;
    let size = (8 << 20) + 1;
    let stalled = pending_update(&s, Some(size))?;
    await_metric(&s, "write_reserved_bytes", 8 << 20)?;
    let next = s.update("INSERT DATA { <urn:small> <urn:p> 1 }");
    let join = thread::spawn(move || next.send());
    await_metric(&s, "queued_writes", 1)?;
    assert_eq!(s.json("ASK {}")?["boolean"], true);
    drop(stalled);
    assert_eq!(join.join().unwrap()?.status(), 204);
    await_metric(&s, "queued_writes", 0)?;

    for chunked in [false, true] {
        let mut data = vec![b' '; size];
        data.extend_from_slice(
            format!("INSERT DATA {{ <urn:large:{chunked}> <urn:p> 1 }}").as_bytes(),
        );
        let body = if chunked {
            reqwest::blocking::Body::new(std::io::Cursor::new(data))
        } else {
            reqwest::blocking::Body::from(data)
        };
        assert_eq!(s.update("").body(body).send()?.status(), 204);
    }
    assert_eq!(s.json("ASK { <urn:small> <urn:p> 1 . <urn:large:true> <urn:p> 1 . <urn:large:false> <urn:p> 1 }")?["boolean"], true);
    await_metric(&s, "write_reserved_bytes", 0)
}

#[test]
fn write_budget_charges_chunked_uploads_and_returns_cancelled_credits() -> Result<()> {
    use std::io::Write;
    let s = Server::start(&[
        "--write-budget-mib=1",
        "--write-queue=0",
        "--max-request-bytes=1048576",
    ])?;
    let mut stalled = pending_update(&s, Some(700_000))?;
    stalled.write_all(b"INSERT DATA { ")?;
    await_metric(&s, "write_reserved_bytes", 684 * 1024)?;
    // Admission must reject both requests before the first body byte.
    // A blocking reqwest sender can lose the early 503 to a body send error.
    for length in [Some(500_000), None] {
        let other = pending_update(&s, length)?;
        let mut status = String::new();
        BufReader::new(other).read_line(&mut status)?;
        assert!(status.starts_with("HTTP/1.1 503 "), "{length:?}: {status}");
    }
    let add = "INSERT DATA { <urn:x> <urn:p> 1 }";
    assert_eq!(s.update(add).send()?.status(), 204);
    drop(stalled);
    await_metric(&s, "write_reserved_bytes", 0)?;
    let chunked = reqwest::blocking::Body::new(std::io::Cursor::new(add.as_bytes()));
    assert_eq!(s.update("").body(chunked).send()?.status(), 204);
    assert_eq!(s.metric("peak_write_reserved_bytes")?, 1 << 20);
    let too_large = pending_update(&s, Some((1 << 20) + 1))?;
    let mut status = String::new();
    BufReader::new(too_large).read_line(&mut status)?;
    assert!(status.starts_with("HTTP/1.1 413"), "{status}");
    assert_eq!(
        s.update("")
            .body(reqwest::blocking::Body::new(std::io::Cursor::new(
                vec![b' '; (1 << 20) + 1]
            )))
            .send()?
            .status(),
        413
    );
    await_metric(&s, "write_reserved_bytes", 0)
}

#[test]
fn optimistic_write_is_explicit_and_acknowledges_the_published_version() -> Result<()> {
    let rejected = Command::new(env!("CARGO_BIN_EXE_s3graph"))
        .args([
            "serve",
            "prefix",
            "--bucket",
            "unused",
            "--optimistic-write",
        ])
        .output()?;
    assert_eq!(rejected.status.code(), Some(2));
    for opts in [
        &[][..],
        &["--optimistic-write"],
        &["--optimistic-write", "--group-commit=0"],
    ] {
        let s = Server::start(opts)?;
        let update = || {
            s.update("INSERT DATA { <urn:x> <urn:p> 3 }")
                .header("idempotency-key", "once")
        };
        for replay in ["false", "true"] {
            let result = update().send()?;
            assert_eq!(result.status(), 204);
            let headers = result.headers();
            assert_eq!(headers["x-s3graph-version"], "1");
            assert_eq!(headers["x-s3graph-replayed"], replay);
            assert_eq!(
                headers
                    .get("x-s3graph-durability")
                    .map(|x| x.to_str().unwrap()),
                (!opts.is_empty()).then_some("os-buffered")
            );
            assert_eq!(s.json("ASK { <urn:x> <urn:p> 3 }")?["boolean"], true);
        }
        assert_eq!(s.update("not sparql").send()?.status(), 400);
        assert_eq!(
            s.query("ASK {}").send()?.headers()["x-s3graph-version"],
            "1"
        );
    }
    Ok(())
}

#[test]
fn per_graph_history_uses_explicit_selectors_and_guards_restore() -> Result<()> {
    let s = Server::start(&["--graph-history"])?;
    let write = |id: &str, text: &str| -> Result<String> {
        let r = s
            .update(text)
            .header("idempotency-key", id)
            .send()?
            .error_for_status()?;
        assert!(!r.headers().contains_key("x-s3graph-version"));
        Ok(r.headers()["x-s3graph-revision"].to_str()?.to_owned())
    };
    let a = write("one", "INSERT DATA {GRAPH <urn:g> {<urn:s> <urn:p> 1}}")?;
    let b = write("two", "DELETE WHERE { GRAPH <urn:g> { ?s ?p ?o } }")?;
    let q = "ASK {GRAPH <urn:g> {<urn:s> <urn:p> 1}}";
    let query =
        |selector: &str| s.post(&format!("/query?{selector}"), "application/sparql-query", q);
    let selected = format!("revision={a}&graph=urn%3Ag");
    let r = query(&selected).send()?.error_for_status()?;
    assert_eq!(r.headers()["x-s3graph-revision"], a);
    assert!(!r.headers().contains_key("x-s3graph-version"));
    assert_eq!(
        serde_json::from_slice::<Value>(&r.bytes()?)?["boolean"],
        true
    );
    assert_eq!(s.json(q)?["boolean"], false);
    for bad in [
        "graph=urn:g",
        "graph=bad&revision=abc",
        &format!("revision={a}"),
        &format!("{selected}&version=1"),
        &format!("{selected}&graph=urn:g"),
    ] {
        assert_eq!(query(bad).send()?.status(), 400);
    }
    assert_eq!(
        query(&format!("graph=urn:missing&revision={a}"))
            .send()?
            .status(),
        404
    );
    let records = s
        .get("/api/revisions?graph=urn:g")
        .send()?
        .error_for_status()?
        .bytes()?;
    let records: Value = serde_json::from_slice(&records)?;
    assert_eq!(records[0]["id"], b);
    assert_eq!(records[1]["id"], a);
    let restore = |expected: &str| {
        s.post(
            &format!("/api/restore-graph?graph=urn:g&revision={a}&expected={expected}"),
            "text/plain",
            "",
        )
    };
    assert_eq!(restore(&b).send()?.status(), 400);
    assert_eq!(
        restore(&a)
            .header("idempotency-key", "stale")
            .send()?
            .status(),
        409
    );
    let r = restore(&b)
        .header("idempotency-key", "reviewed")
        .send()?
        .error_for_status()?;
    assert!(r.headers().contains_key("x-s3graph-revision"));
    assert_eq!(s.json(q)?["boolean"], true);
    assert_eq!(
        restore(&b)
            .header("idempotency-key", "reviewed")
            .send()?
            .headers()["x-s3graph-replayed"],
        "true"
    );
    Ok(())
}
