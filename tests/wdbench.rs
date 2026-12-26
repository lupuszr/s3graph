//! Real WDBench queries and Wikidata. See WDBENCH.md for inputs and scope.
#[path = "wdbench/input.rs"]
mod input;
#[cfg(unix)]
#[path = "../benches/support/rss.rs"]
mod memory;

use anyhow::{Context, Result, bail, ensure};
use s3graph::{
    query::{Answer, Binding, QueryStream},
    reader::{QUERY_DECODED_LIMIT_BYTES, Reader},
    store::Local,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, path::Path, time::Instant};

fn peak_rss() -> Option<u64> {
    #[cfg(unix)]
    {
        Some(memory::rss())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn open(dir: &Path) -> Result<Reader> {
    let anchor = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
    Reader::open(Box::new(Local(dir.to_owned())), &anchor, Default::default())
}

// SELECT * has neither a column order nor a row order guarantee. Include the
// column names, preserve multiplicity and distinguish null from a literal.
fn digest(vars: &[String], rows: &[Binding]) -> Result<String> {
    let mut order: Vec<_> = (0..vars.len()).collect();
    order.sort_unstable_by_key(|&i| &vars[i]);
    let mut sha = Sha256::new();
    sha.update(serde_json::to_vec(
        &order.iter().map(|&i| &vars[i]).collect::<Vec<_>>(),
    )?);
    sha.update(b"\n");
    let mut lines = Vec::new();
    for row in rows {
        ensure!(vars.len() == row.len());
        lines.push(serde_json::to_vec(
            &order.iter().map(|&i| &row[i]).collect::<Vec<_>>(),
        )?);
    }
    lines.sort_unstable();
    for line in lines {
        sha.update(line);
        sha.update(b"\n");
    }
    Ok(hex::encode(sha.finalize()))
}

#[test]
#[ignore = "run tests/wdbench/fetch.sh first"]
fn wdbench_sample() -> Result<()> {
    let queries = input::queries()?;
    let mut expected: HashMap<String, (usize, String)> =
        serde_json::from_str(include_str!("wdbench/sample.json"))?;
    let selected = expected.len();
    ensure!(selected == 22);
    for (id, query) in &queries {
        spargebra::SparqlParser::new()
            .parse_query(query)
            .with_context(|| id.clone())?;
    }
    let data = input::sample()?;
    let tmp = tempfile::tempdir()?;
    let start = Instant::now();
    let sizes = input::build(&data[..], tmp.path(), input::Dataset::Sample)?;
    let build_ms = start.elapsed().as_millis();
    ensure!(sizes.triples == 99_690);
    drop(data);
    let mut rd = open(tmp.path())?;
    println!(
        "{}",
        json!({"mode":"sample","patterns_parsed":queries.len(),"input_rows":100_000,
        "segment_triples":sizes.triples,"object_bytes":sizes.objects_bytes,"catalog_bytes":sizes.catalog_bytes,
        "build_ms":build_ms,"peak_rss_bytes":peak_rss()})
    );
    let (mut matched, mut total_rows, mut us, mut reads, mut bytes) = (0, 0, 0, 0, 0);
    for (id, query) in queries {
        let Some((n, reference)) = expected.remove(&id) else {
            continue;
        };
        rd.replay();
        let start = Instant::now();
        let Answer::Select { vars, rows } = rd.query(&query).with_context(|| id.clone())? else {
            bail!("{id}: expected SELECT")
        };
        let query_us = start.elapsed().as_micros();
        let stats = rd.metrics();
        let hash = digest(&vars, &rows)?;
        let ok = rows.len() == n && hash == reference;
        println!(
            "{}",
            json!({
                "sample": id, "rows": rows.len(), "expected_rows": n, "matches": ok,
                "query_us": query_us, "reads": stats.reads, "read_bytes": stats.bytes,
            })
        );
        if !ok {
            eprintln!("{id}: expected SHA-256 {reference}, got {hash}");
        }
        matched += usize::from(ok);
        total_rows += rows.len();
        us += query_us;
        reads += stats.reads;
        bytes += stats.bytes;
    }
    ensure!(
        expected.is_empty(),
        "missing queries: {:?}",
        expected.keys()
    );
    println!(
        "{}",
        json!({"mode":"sample","matched":matched,"selected":selected,"rows":total_rows,"query_us":us,
        "reads":reads,"read_bytes":bytes,"peak_rss_bytes":peak_rss()})
    );
    ensure!(
        matched == selected,
        "WDBench sample: {matched}/{selected} matched RDFLib"
    );
    Ok(())
}

fn count(rd: &Reader, query: &str) -> Result<usize> {
    let QueryStream::Select { mut rows, .. } = rd.query_stream(&format!("{query} LIMIT 100000"))?
    else {
        bail!("expected SELECT")
    };
    rows.try_fold(0, |n, row| row.map(|_| n + 1))
}

#[test]
#[ignore = "requires the full dump or verified index, full reference counts and a large runner"]
fn wdbench_full() -> Result<()> {
    let queries = input::queries()?;
    let mut counts = input::full_counts()?;
    ensure!(counts.len() == 2_082 && queries.len() == 2_658);
    let tmp;
    let mut rd = if let Some(path) = std::env::var_os("WDBENCH_INDEX") {
        ensure!(!path.is_empty(), "empty WDBENCH_INDEX");
        let dir = Path::new(&path);
        println!("Verifying the saved Wikidata index");
        let start = Instant::now();
        input::verify_full_index(dir)?;
        let reader = open(dir)?;
        println!(
            "{}",
            json!({"stage":"reuse", "rows":input::FULL_ROWS,
            "segments":reader.catalog.segment_count(), "verify_ms":start.elapsed().as_millis()})
        );
        reader
    } else {
        println!("Verifying the 9,153,289,264-byte Wikidata archive");
        let dump = input::full_dump()?;
        println!("Archive verified. Indexing Wikidata");
        tmp = tempfile::tempdir()?;
        let start = Instant::now();
        let sizes = input::build(dump, tmp.path(), input::Dataset::Full)?;
        println!(
            "{}",
            json!({"mode":"full","build_ms":start.elapsed().as_millis(),
            "object_bytes":sizes.objects_bytes,"catalog_bytes":sizes.catalog_bytes,"segment_triples":sizes.triples,
            "peak_rss_bytes":peak_rss()})
        );
        open(tmp.path())?
    };
    // Only this full-dump reader gets a higher per-query range byte limit.
    let read_mib = 1024;
    rd.set_query_read_limit_mib(read_mib)?;
    println!(
        "Query limits: {read_mib} MiB read, {} MiB decoded",
        QUERY_DECODED_LIMIT_BYTES >> 20
    );
    let (mut matched, mut unchecked, mut failures) = (0, 0, 0);
    let total = queries.len();
    for (i, (id, query)) in queries.into_iter().enumerate() {
        println!("Query {}/{total} {id}", i + 1);
        let reference = counts.remove(&id);
        rd.replay();
        let start = Instant::now();
        let result = count(&rd, &query);
        let elapsed = start.elapsed();
        let stats = rd.metrics();
        let status = match (&result, reference) {
            (Err(_), _) => {
                failures += 1;
                "error"
            }
            (Ok(_), None) => {
                unchecked += 1;
                "no consensus"
            }
            (Ok(n), Some(r)) if *n == r => {
                matched += 1;
                "count matched"
            }
            _ => {
                failures += 1;
                "count mismatch"
            }
        };
        println!(
            "{}",
            json!({"full":id,"query_us":elapsed.as_micros(),"reads":stats.reads,
            "read_bytes":stats.bytes,"decoded_bytes":stats.decoded,
            "peak_rss_bytes":peak_rss(),"rows":result.as_ref().ok(),
            "expected_count":reference,"status":status,"error":result.err().map(|e|format!("{e:#}"))})
        );
    }
    println!(
        "{}",
        json!({"mode":"full","count_matched":matched,"unchecked":unchecked,"failures":failures})
    );
    ensure!(
        counts.is_empty() && failures == 0,
        "full run incomplete or incorrect"
    );
    Ok(())
}
