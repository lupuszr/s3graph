//! Opt-in diagnostic workloads. SCM evidence only contains aggregates and digests.
#![cfg(feature = "lateral")]
use anyhow::{Result, ensure};
use bytes::Bytes;
use rand::{Rng, SeedableRng, rngs::StdRng};
use s3graph::{
    planner::Planner,
    predicates::PredicateMode,
    prepare,
    query::{Answer, QueryStream},
    reader::Reader,
    store::{Local, Store},
    tx::Database,
    writer,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

struct Delayed(Local, u64);
impl Store for Delayed {
    fn remote(&self) -> bool {
        true
    }
    fn get(&self, name: &str, offset: u64, n: usize, total: u64) -> Result<Bytes> {
        if self.1 != 0 {
            std::thread::sleep(Duration::from_millis(self.1));
        }
        self.0.get(name, offset, n, total)
    }
}

fn stream(stream: QueryStream<'_>, start: Instant) -> Result<(Option<u64>, u64, usize, String)> {
    let mut first = None;
    let mut capture = || {
        first.get_or_insert_with(|| start.elapsed().as_nanos() as u64);
    };
    let mut answer = match stream {
        QueryStream::Select { vars, rows } => Answer::Select {
            vars,
            rows: rows.inspect(|_| capture()).collect::<Result<_>>()?,
        },
        QueryStream::Graph(rows) => {
            Answer::Graph(rows.inspect(|_| capture()).collect::<Result<_>>()?)
        }
        _ => anyhow::bail!("expected rows"),
    };
    let elapsed = start.elapsed().as_nanos() as u64;
    let count = match &mut answer {
        Answer::Select { rows, .. } => {
            rows.sort_unstable();
            rows.len()
        }
        Answer::Graph(rows) => {
            rows.sort_unstable();
            rows.len()
        }
        _ => unreachable!(),
    };
    Ok((
        first,
        elapsed,
        count,
        hex::encode(Sha256::digest(serde_json::to_vec(&answer)?)),
    ))
}
fn modes(trial: usize) -> [Planner; 2] {
    let mut modes = [Planner::Legacy, Planner::Hypergraph];
    if !trial.is_multiple_of(2) {
        modes.reverse()
    }
    modes
}
const TRIANGLE: &str =
    "SELECT ?s ?y ?z WHERE { GRAPH <urn:g> { ?s <urn:p> ?y . ?y <urn:q> ?z . ?s <urn:r> ?z } }";
const QUERIES: [(&str, &str); 5] = [
    ("cycle", TRIANGLE),
    (
        "star",
        "SELECT ?s ?y ?v WHERE { GRAPH <urn:g> { ?s <urn:p> ?y . ?s <urn:r> ?z . ?s <urn:label> ?v } }",
    ),
    (
        "chain",
        "SELECT ?s ?z WHERE { GRAPH <urn:g> { ?s <urn:p> ?y . ?y <urn:q> ?z } }",
    ),
    (
        "branches",
        "SELECT ?s ?z WHERE { GRAPH <urn:g> { ?s <urn:flag> <urn:hot> . ?s <urn:p> ?y . ?y <urn:q> ?z . ?z <urn:flag> <urn:hot> } }",
    ),
    (
        "scope",
        "SELECT ?s ?g WHERE { GRAPH ?g { ?s <urn:p> ?y . ?y <urn:q> ?z } }",
    ),
];

fn generated(dir: &Path, n: usize, skew: bool, width: usize) -> Result<Vec<std::path::PathBuf>> {
    let mut rng = StdRng::seed_from_u64(7302);
    let mut data = vec![String::new(); n];
    for i in 0..512 {
        let next = rng.random_range(0..512);
        let y = if skew && i % 4 != 0 { 0 } else { next };
        let label = "x".repeat(width);
        let flag = if i % 13 == 0 { "hot" } else { "cold" };
        for (pred, o) in [
            ("p", format!("<urn:{y}>")),
            ("q", format!("<urn:{}>", (i + 1) % 512)),
            ("r", format!("<urn:{}>", (y + 1) % 512)),
            ("flag", format!("<urn:{flag}>")),
            ("label", format!("\"{label}{i}\"")),
        ] {
            let ord = rng.random_range(0..n);
            data[ord].push_str(&format!("<urn:{i}> <urn:{pred}> {o} .\n"));
        }
    }
    let mut prepared = vec![];
    for (i, lines) in data.iter().enumerate() {
        let path = dir.join(format!("{i}.nt"));
        let out = dir.join(format!("in{i}"));
        fs::write(&path, lines)?;
        prepare::prepare(&path, &out, &format!("d{i}"))?;
        prepared.push(out);
    }
    Ok(prepared)
}

#[test]
fn dense_cycle_gathers_framed_pages_only_within_range_policy() -> Result<()> {
    // Both sections exceed the whole-section cache threshold.
    check_dense_cycle(6200, PredicateMode::Local)
}

#[test]
fn dense_cycle_with_a_cached_section_keeps_its_bindings() -> Result<()> {
    // A mixed pair can switch plans after caching the smaller section.
    // The predicate is rare enough to require a dictionary lookup.
    check_dense_cycle(5000, PredicateMode::default())
}

fn check_dense_cycle(triangles: usize, mode: PredicateMode) -> Result<()> {
    use std::fmt::Write;
    let tmp = tempfile::tempdir()?;
    let out = tmp.path().join("out");
    let docs = [tmp.path().join("left"), tmp.path().join("right")];
    let mut data = String::new();
    // Both sections contain the same triangles but have different local IDs.
    for i in 0..triangles {
        writeln!(data, "<urn:x{i}> <urn:p> <urn:y{i}> .")?;
        writeln!(data, "<urn:y{i}> <urn:q> <urn:z{i}> .")?;
        writeln!(data, "<urn:z{i}> <urn:r> <urn:x{i}> .")?;
    }
    for (i, doc) in docs.iter().enumerate() {
        let nt = doc.with_extension("nt");
        fs::write(&nt, &data)?;
        prepare::prepare(&nt, doc, &format!("part{i}"))?;
        writeln!(data, "<urn:a> <urn:b> <urn:c> .")?;
    }
    writer::from_prepared_with_index(
        docs.iter().map(|p| (p.as_path(), "urn:g")),
        &out,
        Default::default(),
        mode,
    )?;
    let pin = serde_json::from_slice(&fs::read(out.join("pin.json"))?)?;
    let q = "SELECT ?x ?y ?z WHERE { GRAPH <urn:g> {
        ?x <urn:p> ?y . ?y <urn:q> ?z . ?z <urn:r> ?x } }";
    let mut expected = None;
    for max in [1, s3graph::reader::DEFAULT_RANGE] {
        let mut rd = Reader::open(
            Box::new(Delayed(Local(out.clone()), 0)),
            &pin,
            Default::default(),
        )?;
        rd.policy.max_range_bytes = max;
        rd.set_planner(Planner::Hypergraph)?;
        rd.replay();
        assert!(
            rd.explain_bgp(&spargebra::SparqlParser::new().parse_query(q)?)?
                .is_some()
        );
        assert_eq!(rd.metrics().gets, 0);
        for pass in 0..2 {
            rd.replay();
            let (_, _, n, sha) = stream(rd.query_stream(q)?, Instant::now())?;
            assert_eq!(n, triangles);
            assert_eq!(&sha, expected.get_or_insert_with(|| sha.clone()));
            let m = rd.metrics();
            assert_eq!(m.planning.cycle_edges, 3);
            assert!(m.planning.translated_ids);
            let local = mode == PredicateMode::Local;
            assert_eq!(
                m.planning.cycle_prefetches > 0,
                local && pass == 0 && max > 1
            );
            if pass > 0 {
                // A different index can be read on replay, but dictionary
                // frames already in the cache should never be decompressed again.
                assert_eq!(m.dictionary_decoded, 0);
                if local {
                    assert_eq!(m.gets, 0);
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "release diagnostic matrix"]
fn generated_scope_and_latency() -> Result<()> {
    let mut refs = std::collections::HashMap::new();
    for (sections, skew, width) in [
        (1, false, 4),
        (1, true, 4),
        (1, false, 2048),
        (8, false, 4),
        (64, false, 4),
    ] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let docs = generated(dir, sections, skew, width)?;
        let out = dir.join("out");
        writer::from_prepared_with_index(
            docs.iter().map(|p| (p.as_path(), "urn:g")),
            &out,
            Default::default(),
            Default::default(),
        )?;
        let packed = dir.join("packed");
        s3graph::compact::compact(&out, &packed, u64::MAX)?;
        for (folder, compact) in [(&out, false), (&packed, true)] {
            if compact && sections == 1 {
                continue;
            }
            let pin = serde_json::from_slice(&fs::read(folder.join("pin.json"))?)?;
            for (label, q) in QUERIES {
                for delay in [0, 5, 20] {
                    if delay > 0 && !(sections == 8 && label == "cycle") {
                        continue;
                    }
                    for trial in 0..4 {
                        for mode in modes(trial) {
                            let start = Instant::now();
                            let mut rd = Reader::open(
                                Box::new(Delayed(Local(folder.clone()), delay)),
                                &pin,
                                Default::default(),
                            )?;
                            rd.set_planner(mode)?;
                            let open = start.elapsed().as_nanos();
                            for pass in 0..2 {
                                rd.replay();
                                let start = Instant::now();
                                let (first, eof, count, digest) =
                                    stream(rd.query_stream(q)?, start)?;
                                let m = rd.metrics();
                                ensure!(
                                    &digest
                                        == refs
                                            .entry((skew, width, label))
                                            .or_insert_with(|| digest.clone())
                                );
                                if mode == Planner::Hypergraph {
                                    ensure!(
                                        (m.planning.planner_used == "hypergraph")
                                            == (label != "scope"),
                                        "{:?}",
                                        m.planning
                                    );
                                }
                                println!(
                                    "{}",
                                    json!({"trial":trial,"planner":mode.name(),"query":label,"delay":delay,"skew":skew,"width":width,"sections":sections,"compact":compact,"pass":pass,"open_ns":open,"first_ns":first,"eof_ns":eof,"rows":count,"digest":digest,"calls":m.calls,"ranges":m.reads,"bytes":m.bytes,"used":m.planning.planner_used,"fallback":m.planning.fallback_reason})
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn tx_case(
    db: &Database,
    version: Option<u64>,
    label: &str,
    q: &str,
    expected: Option<usize>,
) -> Result<()> {
    let mut reference = None;
    for trial in 0..4 {
        for mode in modes(trial) {
            db.clear_metadata_cache();
            for warm in [false, true] {
                db.take_io();
                let start = Instant::now();
                let mut prep = db.prepare_query(version, q, false)?;
                prep.set_planner(mode)?;
                let open = start.elapsed().as_nanos();
                let preparation = db.take_io();
                let start = Instant::now();
                let (first, eof, count, digest) = stream(prep.execute_stream()?, start)?;
                let m = prep.metrics();
                let execution = db.take_io();
                let chosen = prep.version;
                let release = Instant::now();
                drop(prep);
                let release_ns = release.elapsed().as_nanos();
                let close = db.take_io();
                ensure!(&digest == reference.get_or_insert_with(|| digest.clone()));
                ensure!(expected.is_none_or(|n| count == n));
                if mode == Planner::Hypergraph {
                    ensure!(
                        (m.planning.planner_used == "hypergraph") == (label != "construct"),
                        "{:?}",
                        m.planning
                    );
                }
                println!(
                    "{}",
                    json!({"trial":trial,"planner":mode.name(),"query":label,"version":chosen,"warm_metadata":warm,"prepare_ns":open,"release_ns":release_ns,"first_ns":first,"eof_ns":eof,"rows":count,"digest":digest,"prepare":preparation,"execute":execution,"release":close,"reader":m})
                );
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "release diagnostic matrix"]
fn transaction_versions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let a=db.update("a","INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> <urn:b> ; <urn:r> <urn:c> . <urn:b> <urn:q> <urn:c> } }")?.version;
    let b=db.update("b","INSERT DATA { GRAPH <urn:g> { <urn:d> <urn:p> <urn:b> ; <urn:r> <urn:c> . <urn:b> <urn:q> <urn:c> } }")?.version;
    let c = db
        .update(
            "c",
            "DELETE DATA { GRAPH <urn:g> { <urn:a> <urn:p> <urn:b> } }",
        )?
        .version;
    db.compact("d")?;
    for (v, n, step) in [
        (Some(a), 1, "before"),
        (Some(b), 2, "insert"),
        (Some(c), 1, "delete"),
        (None, 1, "compact"),
    ] {
        tx_case(&db, v, step, TRIANGLE, Some(n))?;
    }
    Ok(())
}

#[test]
#[ignore = "requires a private copy of a DKG transaction database"]
fn dkg_queries() -> Result<()> {
    let db = Database::local(std::env::var("HG_DKG_COPY")?)?;
    let q = fs::read_to_string(std::env::var("HG_CONSTRUCT")?)?;
    let Answer::Select{rows,..}=db.snapshot(None)?.query("SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?a <http://dkg.io/ontology/status> \"confirmed\" } } GROUP BY ?g ORDER BY DESC(?n) ?g LIMIT 1")? else {anyhow::bail!("missing graph")};
    let graph = rows[0][0].as_ref().unwrap();
    let bgp = format!(
        r#"PREFIX d: <http://dkg.io/ontology/> SELECT ?ka ?cg ?vm ?expected ?time WHERE {{ GRAPH {graph} {{ ?ka d:contextGraph ?cg ; d:status "confirmed" ; d:assertionGraph ?vm ; d:publicTripleCount ?expected ; d:publishedAt ?time . }} }}"#
    );
    tx_case(&db, None, "dkg", &bgp, None)?;
    tx_case(&db, None, "construct", &q, None)
}

#[test]
#[ignore = "requires the pinned LUBM snapshot and query files"]
fn planning_only() -> Result<()> {
    use spargebra::SparqlParser;
    let root = std::path::PathBuf::from(std::env::var("HG_LUBM")?);
    let snapshot = root.join("snapshot");
    let pin = serde_json::from_slice(&fs::read(snapshot.join("pin.json"))?)?;
    let mut rd = Reader::open(Box::new(Local(snapshot)), &pin, Default::default())?;
    rd.set_planner(Planner::Hypergraph)?;
    let mut parsed = vec![];
    for n in 1..=14 {
        if n == 6 || n == 14 {
            continue;
        }
        let name = format!("q{n:02}");
        let q = SparqlParser::new().parse_query(&fs::read_to_string(
            root.join(format!("queries/{name}.rq")),
        )?)?;
        parsed.push((name, q));
    }
    for trial in 0..100 {
        parsed.rotate_left(1);
        for (name, q) in &parsed {
            rd.replay();
            ensure!(rd.explain_bgp(q)?.is_some());
            let m = rd.metrics();
            ensure!(
                m.reads == 0 && m.bytes == 0 && m.calls == 0 && m.gets == 0 && m.cache_bytes == 0
            );
            println!("{}", json!({"trial":trial,"query":name,"io":m.planning}));
        }
    }
    Ok(())
}

#[test]
#[ignore = "large multi-section spill and duplicate regression"]
fn translated_large_overlap() -> Result<()> {
    use std::io::{BufWriter, Write};
    // Each section contributes 300k pairs, with 100k shared across both.
    // Repeating the first marker in each dictionary also tests the build side.
    let tmp = tempfile::tempdir()?;
    let mut docs = vec![];
    for (i, start) in [0, 20_000].into_iter().enumerate() {
        let nt = tmp.path().join(format!("part{i}.nt"));
        let dir = tmp.path().join(format!("sorted{i}"));
        let mut file = BufWriter::new(fs::File::create_new(&nt)?);
        for s in start..start + 30_000 {
            writeln!(file, "<urn:s{s}> <urn:q> <urn:yes> .")?;
            for o in 0..10 {
                writeln!(file, "<urn:s{s}> <urn:p> <urn:o{o}> .")?;
            }
        }
        file.flush()?;
        prepare::prepare(&nt, &dir, &format!("d{i}"))?;
        docs.push(dir);
    }
    let out = tmp.path().join("snapshot");
    writer::from_prepared(
        docs.iter().map(|dir| (dir.as_path(), "")),
        &out,
        Default::default(),
    )?;
    let pin = serde_json::from_slice(&fs::read(out.join("pin.json"))?)?;
    let mut rd = Reader::open(Box::new(Local(out)), &pin, Default::default())?;
    rd.set_planner(Planner::Hypergraph)?;
    let q = "SELECT ?s ?o WHERE { ?s <urn:p> ?o . ?s <urn:q> <urn:yes> }";
    let QueryStream::Select { rows, .. } = rd.query_stream(q)? else {
        anyhow::bail!("SELECT expected")
    };
    let mut observed = vec![false; 500_000];
    for row in rows {
        let row = row?;
        let value = |i: usize, prefix: &str| -> Result<usize> {
            let raw = row[i].as_deref().unwrap();
            Ok(raw
                .strip_prefix(prefix)
                .unwrap()
                .strip_suffix('>')
                .unwrap()
                .parse()?)
        };
        let s = value(0, "<urn:s")?;
        let o = value(1, "<urn:o")?;
        ensure!(s < 50_000 && o < 10 && !std::mem::replace(&mut observed[s * 10 + o], true));
    }
    ensure!(observed.iter().all(|v| *v));
    let stats = rd.metrics();
    ensure!(
        stats.planning.translated_ids && stats.planning.translation_spills > 0,
        "{stats:?}"
    );
    println!("{}", json!({"unique":observed.len(),"io":stats}));
    Ok(())
}
