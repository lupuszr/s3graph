use anyhow::Result;
use s3graph::{
    compact,
    planner::Planner,
    prepare,
    query::Answer,
    reader::Reader,
    store::Local,
    tx::{Conflict, Database},
    writer,
};
use std::{fs, sync::Barrier, thread};

fn rows(answer: Answer) -> Vec<Vec<Option<String>>> {
    let Answer::Select { mut rows, .. } = answer else {
        panic!("expected SELECT")
    };
    rows.sort();
    rows
}
const ALL: &str = "SELECT * WHERE { ?s ?p ?o }";
const GRAPHS: &str = "SELECT ?g WHERE { GRAPH ?g {} }";
const NAMED: &str = "SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } }";
const ADD: &str =
    "INSERT DATA { <urn:s> <urn:p> <urn:o> . GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> } }";
const MOVE: &str = "DELETE { ?s <urn:p> ?x } INSERT { GRAPH <urn:moved> { ?s <urn:value> ?x } } WHERE { ?s <urn:p> ?x }";

#[test]
fn nested_construct_probes_only_linked_graphs_on_the_pinned_version() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "seed",
        r#"INSERT DATA {
        GRAPH <urn:index> {
            <urn:owner> <urn:catalog> <urn:index> .
            <urn:a> <urn:points> <urn:live> .
            <urn:b> <urn:points> <urn:missing> .
            <urn:c> <urn:points> "not a graph" .
        }
        GRAPH <urn:live> { <urn:s> <urn:p> 1, 2 }
        GRAPH <urn:noise> { <urn:x> <urn:y> 99 }
    }"#,
    )?;
    let q = "CONSTRUCT { ?asset <urn:count> ?n } WHERE {
        SELECT ?asset (COUNT(?predicate) AS ?n) WHERE {
            GRAPH ?index { ?who <urn:catalog> ?index }
            FILTER(isIRI(?index))
            OPTIONAL {
                GRAPH ?index { ?asset <urn:points> ?target }
                OPTIONAL { GRAPH ?target { ?subject ?predicate ?value } }
            }
        } GROUP BY ?asset
    }";
    let pinned = db.prepare_query(None, q, false)?;
    db.update(
        "mask",
        "DELETE DATA { GRAPH <urn:live> { <urn:s> <urn:p> 1 } }",
    )?;
    let current = db.prepare_query(None, q, false)?;
    for (snap, n) in [(pinned, 2), (current, 1)] {
        let mut control = db.snapshot(Some(snap.version))?;
        control.reader.policy.adaptive_joins = false;
        let answer = snap.execute()?;
        assert_eq!(answer, control.query(q)?);
        let Answer::Graph(actual) = answer else {
            panic!("expected graph")
        };
        assert_eq!(actual.len(), 3);
        assert!(actual[0].contains(&format!("\"{n}\"")));
        assert!(actual[1..].iter().all(|s| s.contains("\"0\"")));
        assert_eq!(
            snap.metrics().graph_lateral_joins,
            u64::from(cfg!(feature = "lateral"))
        );
        if cfg!(feature = "lateral") {
            assert_eq!(snap.metrics().segments_touched, 2);
        }
    }
    Ok(())
}

#[test]
fn explicit_dataset_pins_only_selected_graphs_and_keeps_empty_names() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "seed",
        "CREATE GRAPH <urn:empty>; INSERT DATA {
      <urn:s> <urn:p> 0 .
      GRAPH <urn:a> { <urn:s> <urn:p> 1 }
      GRAPH <urn:b> { <urn:s> <urn:p> 2 }
    }",
    )?;
    let text = "SELECT ?g FROM <urn:a> FROM NAMED <urn:empty>
        WHERE { <urn:s> <urn:p> 1 . GRAPH ?g {} }";
    let pin = db.prepare_query(None, text, true)?;
    assert_eq!(pin.candidate_segments(), 1);
    db.update("drop", "DROP GRAPH <urn:empty>")?;
    assert_eq!(rows(pin.execute()?), vec![vec![Some("<urn:empty>".into())]]);
    assert!(rows(db.prepare_query(None, text, true)?.execute()?).is_empty());
    assert_eq!(
        db.prepare_query(Some(1), text, false)?.execute()?,
        pin.execute()?
    );
    Ok(())
}

#[test]
fn explicit_dataset_routes_across_directory_pages_and_versions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut data = String::from("CREATE GRAPH <urn:g128x>; INSERT DATA {");
    for id in 0..390 {
        data.push_str(&format!(" GRAPH <urn:g{id:03}> {{ <urn:s> <urn:p> {id} }}"));
    }
    data.push_str(" }");
    db.update("seed", &data)?;
    // Include graph names before, at, and after leaf boundaries, an empty
    // graph, and missing keys on both sides of the directory.
    let scope = "FROM <urn:g100> FROM NAMED <urn:a> FROM NAMED <urn:g000>
        FROM NAMED <urn:g127> FROM NAMED <urn:g128> FROM NAMED <urn:g128x>
        FROM NAMED <urn:g129> FROM NAMED <urn:g389> FROM NAMED <urn:z>";
    let q = format!("SELECT ?g {scope} WHERE {{ <urn:s> <urn:p> 100 . GRAPH ?g {{}} }}");
    let pin = db.prepare_query(None, &q, false)?;
    assert_eq!(pin.candidate_segments(), 6);
    let expected: Vec<_> = ["000", "127", "128", "128x", "129", "389"]
        .map(|id| vec![Some(format!("<urn:g{id}>"))])
        .into();
    assert_eq!(rows(pin.execute()?), expected);
    db.update("drop", "DROP GRAPH <urn:g128>; DROP GRAPH <urn:g128x>")?;
    for version in [None, Some(1)] {
        let snapshot = db.snapshot(version)?;
        for query in [
            q.clone(),
            format!("SELECT ?g ?v {scope} WHERE {{ GRAPH ?g {{ <urn:s> <urn:p> ?v }} }}"),
            "SELECT ?v WHERE { GRAPH <urn:g129> { <urn:s> <urn:p> ?v } }".into(),
        ] {
            let prepared = db.prepare_query(version, &query, false)?;
            assert_eq!(rows(prepared.execute()?), rows(snapshot.query(&query)?));
        }
    }
    assert_eq!(rows(pin.execute()?), expected);
    Ok(())
}

#[test]
fn masks_all_permutations_duplicates_and_reinsert() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("a", ADD)?;
    db.update(
        "b",
        "INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:a> <urn:other> 3 }",
    )?;
    let before = db.snapshot(None)?;
    assert_eq!(rows(before.query(ALL)?).len(), 2);
    db.update("del", "DELETE DATA { <urn:s> <urn:p> <urn:o> }")?;
    let mut after = db.snapshot(None)?;
    for q in [
        "?s <urn:p> ?o",
        "?s ?p <urn:o>",
        "<urn:s> ?p ?o",
        "<urn:s> <urn:p> ?o",
        "<urn:s> ?p <urn:o>",
        "?s <urn:p> <urn:o>",
        "<urn:s> <urn:p> <urn:o>",
    ] {
        for _ in 0..2 {
            assert_eq!(
                after.query(&format!("ASK {{ {q} }}"))?,
                Answer::Ask(false),
                "{q}"
            );
        }
    }
    assert_eq!(rows(after.query(ALL)?).len(), 1);
    assert_eq!(rows(after.query(NAMED)?).len(), 1);
    after.reader.policy.union = true;
    assert_eq!(rows(after.query(ALL)?).len(), 2);
    db.update("reinsert", ADD)?;
    assert_eq!(
        rows(db.snapshot(None)?.query(ALL)?),
        rows(before.query(ALL)?)
    );
    assert_eq!(rows(db.snapshot(None)?.query(NAMED)?).len(), 1);
    db.compact("compact")?;
    let current = db.snapshot(None)?;
    assert_eq!(current.reader.catalog.segments.len(), 2);
    assert_eq!(rows(current.query(ALL)?), rows(before.query(ALL)?));
    Ok(())
}

#[test]
fn reads_own_operations_and_preserves_blank_node_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut tx = db.begin("changes")?;
    let add = r#"INSERT DATA { _:a <urn:p> "Zdravo"@sr . GRAPH <urn:g> { _:a <urn:count> "01"^^<http://www.w3.org/2001/XMLSchema#integer> } }"#;
    tx.apply(add)?;
    assert_eq!(rows(tx.query(ALL)?).len(), 1);
    assert_eq!(db.snapshot(None)?.version, 0);
    tx.apply(MOVE)?;
    tx.apply(add)?;
    assert_eq!(rows(tx.query(ALL)?).len(), 1);
    assert_eq!(rows(tx.query(NAMED)?).len(), 3);
    assert_eq!(tx.commit()?.version, 1);
    db.update(
        "where",
        r#"INSERT { GRAPH ?g { _:marker <urn:for> ?s . _:marker <urn:copy> ?n } }
        WHERE { GRAPH ?g { ?s <urn:count> ?n } }"#,
    )?;
    let old = db.snapshot(None)?;
    assert_eq!(
        old.query(
            r#"ASK { GRAPH <urn:moved> { ?a <urn:value> "Zdravo"@sr }
         GRAPH <urn:g> { ?a <urn:count> "01"^^<http://www.w3.org/2001/XMLSchema#integer> }
         ?b <urn:p> "Zdravo"@sr FILTER(?a != ?b) }"#
        )?,
        Answer::Ask(true)
    );
    let q = "SELECT DISTINCT ?b WHERE { GRAPH ?g { ?b <urn:for> ?s . ?b <urn:copy> ?n } }";
    assert_eq!(rows(old.query(q)?).len(), 2);
    db.compact("compact")?;
    assert_eq!(
        rows(old.query(NAMED)?),
        rows(db.snapshot(None)?.query(NAMED)?)
    );
    db.update("delete", "DELETE WHERE { GRAPH ?g { ?s <urn:count> ?x } }")?;
    assert_eq!(rows(db.snapshot(None)?.query(NAMED)?).len(), 5);
    Ok(())
}

#[test]
fn graph_lifetimes_and_failed_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut tx = db.begin("rollback")?;
    assert!(tx.apply(&format!("{ADD}; CREATE GRAPH <urn:g>")).is_err());
    assert!(tx.commit().is_err());
    assert_eq!(db.snapshot(None)?.version, 0);
    db.update(
        "init",
        &format!(
            "{ADD}; INSERT DATA {{ GRAPH <urn:h> {{ <urn:a> <urn:name> 2 }} }}; CLEAR GRAPH <urn:g>"
        ),
    )?;
    let snap = db.snapshot(None)?;
    assert_eq!(rows(snap.query(GRAPHS)?).len(), 2);
    assert_eq!(snap.query("ASK { GRAPH <urn:g> {} }")?, Answer::Ask(true));
    db.update(
        "drop",
        "DROP GRAPH <urn:g>; DROP SILENT GRAPH <urn:g>; CLEAR DEFAULT",
    )?;
    let snap = db.snapshot(None)?;
    assert_eq!(snap.query("ASK { GRAPH <urn:g> {} }")?, Answer::Ask(false));
    assert_eq!(
        snap.query("ASK { GRAPH <urn:h> { <urn:a> <urn:name> 2 } }")?,
        Answer::Ask(true)
    );
    assert!(rows(snap.query(ALL)?).is_empty());
    db.update("again", "CREATE GRAPH <urn:g>; CLEAR NAMED")?;
    db.compact("empty")?;
    assert_eq!(rows(db.snapshot(None)?.query(GRAPHS)?).len(), 2);
    db.update("finish", "DROP ALL")?;
    assert!(rows(db.snapshot(None)?.query(GRAPHS)?).is_empty());
    assert!(db.update("no", "CLEAR GRAPH <urn:missing>").is_err());
    assert!(db.update("load", "LOAD <urn:file>").is_err());
    db.update("using", "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 2 } }; INSERT { ?s ?p ?o } USING <urn:g> WHERE { ?s ?p ?o }")?;
    assert_eq!(rows(db.snapshot(None)?.query(ALL)?).len(), 1);
    Ok(())
}

#[test]
fn racing_publication_and_stable_snapshot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let base = db.snapshot(None)?;
    let start = Barrier::new(4);
    let mut versions = thread::scope(|s| {
        let handles:Vec<_>=(0..4).map(|i|{
            let barrier=&start;
            let path=dir.path();
            s.spawn(move ||->Result<_>{
                let db=Database::local(path)?;
                let mut tx=db.begin(&format!("req-{i}"))?;
                tx.apply(&format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} . GRAPH <urn:g{i}> {{ <urn:s{i}> <urn:p> {i} }} }}"))?;
                assert_eq!(tx.base_version(),0);
                barrier.wait();
                Ok(tx.commit()?.version)
            })
        }).collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Result<Vec<_>>>()
    })?;
    versions.sort();
    assert_eq!(versions, [1, 2, 3, 4]);
    assert!(rows(base.query(ALL)?).is_empty());
    for v in 1..=4 {
        let snap = db.snapshot(Some(v))?;
        assert_eq!(rows(snap.query(ALL)?).len(), v as usize);
        assert_eq!(rows(snap.query(NAMED)?).len(), v as usize);
        assert_eq!(
            rows(snap.query("SELECT ?s WHERE { ?s <urn:p> ?n . GRAPH ?g { ?s <urn:p> ?n } }")?)
                .len(),
            v as usize
        );
    }
    assert_eq!(
        fs::read_dir(dir.path())?
            .flatten()
            .filter(|f| f.file_name().to_string_lossy().starts_with("tx-data-"))
            .count(),
        4
    );
    assert!(db.gc(1).is_err());
    drop(base);
    let mut stale = db.begin("stale")?;
    stale.apply(MOVE)?;
    assert!(db.gc(2).is_err());
    db.update("new", ADD)?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    db.update("stale", MOVE)?;
    assert!(rows(db.snapshot(None)?.query(ALL)?).is_empty());
    assert_eq!(db.gc(2)?.oldest, 5);
    assert!(db.snapshot(Some(4)).is_err());
    assert_eq!(db.snapshot(Some(5))?.version, 5);
    assert_eq!(db.gc(20)?.oldest, 5);
    assert!(db.gc(0).is_err());
    Ok(())
}

#[test]
fn request_id_and_read_dependent_conflicts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let add = "INSERT DATA { _:b <urn:p> 1 }";
    let mut a = db.begin("request")?;
    let mut b = db.begin("request")?;
    a.apply(add)?;
    b.apply(add)?;
    a.commit()?;
    let receipt = b.commit()?;
    assert!(receipt.replayed);
    assert_eq!(receipt.version, 1);
    let mut reading = db.begin("reader")?;
    reading.query(ALL)?;
    reading.apply(ADD)?;
    db.compact("next")?;
    assert!(reading.commit().unwrap_err().is::<Conflict>());
    db.gc(1)?;
    let retry = Database::local(dir.path())?.update("request", add)?;
    assert_eq!(retry.version, 1);
    assert!(retry.replayed);
    assert!(db.update("request", ADD).is_err());
    assert_eq!(rows(db.snapshot(None)?.query(ALL)?).len(), 1);
    Ok(())
}

#[test]
fn legacy_import_both_layouts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let path = dir.join("input.nt");
    let prepared = dir.join("prepared");
    fs::write(&path, "<urn:s> <urn:p> \"test\"@en .\n")?;
    prepare::prepare(&path, &prepared, "import")?;
    let old = dir.join("old");
    let packed = dir.join("packed");
    writer::from_prepared(
        [(prepared.as_path(), ""), (prepared.as_path(), "urn:g")],
        &old,
        Default::default(),
    )?;
    compact::compact(&old, &packed, 1 << 20)?;
    for (i, p) in [old, packed].iter().enumerate() {
        let db = Database::local(dir.join(i.to_string()))?;
        assert!(Database::local(p).is_err());
        db.import("import", p)?;
        assert!(db.import("import", p)?.replayed);
        assert!(db.import("again", p).is_err());
        let pin = serde_json::from_slice(&fs::read(p.join("pin.json"))?)?;
        let source = Reader::open(Box::new(Local(p.clone())), &pin, Default::default())?;
        for q in [ALL, NAMED] {
            assert_eq!(source.query(q)?, db.snapshot(None)?.query(q)?);
        }
    }
    Ok(())
}

#[test]
fn adaptive_and_general_joins_agree_after_delete_and_compaction() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut update = "INSERT DATA {".to_owned();
    for i in 0..1500 {
        update += &format!(" <urn:s{i}> <urn:kind> <urn:T> . <urn:s{i}> <urn:p> {i} .");
    }
    db.update("seed", &(update + "}"))?;
    db.update("change","DELETE { ?s <urn:p> ?v } INSERT { ?s <urn:p> 42 } WHERE { ?s <urn:p> ?v FILTER(?v < 100) }")?;
    let q = "SELECT ?s ?v WHERE { ?s <urn:kind> <urn:T> . ?s <urn:p> ?v }";
    let snap = db.snapshot(None)?;
    let optimized = rows(snap.query(q)?);
    assert_eq!(
        snap.reader.metrics().planning.planner_used,
        Planner::default().name()
    );
    #[cfg(feature = "lateral")]
    {
        let mut adaptive = db.snapshot(None)?;
        adaptive.reader.set_planner(Planner::Adaptive)?;
        assert_eq!(optimized, rows(adaptive.query(q)?));
        assert!(!adaptive.reader.metrics().joins.is_empty());
    }
    let mut general = db.snapshot(None)?;
    general.reader.set_planner(Planner::Stock)?;
    general.reader.policy.subject_cache = false;
    assert_eq!(optimized.len(), 1500);
    assert_eq!(optimized, rows(general.query(q)?));
    db.compact("rewrite")?;
    assert_eq!(optimized, rows(db.snapshot(None)?.query(q)?));
    Ok(())
}

#[test]
fn lazy_reader_survives_publication_between_two_rows() -> Result<()> {
    use s3graph::spareval::QueryableDataset;
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update("one", "INSERT DATA { <urn:a> <urn:p> 1 }")?;
    db.update("two", "INSERT DATA { <urn:b> <urn:p> 2 }")?;
    // Move the Reader out of its wrapper. The source must retain the lease.
    let reader = db.snapshot(None)?.reader;
    let mut iter = (&reader).internal_quads_for_pattern(None, None, None, Some(None));
    let first = iter.next().unwrap()?;
    let other = Database::local(tmp.path())?;
    thread::spawn(move || {
        other.update(
            "replace",
            "CLEAR DEFAULT; INSERT DATA { <urn:c> <urn:p> 3 }",
        )
    })
    .join()
    .unwrap()?;
    assert!(db.gc(1).is_err());
    let second = iter.next().unwrap()?;
    assert!(iter.next().is_none());
    let mut actual = [first.subject.to_string(), second.subject.to_string()];
    actual.sort();
    assert_eq!(actual, ["<urn:a>", "<urn:b>"]);
    drop(iter);
    drop(reader);
    db.gc(1)?;
    assert_eq!(rows(db.snapshot(None)?.query(ALL)?).len(), 1);
    Ok(())
}

#[test]
fn cli_reopens_old_versions_and_reports_conflicting_ids() -> Result<()> {
    use std::process::Command;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("db");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .current_dir(tmp.path())
            .arg("tx")
            .arg(&root)
            .args(args)
            .output()
    };
    fs::write(tmp.path().join("add.ru"), ADD)?;
    fs::write(tmp.path().join("clear.ru"), "CLEAR ALL")?;
    fs::write(tmp.path().join("ask.rq"), "ASK { ?s ?p ?o }")?;
    for id in ["add", "clear"] {
        assert!(
            run(&["update", "--id", id, &format!("{id}.ru")])?
                .status
                .success()
        );
    }
    let result = run(&["query", "--version", "1", "ask.rq"])?;
    assert!(result.status.success());
    let json: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(json["answer"]["Ask"], true);
    assert_eq!(json["version"], 1);
    assert!(
        !run(&["update", "--id", "add", "clear.ru"])?
            .status
            .success()
    );
    assert!(run(&["gc", "--keep", "1"])?.status.success());
    assert!(!run(&["status", "--version", "1"])?.status.success());
    Ok(())
}

#[test]
fn indexed_time_travel_diff_restore_and_retention() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    assert_eq!(db.snapshot_at(0)?.version, 0);
    let mut stamps = vec![0];
    for v in 1..=55 {
        let op = format!("INSERT DATA {{ GRAPH <urn:g> {{ <urn:s> <urn:p> {v} }} }}");
        db.update(&format!("c{v}"), &op)?;
        let current = db.snapshot(None)?;
        assert!(!current.reader.catalog.is_materialized());
        let time = current.timestamp_micros.unwrap();
        assert!(time > stamps[v - 1]);
        stamps.push(time);
    }
    let db = Database::local(tmp.path())?;
    for v in [1, 2, 23, 24, 25, 47, 48, 49, 54, 55] {
        db.take_io();
        let at = db.snapshot_at(stamps[v])?;
        assert!(db.take_io().reads < 10, "walked history");
        assert_eq!(at.version, v as u64);
        assert_eq!(rows(at.query(NAMED)?).len(), v);
        assert_eq!(db.snapshot_at(stamps[v] - 1)?.version, v as u64 - 1);
        assert_eq!(
            db.snapshot(Some(v as u64))?.timestamp_micros,
            Some(stamps[v])
        );
    }
    assert_eq!(db.snapshot_at(u64::MAX)?.version, 55);
    let old = db.snapshot(Some(49))?;
    let change = db.diff(24, 49)?;
    assert_eq!(change.added.len(), 25);
    assert!(change.removed.is_empty());
    let reverse = db.diff(49, 24)?;
    assert_eq!(change.added, reverse.removed);
    let mut stale = db.begin("stale")?;
    stale.apply("DELETE WHERE { GRAPH <urn:g> { ?s ?p ?o } }")?;
    assert_eq!(db.restore("back", 24)?.version, 56);
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    assert!(db.restore("back", 24)?.replayed);
    assert!(db.restore("back", 25).is_err());
    assert_eq!(rows(old.query(NAMED)?).len(), 49);
    assert_eq!(rows(db.snapshot(None)?.query(NAMED)?).len(), 24);
    assert!(db.gc(2).is_err());
    drop(old);
    db.gc(2)?;
    assert!(db.snapshot_at(stamps[54]).is_err());
    assert!(db.snapshot(Some(24)).is_err());
    assert!(db.restore("back", 24)?.replayed);
    assert_eq!(db.snapshot_at(stamps[55])?.version, 55);
    assert_eq!(rows(db.snapshot(None)?.query(NAMED)?).len(), 24);
    db.update("new", ADD)?;
    db.gc(2)?;
    assert_eq!(db.snapshot(Some(56))?.version, 56);
    assert_eq!(rows(db.snapshot(None)?.query(NAMED)?).len(), 25);
    assert!(
        db.update("c1", "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }")?
            .replayed
    );
    Ok(())
}

#[test]
fn tree_diff_uses_visible_rdf_and_tracks_empty_graph_names() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("a", &format!("{ADD}; CREATE GRAPH <urn:empty>"))?;
    db.update("duplicate", ADD)?;
    let d = db.diff(1, 2)?;
    assert!(d.added.is_empty() && d.removed.is_empty());
    db.update("del","DROP GRAPH <urn:empty>; CREATE GRAPH <urn:new>; DELETE DATA { <urn:s> <urn:p> <urn:o> }; INSERT DATA { GRAPH <urn:g> { _:a <urn:q> \"čaj\"@sr } }")?;
    let d = db.diff(1, 3)?;
    assert_eq!(d.dropped_graphs, ["urn:empty"]);
    assert_eq!(d.created_graphs, ["urn:new"]);
    assert_eq!(d.removed, ["<urn:s> <urn:p> <urn:o> ."]);
    assert_eq!(d.added.len(), 1);
    assert!(d.added[0].ends_with("<urn:q> \"čaj\"@sr <urn:g> ."));
    db.compact("compact")?;
    let d = db.diff(3, 4)?;
    assert!(d.added.is_empty() && d.removed.is_empty());
    db.restore("zero", 0)?;
    assert!(rows(db.snapshot(None)?.query(GRAPHS)?).is_empty());
    db.restore("reopen", 3)?;
    let d = db.diff(3, 6)?;
    assert!(d.added.is_empty() && d.removed.is_empty());
    db.gc(1)?;
    assert_eq!(rows(db.snapshot(None)?.query(NAMED)?).len(), 2);
    Ok(())
}

#[test]
fn cli_timestamp_diff_and_restore() -> Result<()> {
    use std::process::Command;
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path().join("db"))?.into_graph_store()?;
    db.update("a", ADD)?;
    db.update("b", "DROP ALL")?;
    fs::write(tmp.path().join("ask.rq"), "ASK { ?s ?p ?o }")?;
    let run = |args: &[&str]| -> Result<serde_json::Value> {
        let out = Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .current_dir(tmp.path())
            .args(["tx", "db"])
            .args(args)
            .output()?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    };
    let stamp = run(&["status", "--version", "1"])?;
    let t = stamp["timestamp"].as_str().unwrap();
    assert_eq!(run(&["query", "--at", t, "ask.rq"])?["answer"]["Ask"], true);
    assert_eq!(
        run(&["diff", "1", "2"])?["removed"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(run(&["restore", "--id", "c", "1"])?["version"], 3);
    assert_eq!(run(&["query", "ask.rq"])?["answer"]["Ask"], true);
    Ok(())
}

#[test]
fn oversized_insert_keeps_one_blank_scope_and_one_publication() -> Result<()> {
    use std::fmt::Write;
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    let literal = "x".repeat(60_000);
    let mut text = String::from("INSERT DATA { _:a <urn:left> 1 . <urn:d> <urn:p> 1 .\n");
    for i in 0..560 {
        writeln!(text, "<urn:s{i}> <urn:v> \"{literal}\" .")?;
    }
    text.push_str("<urn:d> <urn:p> 1 . GRAPH <urn:g> { _:a <urn:right> 2 } }");
    assert!(text.len() > 32 << 20);
    let mut tx = db.begin("large")?;
    tx.apply(&text)?;
    let ask = "ASK { ?b <urn:left> 1 . GRAPH <urn:g> { ?b <urn:right> 2 } }";
    assert_eq!(tx.query(ask)?, Answer::Ask(true));
    assert_eq!(db.snapshot(None)?.version, 0);
    assert_eq!(tx.commit()?.version, 1);
    let db = Database::local(tmp.path())?;
    assert!(db.update("large", &text)?.replayed);
    let snap = db.snapshot(None)?;
    assert_eq!(snap.version, 1);
    assert_eq!(snap.query(ask)?, Answer::Ask(true));
    assert_eq!(
        rows(snap.query("SELECT ?s WHERE { ?s <urn:p> 1 }")?).len(),
        1
    );
    let select = "SELECT ?s WHERE { ?s <urn:v> ?v }";
    assert_eq!(rows(snap.query(select)?).len(), 560);

    // The text is tiny, but the two templates expand to more than 64 MiB.
    let replace = "DELETE { ?s <urn:v> ?v } INSERT { ?s <urn:w> ?v }
                   WHERE { ?s <urn:v> ?v }";
    let mut aborted = db.begin("aborted")?;
    aborted.apply(replace)?;
    assert!(aborted.apply("INSERT DATA {").is_err());
    assert!(aborted.commit().is_err());
    assert_eq!(db.snapshot(None)?.version, 1);
    assert_eq!(db.update("move", replace)?.version, 2);
    let moved = db.snapshot(None)?;
    assert!(rows(moved.query(select)?).is_empty());
    assert_eq!(
        rows(moved.query("SELECT ?s WHERE { ?s <urn:w> ?v }")?).len(),
        560
    );
    assert_eq!(rows(snap.query(select)?).len(), 560);
    Ok(())
}

#[test]
fn borrowed_insert_is_one_segment_per_graph_and_atomic() -> Result<()> {
    use std::fmt::Write;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut text = String::from("INSERT DATA { GRAPH <urn:g> {\n");
    let value = "x".repeat(60_000);
    for i in 0..560 {
        writeln!(text, "<urn:s{i}> <urn:p> \"{value}{i}\" .")?;
    }
    text.push_str("} GRAPH <urn:g> { <urn:s0> <urn:p> \"");
    text.push_str(&value);
    text.push_str("0\" } }");
    assert!(text.len() > 32 << 20);
    let mut tx = db.begin("one")?;
    tx.apply(&text)?;
    let ask = "ASK { GRAPH <urn:g> { <urn:s0> <urn:p> ?v } }";
    assert_eq!(tx.query(ask)?, Answer::Ask(true));
    assert_eq!(db.snapshot(None)?.version, 0);
    tx.commit()?;
    let snap = db.snapshot(None)?;
    assert_eq!(snap.reader.catalog.segment_count(), 1);
    assert_eq!(
        rows(snap.query("SELECT ?s WHERE { GRAPH <urn:g> { ?s <urn:p> ?v } }")?).len(),
        560
    );
    assert!(db.update("one", &text)?.replayed);
    assert!(db.update("one", ADD).is_err());
    assert!(
        db.update("bad", "INSERT DATA { <urn:a> <urn:b> <urn:c> } trailing")
            .is_err()
    );
    assert_eq!(db.snapshot(None)?.version, 1);
    Ok(())
}

#[test]
fn a_hundred_graphs_share_one_verified_object_at_insert_time() -> Result<()> {
    use std::fmt::Write;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut request = String::from("INSERT DATA {");
    let mut expected = Vec::new();
    for i in 0..100 {
        writeln!(
            request,
            "GRAPH <urn:g{i:02}> {{ <urn:s> <urn:p> <urn:o{i}> }}"
        )?;
        expected.push(vec![
            Some(format!("<urn:g{i:02}>")),
            Some(format!("<urn:o{i}>")),
        ]);
    }
    request.push('}');
    let query = "SELECT ?g ?o WHERE { GRAPH ?g { <urn:s> <urn:p> ?o } }";
    db.update("pack-on-insert", &request)?;
    let io = db.take_io();
    assert_eq!((io.writes, io.data_reads), (3, 1)); // RDF, version, HEAD
    assert_eq!(io.data_read_bytes, io.data_written_bytes);
    let db = Database::local(dir.path())?;
    let view = db.snapshot(None)?;
    let catalog = &view.reader.catalog;
    assert_eq!((catalog.segment_count(), catalog.object_count()), (100, 1));
    let mut offset = 0;
    for i in 0..100 {
        let len = catalog.segment_bytes(i);
        let range = catalog.range(i, 0, len)?;
        assert_eq!(
            (range.id, range.start, range.end),
            (0, offset, offset + len)
        );
        offset += len;
    }
    assert_eq!(offset, io.data_written_bytes);
    assert_eq!(rows(view.query(query)?), expected);
    let fixed = "SELECT ?o WHERE { GRAPH <urn:g57> { <urn:s> <urn:p> ?o } }";
    let chosen = db.prepare_query(None, fixed, false)?;
    assert_eq!(chosen.candidate_segments(), 1);
    assert_eq!(
        rows(chosen.execute()?),
        vec![vec![Some("<urn:o57>".to_owned())]]
    );
    db.take_io();
    assert!(db.update("pack-on-insert", &request)?.replayed);
    assert_eq!(db.take_io().data_written_bytes, 0);
    assert!(db.pack("nothing-loose", 8 << 20)?.is_none());
    Ok(())
}

#[test]
fn streamed_insert_preserves_graph_scope_and_defers_compound_updates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let request = r#"PREFIX ex: <urn:>
        INSERT DATA {
            <urn:s> <urn:p> <urn:o> .
            GRAPH ex:g { ex:s ex:p ex:o . _:same ex:p "x"@EN ; ex:q 1,2 }
            GRAPH ex:h { ex:s ex:p ex:o . _:same ex:r "line\n" }
            GRAPH ex:g { <urn:s> <urn:p> <urn:o> }
        };"#;
    let mut tx = db.begin("mixed")?;
    tx.apply(request)?;
    assert_eq!(rows(tx.query(ALL)?).len(), 1);
    assert_eq!(
        rows(tx.query("SELECT ?g WHERE { GRAPH ?g { <urn:s> <urn:p> <urn:o> } }")?).len(),
        2
    );
    assert_eq!(
        tx.query(
            r#"PREFIX ex: <urn:> ASK {
        GRAPH ex:g { ?b ex:p "x"@en ; ex:q 1,2 }
        GRAPH ex:h { ?b ex:r "line\n" }
    }"#
        )?,
        Answer::Ask(true)
    );
    tx.commit()?;
    let first = db.snapshot(None)?;
    assert_eq!(first.reader.catalog.segment_count(), 3);
    assert_eq!(first.reader.catalog.object_count(), 1);
    db.update(
        "compound",
        "INSERT DATA { GRAPH <urn:h> { <urn:x> <urn:y> <urn:z> } }; CLEAR GRAPH <urn:g>",
    )?;
    let now = db.snapshot(None)?;
    assert_eq!(rows(now.query(NAMED)?).len(), 3);
    assert_eq!(rows(first.query(NAMED)?).len(), 6);
    assert!(
        db.update(
            "bad",
            "INSERT DATA { _:x <urn:p> 1 }; INSERT DATA { _:x <urn:p> 2 }"
        )
        .is_err()
    );
    assert_eq!(db.snapshot(None)?.version, 2);
    Ok(())
}

#[test]
fn streams_keep_their_pinned_view_and_private_changes() -> Result<()> {
    use s3graph::query::QueryStream;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "initial",
        "INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }",
    )?;
    let snap = db.snapshot(None)?;
    let prepared = db.prepare_query(None, ALL, false)?;
    let QueryStream::Select { mut rows, .. } = prepared.execute_stream()? else {
        panic!()
    };
    let first = rows.next().unwrap()?;
    db.update(
        "replace",
        "CLEAR DEFAULT; INSERT DATA { <urn:c> <urn:p> 3 }",
    )?;
    let last = rows.next().unwrap()?;
    assert!(rows.next().is_none());
    assert_ne!(first, last);
    assert_eq!(snap.query_stream(ALL)?.collect()?, prepared.execute()?);
    let mut tx = db.begin("private")?;
    tx.apply("INSERT DATA { <urn:z> <urn:p> 4 }")?;
    let private = tx.query_with(ALL, |s| s.collect())?;
    assert_eq!(self::rows(private).len(), 2);
    assert_eq!(self::rows(db.snapshot(None)?.query(ALL)?).len(), 1);
    Ok(())
}

#[test]
fn streamed_cli_json_matches_answers_and_reports_final_metrics() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = Database::local(temp.path())?.into_graph_store()?;
    db.update("seed", ADD)?;
    let path = temp.path().join("query.rq");
    for query in [
        "SELECT ?missing ?v WHERE { VALUES ?v { \"a\\n\\\"b\"@es \"a\\n\\\"b\"@es } }",
        "SELECT ?o WHERE { ?s <urn:absent> ?o }",
        "ASK { ?s <urn:p> ?o }",
        "CONSTRUCT { ?s <urn:p> ?o } WHERE { { ?s <urn:p> ?o } UNION { GRAPH ?g { ?s <urn:p> ?o } } }",
    ] {
        fs::write(&path, query)?;
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("tx")
            .arg(temp.path())
            .arg("query")
            .arg(&path)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(json["version"], 1);
        assert_eq!(
            json["answer"],
            serde_json::to_value(db.read(None)?.query(query)?)?
        );
        if query.starts_with("CONSTRUCT") {
            assert_eq!(json["answer"]["Graph"].as_array().unwrap().len(), 1);
            assert_eq!(json["metrics"]["yielded"], 2);
        }
    }
    Ok(())
}

#[test]
fn identical_segments_are_reused_before_upload_and_only_when_visible() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed", ADD)?;
    let initial = db.take_io().data_written_bytes;
    assert!(initial > 0);
    let mut segments = s3graph::tx::InsertFilter::new(0);
    segments.update(&db, "repeat", ADD)?;
    let io = db.take_io();
    assert_eq!(
        (io.data_reads, io.data_written_bytes, io.deduplicated_bytes),
        (0, 0, initial)
    );
    assert!(db.update("repeat", ADD)?.replayed);
    assert_eq!(db.take_io().deduplicated_bytes, 0);

    let mut mixed = db.begin("mixed")?;
    segments.insert_nquads(
        &mut mixed,
        b"<urn:s> <urn:p> <urn:o> <urn:g> .\n<urn:s> <urn:p> <urn:o> <urn:h> .",
    )?;
    mixed.commit()?;
    let io = db.take_io();
    assert!(io.deduplicated_bytes > 0 && io.data_written_bytes > 0);
    assert_eq!(rows(db.snapshot(None)?.query(NAMED)?).len(), 2);
    let mut stale = db.begin("stale")?;
    segments.apply(&mut stale, ADD)?;
    db.update("remove", "DELETE DATA { <urn:s> <urn:p> <urn:o> }")?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    db.update("stale", ADD)?;
    assert_eq!(rows(db.snapshot(None)?.query(ALL)?).len(), 1);

    let pair = "INSERT DATA { <urn:a> <urn:p> 1, 2 }";
    db.update("pair", pair)?;
    db.update("mask", "DELETE DATA { <urn:a> <urn:p> 1 }")?;
    db.take_io();
    db.update("restore-pair", pair)?;
    assert!(db.take_io().data_written_bytes > 0);
    assert_eq!(rows(db.snapshot(None)?.query(ALL)?).len(), 3);
    let blanks = "INSERT DATA { _:b <urn:p> \"test\"@en }";
    db.update("blank1", blanks)?;
    db.update("blank2", blanks)?;
    assert_eq!(rows(db.snapshot(None)?.query(ALL)?).len(), 5);
    Ok(())
}

#[test]
fn racing_identical_appends_keep_one_visible_segment_per_graph() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut a = db.begin("a")?;
    let mut b = db.begin("b")?;
    a.apply(ADD)?;
    b.apply(ADD)?;
    a.commit()?;
    assert_eq!(b.commit()?.conflicts, 1);
    assert_eq!(db.snapshot(None)?.reader.catalog.segment_count(), 2);
    assert_eq!(rows(db.snapshot(None)?.query(ALL)?).len(), 1);
    Ok(())
}

#[test]
fn optimistic_writes_keep_cas_history_receipts_and_gc_fences() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    assert!(!db.optimistic_write());
    let db = db.with_optimistic_write(true)?;
    assert!(db.optimistic_write());
    assert_eq!(db.update("one", ADD)?.version, 1);
    let before = db.snapshot(Some(1))?;
    let mut stale = db.begin("stale")?;
    stale.apply(MOVE)?;
    assert_eq!(db.update("next", "CLEAR DEFAULT")?.version, 2);
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    assert_eq!(rows(before.query(ALL)?).len(), 1);
    assert!(db.gc(1).is_err());
    drop(before);
    assert!(rows(db.snapshot(None)?.query(ALL)?).is_empty());
    assert!(db.update("one", ADD)?.replayed);
    assert!(db.update("one", MOVE).is_err());
    assert_eq!(db.gc(1)?.oldest, 2);
    drop(db);
    let reopened = Database::local(dir.path())?;
    assert!(!reopened.optimistic_write());
    assert!(reopened.snapshot(Some(1)).is_err());
    assert_eq!(rows(reopened.snapshot(None)?.query(NAMED)?).len(), 1);
    Ok(())
}
