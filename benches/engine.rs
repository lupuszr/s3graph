//! CPU and local transaction benchmarks. Server workloads live in benches/native.
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use s3graph::{
    dict::{self, Dict},
    format::{FRONT, PREFIX, Pin, TERMS, put_cell},
    query::Answer,
    tx::Database,
};
use std::hint::black_box;

fn dictionary(c: &mut Criterion) {
    let words: Vec<_> = (0..TERMS).map(|i| format!("<urn:bench:{i:04}>")).collect();
    let prefixes = vec![b"<urn:bench:".to_vec()];
    let flags = FRONT | PREFIX;
    let bytes = dict::encode(&words, flags, &prefixes).unwrap();
    let mut root = dict::header(flags, TERMS as u32, "", &prefixes).unwrap();
    put_cell(&mut root, words[0].as_bytes()).unwrap();
    Pin::new(0, &bytes, bytes.len())
        .unwrap()
        .write(&mut root)
        .unwrap();
    let dict = Dict::parse(&root, "", 0, bytes.len() as u64).unwrap();
    let page = dict.page(0, &bytes).unwrap();
    let mut group = c.benchmark_group("dictionary");
    for (name, key, expected) in [
        ("hit", words[95].as_bytes(), Some(95)),
        ("miss", b"<urn:bench:0095a>".as_slice(), None),
    ] {
        assert_eq!(page.find(key).unwrap(), expected);
        group.bench_function(name, |b| b.iter(|| page.find(black_box(key)).unwrap()));
    }
    group.bench_function("by-id", |b| b.iter(|| page.word(black_box(95)).unwrap()));
}

fn joins(c: &mut Criterion) {
    use std::fmt::Write;
    let dir = tempfile::tempdir().unwrap();
    let db = Database::local(dir.path()).unwrap();
    let mut text = String::from("INSERT DATA {");
    for n in 0..512 {
        write!(
            text,
            "<urn:s{n}> <urn:team> <urn:t{}> ; <urn:name> \"s{n}\" .",
            n % 16
        )
        .unwrap();
    }
    text.push_str("<urn:t0> <urn:city> <urn:ny> }");
    db.update("seed", &text).unwrap();
    let mut snap = db.snapshot(None).unwrap();
    let query =
        "SELECT ?s ?name WHERE { ?s <urn:team> ?t . ?t <urn:city> <urn:ny> . ?s <urn:name> ?name }";
    #[cfg(feature = "lateral")]
    {
        let parsed = spargebra::SparqlParser::new().parse_query(query).unwrap();
        assert!(snap.reader.explain_bgp(&parsed).unwrap().is_some());
        c.bench_function("planner/hypergraph-bgp", |b| {
            b.iter(|| {
                snap.reader.replay();
                snap.reader
                    .explain_bgp(black_box(&parsed))
                    .unwrap()
                    .unwrap()
            })
        });
    }
    assert!(matches!(snap.query(query).unwrap(), Answer::Select{rows,..} if rows.len()==32));
    c.bench_function("join/warm-select", |b| {
        b.iter(|| {
            snap.reader.replay();
            snap.query(black_box(query)).unwrap()
        })
    });
}

fn transactions(c: &mut Criterion) {
    let seed = "INSERT DATA { <urn:s> <urn:value> 1 }";
    for (name, query) in [
        ("insert", "INSERT DATA { <urn:s> <urn:value> 2 }"),
        ("delete", "DELETE DATA { <urn:s> <urn:value> 1 }"),
        (
            "update",
            "DELETE { ?s <urn:value> ?x } INSERT { ?s <urn:value> ?y } WHERE { ?s <urn:value> ?x BIND(?x+1 AS ?y) }",
        ),
    ] {
        c.bench_function(&format!("commit/{name}"), |b| {
            b.iter_batched_ref(
                || {
                    let dir = tempfile::tempdir().unwrap();
                    let db = Database::local(dir.path()).unwrap();
                    db.update("seed", seed).unwrap();
                    (db, dir)
                },
                |(db, _)| {
                    let result = db.update("change", black_box(query)).unwrap();
                    assert_eq!(result.version, 2);
                    assert!(!result.replayed);
                    result
                },
                BatchSize::PerIteration,
            )
        });
    }
}

criterion_group!(benches, dictionary, joins, transactions);
criterion_main!(benches);
