use anyhow::Result;
use s3graph::{
    prepare,
    query::Answer,
    reader::{Policy, Reader},
    store::Local,
    tx::{Database, ReadOptions},
    writer,
};
use std::{fs, path::Path};

const FIND: &str = "SELECT ?g ?p ?o WHERE { GRAPH ?g { <urn:s2> ?p ?o } }";

fn results(reader: &mut Reader, q: &str) -> Result<Vec<Vec<Option<String>>>> {
    reader.replay();
    let Answer::Select { mut rows, .. } = reader.query(q)? else {
        panic!("expected SELECT")
    };
    rows.sort();
    Ok(rows)
}

fn db(path: &Path) -> Result<Database> {
    let db = Database::local(path)?.with_read_options(ReadOptions::default())?;
    let graphs = (0..12)
        .map(|i| format!("GRAPH <urn:g{i}> {{ <urn:s{i}> <urn:p> <urn:o{i}> }}"))
        .collect::<Vec<_>>()
        .join(" ");
    db.update("seed", &format!("INSERT DATA {{ {graphs} }}"))?;
    Ok(db)
}

#[test]
fn persistent_routing_on_first_wide_scan_preserves_old_snapshots() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = db(tmp.path())?;
    let mut old = db.snapshot(None)?;
    let reader = &mut old.reader;
    let names = "SELECT * WHERE {GRAPH ?g {?s <urn:p> ?o}}";
    let fixed = "SELECT * WHERE {GRAPH <urn:g2> {<urn:s2> ?p ?o}}";
    for _ in 0..3 {
        for q in [names, fixed] {
            results(reader, q)?;
            let m = reader.metrics();
            assert_eq!((m.ibf_probes, m.ibf_builds), (0, 0));
        }
    }
    let expected = results(reader, FIND)?;
    assert_eq!(expected.len(), 1);
    assert_eq!(reader.metrics().ibf_builds, 0);
    assert_eq!(reader.metrics().ibf_probes, 1);
    assert_eq!(reader.metrics().ibf_page_reads, 0);
    assert_eq!(results(reader, FIND)?, expected);
    assert_eq!(reader.metrics().ibf_builds, 0);
    assert_eq!(reader.metrics().ibf_probes, 1);
    assert_eq!(reader.metrics().reads, 0);
    assert_eq!(results(reader, FIND)?, expected);
    assert_eq!(reader.metrics().ibf_probes, 1);
    assert!(reader.metrics().segment_checks < 12);
    for q in [names, fixed] {
        results(reader, q)?;
        assert_eq!(reader.metrics().ibf_probes, 0);
    }
    let mut other = db.snapshot(None)?;
    assert_eq!(results(&mut other.reader, FIND)?, expected);
    assert_eq!(other.reader.metrics().ibf_probes, 1);
    other.reader.set_adaptive_ibf(false);
    assert_eq!(results(&mut other.reader, FIND)?, expected);
    assert_eq!(other.reader.metrics().ibf_probes, 0);
    let reverse = "SELECT * WHERE {GRAPH ?g {?s ?p <urn:o2>}}";
    assert_eq!(
        results(reader, reverse)?,
        results(&mut other.reader, reverse)?
    );
    assert_eq!(reader.metrics().ibf_probes, 1);
    db.update(
        "mask",
        "DELETE DATA { GRAPH <urn:g2> { <urn:s2> <urn:p> <urn:o2> } }",
    )?;
    assert!(results(&mut db.snapshot(None)?.reader, FIND)?.is_empty());
    db.update(
        "append",
        "INSERT DATA { GRAPH <urn:g3> { <urn:s2> <urn:p> <urn:added> } }",
    )?;
    let mut current = db.snapshot(None)?;
    let now = results(&mut current.reader, FIND)?;
    assert_eq!(now[0][2].as_deref(), Some("<urn:added>"));
    assert_eq!(results(reader, FIND)?, expected);
    Ok(())
}

#[test]
fn persistent_coverage_checks_from_and_limits() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = db(tmp.path())?;
    let mut snap = db.snapshot(None)?;
    let rd = &mut snap.reader;
    let selected = (0..8)
        .map(|i| format!("FROM <urn:g{i}>"))
        .collect::<Vec<_>>()
        .join(" ");
    let q = format!("SELECT * {selected} WHERE {{<urn:s2> ?p ?o}}");
    for _ in 0..2 {
        assert_eq!(results(rd, &q)?.len(), 1)
    }
    assert_eq!(rd.metrics().ibf_builds, 0);
    assert_eq!(rd.metrics().ibf_probes, 1);
    assert_eq!(
        results(rd, "SELECT * WHERE {GRAPH ?g {<urn:s10> ?p ?o}}")?.len(),
        1
    );
    assert_eq!(rd.metrics().ibf_probes, 1);
    assert!(results(rd, "SELECT * FROM <urn:g9> WHERE {<urn:s2> ?p ?o}")?.is_empty());
    assert_eq!(rd.metrics().ibf_probes, 0);
    Ok(())
}

#[test]
fn wide_literal_and_repeated_default_graph_sections() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let long = "a".repeat(70_000);
    let mut inputs = vec![];
    for i in 0..10 {
        let path = tmp.path().join(format!("{i}.nt"));
        let text = if i == 1 || i == 7 {
            format!("<urn:x> <urn:p> \"{long}\" .")
        } else {
            format!("<urn:s{i}> <urn:p> \"short\" .")
        };
        fs::write(&path, text)?;
        let dir = tmp.path().join(i.to_string());
        prepare::prepare(&path, &dir, &format!("d{i}"))?;
        inputs.push(dir);
    }
    let output = tmp.path().join("store");
    writer::from_prepared_with_index(
        inputs.iter().map(|p| (p.as_path(), "")),
        &output,
        writer::Options::default(),
        s3graph::predicates::PredicateMode::Off,
    )?;
    let anchor = serde_json::from_slice(&fs::read(output.join("pin.json"))?)?;
    let mut rd = Reader::open(Box::new(Local(output)), &anchor, Policy::default())?;
    let q = format!("SELECT * WHERE {{?s ?p \"{long}\"}}");
    for _ in 0..3 {
        assert_eq!(results(&mut rd, &q)?.len(), 1)
    }
    assert_eq!(rd.metrics().ibf_probes, 1);
    Ok(())
}

#[test]
fn explicit_budgets_keep_the_ordinary_scan() -> Result<()> {
    use s3graph::{reader::ReadLimits, tx::MemoryOptions};
    let tmp = tempfile::tempdir()?;
    let db = db(tmp.path())?;
    {
        let mut snapshot = db.snapshot(None)?;
        let rd = &mut snapshot.reader;
        rd.set_read_limits(ReadLimits {
            bytes: 1 << 20,
            ..Default::default()
        });
        for _ in 0..3 {
            assert_eq!(results(rd, FIND)?.len(), 1);
            assert_eq!(
                (rd.metrics().ibf_page_reads, rd.metrics().ibf_builds),
                (0, 0)
            );
        }
    }
    let limited = db.with_memory_options(MemoryOptions {
        workspace_bytes: 4 << 20,
        ..Default::default()
    })?;
    let mut snapshot = limited.snapshot(None)?;
    for _ in 0..3 {
        assert_eq!(results(&mut snapshot.reader, FIND)?.len(), 1);
        let metrics = snapshot.reader.metrics();
        assert_eq!((metrics.ibf_probes, metrics.ibf_builds), (0, 0));
    }
    Ok(())
}

#[test]
fn narrow_graph_uses_only_resident_filters_to_skip_unrelated_dictionaries() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    for i in 0..5 {
        db.update(
            &format!("batch{i}"),
            &format!("INSERT DATA {{ GRAPH <urn:g> {{ <urn:s{i}> <urn:p> <urn:o{i}> }} }}"),
        )?;
    }
    let mut snapshot = db.snapshot(None)?;
    let reader = &mut snapshot.reader;
    for pattern in ["<urn:s2> <urn:p> ?o", "?s <urn:p> <urn:o2>"] {
        let q = format!("SELECT * WHERE {{ GRAPH <urn:g> {{ {pattern} }} }}");
        reader.set_adaptive_ibf(false);
        let expected = results(reader, &q)?;
        assert_eq!(expected.len(), 1);
        reader.set_adaptive_ibf(true);
        assert_eq!(results(reader, &q)?, expected);
        let m = reader.metrics();
        assert_eq!(m.ibf_page_reads, 0);
        assert_eq!(m.ibf_probes, 1);
        assert!((1..5).contains(&m.ibf_candidates));
    }
    Ok(())
}
