use anyhow::Result;
use s3graph::{
    query::Answer,
    reader::ReadOptimizations,
    tx::{Database, MemoryOptions, ReadOptions},
};

const COUNT: &str = "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:g> { ?s ?p ?o } }";
const DEFAULT: &str = "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }";

fn n(i: usize) -> Answer {
    Answer::Select {
        vars: vec!["n".into()],
        rows: vec![vec![Some(format!(
            "\"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer>"
        ))]],
    }
}

#[test]
fn counts_are_pinned_and_apply_only_to_unrestricted_scans() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?
        .with_memory_options(MemoryOptions {
            indexed_counts: true,
            ..Default::default()
        })?
        .with_read_options(ReadOptions::default())?;
    db.update("a", "INSERT DATA { <urn:s> <urn:p> 1 . GRAPH <urn:g> { <urn:s> <urn:p> 1, 2 . _:x <urn:p> 3 } }")?;
    db.update(
        "b",
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1, 4 } }",
    )?;
    let pin = db.prepare_query(None, COUNT, false)?;
    db.update("c", "DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }")?;
    assert_eq!(pin.execute()?, n(4));
    assert_eq!(db.snapshot(None)?.query(DEFAULT)?, n(1));
    assert_eq!(db.snapshot(None)?.query(COUNT)?, n(3));
    assert_eq!(
        db.snapshot(None)?
            .query(&COUNT.replace("urn:g", "urn:missing"))?,
        n(0)
    );
    assert_eq!(db.memory_metrics()[0], 4);
    let mut tx = db.begin("own")?;
    tx.apply("INSERT DATA {GRAPH <urn:g> {<urn:s> <urn:p> 1}}")?;
    assert_eq!(tx.query(COUNT)?, n(4));
    tx.commit()?;
    // A single unrestricted triple always binds each variable. Only the
    // new aggregate strategy extends the pinned COUNT(*) path to COUNT(?v).
    for variable in ["?s", "?p", "?o"] {
        let query = COUNT.replace("COUNT(*)", &format!("COUNT({variable})"));
        let hits = db.memory_metrics()[0];
        let mut previous = db.prepare_query(None, &query, false)?;
        previous.set_optimizations(ReadOptimizations::NONE);
        assert_eq!(previous.execute()?, n(4));
        assert_eq!(db.memory_metrics()[0], hits);
        assert_eq!(db.prepare_query(None, &query, false)?.execute()?, n(4));
        assert_eq!(db.memory_metrics()[0], hits + 1);
    }
    let hits = db.memory_metrics()[0];
    for (query, expected) in [
        (COUNT.replace("?s ?p ?o", "?s ?p ?s"), 0),
        (COUNT.replace("?s ?p ?o", "?s ?p ?o FILTER(?o > 2)"), 2),
        (COUNT.replace("COUNT(*)", "COUNT(DISTINCT ?s)"), 2),
        (COUNT.replace("<urn:g>", "?g"), 4),
        (DEFAULT.replace("WHERE", "FROM <urn:g> WHERE"), 4),
        (COUNT.replace("WHERE", "FROM NAMED <urn:other> WHERE"), 0),
    ] {
        assert_eq!(
            db.prepare_query(None, &query, false)?.execute()?,
            n(expected),
            "{query}"
        );
    }
    assert_eq!(db.prepare_query(None, DEFAULT, true)?.execute()?, n(4));
    assert_eq!(db.memory_metrics()[0], hits);
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    assert_eq!(db.snapshot(None)?.query(COUNT)?, n(0));
    db.update("drop", "DROP GRAPH <urn:g>")?;
    assert_eq!(db.snapshot(None)?.query(COUNT)?, n(0));
    db.restore("restore", 3)?;
    assert_eq!(db.snapshot(None)?.query(COUNT)?, n(3));
    assert_eq!(db.snapshot(Some(2))?.query(COUNT)?, n(4));
    Ok(())
}

#[test]
fn exact_across_dictionaries_masks_graphs_and_spill() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_memory_options(MemoryOptions {
        indexed_counts: false,
        compact_seen: false,
        decoded_bytes: 0,
        workspace_bytes: 0,
    })?;
    db.update("one", r#"INSERT DATA {GRAPH <urn:g> {<urn:s> <urn:p> "1"@en, "1"@fr, 1, "01"^^<http://www.w3.org/2001/XMLSchema#integer> . _:b <urn:p> "blank"}}"#)?;
    db.update("two", r#"INSERT DATA {
        GRAPH <urn:g> { <urn:a> <urn:z> "!" . <urn:s> <urn:p> "1"@en, "1"@fr, 1, 2 . _:b <urn:p> "blank" }
        GRAPH <urn:h> { <urn:s> <urn:p> 1,2 }
    }"#)?;
    db.update(
        "three",
        "DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 }}",
    )?;
    db.update(
        "four",
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1,2,3 }}",
    )?;
    let text = "SELECT (COUNT(?s) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o }}";
    for (compact_seen, workspace_bytes) in [(true, 0), (true, 256), (false, 256), (true, 65536)] {
        let opt = Database::local(dir.path())?.with_memory_options(MemoryOptions {
            compact_seen,
            workspace_bytes,
            indexed_counts: false,
            decoded_bytes: 0,
        })?;
        for version in [Some(2), Some(3), None] {
            for (query, union) in [
                (text, false),
                (COUNT, false),
                (DEFAULT, true),
                (
                    "SELECT (COUNT(*) AS ?n) WHERE {GRAPH <urn:g> {?s <urn:p> ?o}}",
                    false,
                ),
                (
                    "SELECT (COUNT(*) AS ?n) WHERE {GRAPH <urn:g> {?s ?p 2}}",
                    false,
                ),
                ("CONSTRUCT { ?s ?p ?o } WHERE {GRAPH ?g {?s ?p ?o}}", false),
            ] {
                let expected = db.prepare_query(version, query, union)?.execute()?;
                assert_eq!(
                    opt.prepare_query(version, query, union)?.execute()?,
                    expected,
                    "{query}"
                );
            }
        }
        let [_, _, spills, rows, used, peak] = opt.memory_metrics();
        assert_eq!(used, 0);
        assert!(peak <= workspace_bytes as u64);
        if workspace_bytes == 256 {
            assert!(spills > 0 && rows > 0);
        }
    }
    Ok(())
}

#[test]
fn concurrent_reservations_are_released_on_partial_consumption() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_memory_options(MemoryOptions {
        compact_seen: true,
        decoded_bytes: 0,
        workspace_bytes: 65536,
        ..Default::default()
    })?;
    for i in 0..2 {
        let mut text = String::from("INSERT DATA { GRAPH <urn:g> {");
        for j in (i * 160)..(i * 160 + 256) {
            text.push_str(&format!("<urn:s{j}> <urn:p> {j} ."));
        }
        db.update(&format!("c{i}"), &(text + "}}"))?;
    }
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| -> Result<()> {
        let jobs = (0..4)
            .map(|i| {
                scope.spawn({
                    let db = db.clone();
                    let barrier = &barrier;
                    move || -> Result<()> {
                        let snapshot = db.snapshot(None)?;
                        let s3graph::query::QueryStream::Select { mut rows, .. } = snapshot
                            .query_stream("SELECT ?s ?o WHERE { GRAPH <urn:g> { ?s ?p ?o } }")?
                        else {
                            panic!()
                        };
                        barrier.wait();
                        let mut consumed = 0;
                        for row in rows
                            .by_ref()
                            .take(if i % 2 == 0 { 200 } else { usize::MAX })
                        {
                            row?;
                            consumed += 1;
                        }
                        assert_eq!(consumed, if i % 2 == 0 { 200 } else { 416 });
                        Ok(())
                    }
                })
            })
            .collect::<Vec<_>>();
        for job in jobs {
            job.join().unwrap()?;
        }
        Ok(())
    })?;
    let [_, _, spills, _, used, peak] = db.memory_metrics();
    assert!(peak <= 65536 && spills > 0);
    assert_eq!(used, 0);
    Ok(())
}

#[test]
fn database_uses_compact_reads_without_shared_reservations() -> Result<()> {
    let defaults = MemoryOptions::default();
    assert!(defaults.compact_seen && defaults.indexed_counts);
    assert_eq!(defaults.decoded_bytes, 32 << 20);
    assert_eq!(defaults.workspace_bytes, 0);
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("one", "INSERT DATA {<urn:s> <urn:p> 1}")?;
    assert_eq!(db.snapshot(None)?.query(DEFAULT)?, n(1));
    assert_eq!(db.memory_metrics()[0], 1);
    Ok(())
}
