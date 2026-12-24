//! Commands for the isolated graph benchmark. See OVERLAP.md.
#[allow(dead_code)]
#[path = "../benches/support/minio.rs"]
mod local_s3;
use anyhow::{Context, Result, bail, ensure};
use s3graph::{
    query::QueryStream,
    tx::{Database, InsertFilter},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Instant};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let action = args.next().context("missing action")?;
    let root = args.next().context("missing local copy")?;
    let g = std::env::var("GRAPH_IRI")?;
    let remote = action.strip_prefix("rustfs-");
    let db = if let Some(command) = remote {
        ensure!(matches!(command, "replay" | "verify"));
        local_s3::require_backend("rustfs")?;
        Database::s3(local_s3::LocalS3::config(&root)?.s3)?
    } else {
        Database::local(&root)?
    };
    let action = remote.unwrap_or(&action);
    match action {
        "probes" => probes(
            &db.snapshot(None)?,
            &g,
            Path::new(&args.next().context("missing probes directory")?),
        )?,
        "status" | "verify" => {
            let s = db.snapshot(args.next().map(|v| v.parse()).transpose()?)?;
            let c = &s.reader.catalog;
            let (mut n, mut bytes, mut physical) = (0, 0, 0);
            for i in 0..c.segment_count() {
                if c.segment_graph(i)
                    .is_some_and(|id| c.graph_name(id as usize) == g)
                {
                    n += 1;
                    bytes += c.segment_bytes(i);
                    physical += c.sections(i).map(|s| s.triples).sum::<u64>();
                }
            }
            let mut stored = 0;
            let mut rdf = 0;
            if remote.is_some() {
                for (key, n) in local_s3::LocalS3::config(&root)?.inventory()? {
                    if key == "HEAD"
                        || key.starts_with("tx-version-")
                        || key.starts_with("tx-data-")
                    {
                        stored += n;
                        if key.starts_with("tx-data-") {
                            rdf += n;
                        }
                    }
                }
            } else {
                for entry in fs::read_dir(&root)? {
                    let e = entry?;
                    let name = e.file_name();
                    let key = name.to_string_lossy();
                    if key == "HEAD"
                        || key.starts_with("tx-version-")
                        || key.starts_with("tx-data-")
                    {
                        stored += e.metadata()?.len();
                        if key.starts_with("tx-data-") {
                            rdf += e.metadata()?.len()
                        }
                    }
                }
            }
            let mut stats = json!({"version":s.version,"segments":n,"active":bytes,"physical":physical,"stored":stored,"rdf":rdf});
            if action == "verify" {
                let q = format!("SELECT ?s ?p ?o WHERE {{ GRAPH <{g}> {{ ?s ?p ?o }} }}");
                db.take_io();
                let start = Instant::now();
                let QueryStream::Select { rows, .. } = s.query_stream(&q)? else {
                    bail!("expected SELECT")
                };
                let mut hashes = Vec::new();
                for row in rows {
                    let mut h = Sha256::new();
                    for t in row? {
                        let term = t.context("unbound term")?;
                        h.update((term.len() as u64).to_le_bytes());
                        h.update(term);
                    }
                    hashes.push(<[u8; 32]>::from(h.finalize()));
                }
                stats["read_us"] = json!(start.elapsed().as_micros());
                stats["io"] = json!(db.take_io());
                hashes.sort_unstable();
                ensure!(
                    !hashes.windows(2).any(|w| w[0] == w[1]),
                    "non-unique SELECT rows"
                );
                stats["rows"] = json!(hashes.len());
                stats["digest"] = json!(hex::encode(Sha256::digest(hashes.as_flattened())));
            }
            println!("{stats}");
        }
        "index" => {
            let start = Instant::now();
            let commit = db.index_activity("probe-baseline")?;
            ensure!(!commit.replayed);
            println!(
                "{}",
                json!({"us":start.elapsed().as_micros(),"io":db.take_io(),"version":commit.version})
            );
        }
        "compact" => {
            let t = Instant::now();
            let commit = db.compact_graph("isolated-compact", &g)?;
            let us = t.elapsed().as_micros();
            ensure!(!commit.replayed);
            println!(
                "{}",
                json!({"us":us,"io":db.take_io(),"version":commit.version})
            );
        }
        "replay" => {
            let input = args.next().context("missing input directory")?;
            let strategy = args.next().context("missing strategy")?;
            let mut files = fs::read_dir(Path::new(&input))?
                .map(|e| e.map(|f| f.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            files.retain(|f| f.extension().is_some_and(|ext| ext == "ru"));
            files.sort();
            ensure!(!files.is_empty());
            let mut cache = InsertFilter::new(64 << 20);
            let mut segment = InsertFilter::new(0);
            let methods: Vec<_> = strategy.split(',').collect();
            ensure!(remote.is_none() || args.len() == 0);
            let others = args.map(Database::local).collect::<Result<Vec<_>>>()?;
            ensure!(methods.len() == others.len() + 1);
            let mut order: Vec<_> = std::iter::once(&db).chain(&others).zip(methods).collect();
            for f in files {
                let id = f.file_stem().unwrap().to_str().unwrap();
                let text = fs::read_to_string(&f)?;
                for &(db, method) in &order {
                    let start = Instant::now();
                    let mut tx = db.begin(id)?;
                    match method {
                        "segment" => {
                            segment.apply(&mut tx, &text)?;
                        }
                        "exact" => {
                            cache.apply(&mut tx, &text)?;
                        }
                        "indexed" => tx.apply(&text)?,
                        _ => bail!("unknown replay strategy"),
                    }
                    let commit = tx.commit()?;
                    let us = start.elapsed().as_micros();
                    ensure!(!commit.replayed && commit.conflicts == 0);
                    let io = db.take_io();
                    let mut result =
                        json!({"op":id,"us":us,"io":io,"skipped":io.deduplicated_triples});
                    if order.len() > 1 {
                        result["method"] = json!(method);
                    }
                    println!("{result}");
                }
                order.rotate_left(1);
            }
        }
        _ => bail!("expected replay, compact, status or verify"),
    }
    Ok(())
}

// Distinguish a cold subset, a repeated subset, partial overlap, a new
// segment and a byte-identical repeat. Use the same payloads on both sides.
fn probes(s: &s3graph::tx::Snapshot, g: &str, path: &Path) -> Result<()> {
    fs::create_dir(path)?;
    let QueryStream::Select { rows, .. } = s.query_stream(&format!(
        "SELECT ?s ?p ?o WHERE {{ GRAPH <{g}> {{ ?s ?p ?o }} }} LIMIT 10000"
    ))?
    else {
        bail!("expected SELECT")
    };
    let mut existing = String::new();
    let mut n = 0;
    for row in rows {
        for term in row? {
            let t = term.context("missing term")?;
            ensure!(!t.starts_with("_:"));
            existing += &t;
            existing.push(' ');
        }
        existing += ".\n";
        n += 1;
    }
    ensure!(n == 10000);
    let fresh = |n| {
        (0..n)
            .map(|i| format!("<urn:bench:s{i}> <urn:bench:p> <urn:bench:o> .\n"))
            .collect::<String>()
    };
    let new = fresh(n);
    let mixed = existing
        .lines()
        .take(n - 1)
        .map(|l| format!("{l}\n"))
        .collect::<String>()
        + "<urn:bench:mixed> <urn:bench:p> <urn:bench:o> .\n";
    for (id, data) in [
        ("1-cold", &existing),
        ("2-hot", &existing),
        ("3-mixed", &mixed),
        ("4-new", &new),
        ("5-repeat", &new),
    ] {
        fs::write(
            path.join(format!("{id}.ru")),
            format!("INSERT DATA {{ GRAPH <{g}> {{\n{data}}} }}"),
        )?;
    }
    Ok(())
}
