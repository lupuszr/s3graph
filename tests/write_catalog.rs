//! Equivalence of scoped writes, full expansion and shared immutable pages.
use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{Conflict, Database, GroupUpdate, Options, WriteOptions},
};

const SEED: &str = "INSERT DATA {
    <urn:s> <urn:p> 10 .
    GRAPH <urn:a> { <urn:s> <urn:p> 10, 11 }
    GRAPH <urn:b> { <urn:s> <urn:p> 12 }
    GRAPH <urn:c> { <urn:s> <urn:p> 13 }
    GRAPH <urn:d> { <urn:s> <urn:p> 14 }
}";
const NAMED: &str = "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }";
const DEFAULT: &str = "SELECT * WHERE { ?s ?p ?o }";
const GRAPHS: &str = "SELECT ?g WHERE { GRAPH ?g {} }";

fn sorted(mut a: Answer) -> Answer {
    if let Answer::Select { rows, .. } = &mut a {
        rows.sort();
    }
    a
}

fn contents(db: &Database, v: Option<u64>) -> Result<Vec<Answer>> {
    let reader = db.snapshot(v)?;
    [NAMED, DEFAULT, GRAPHS]
        .map(|q| reader.query(q).map(sorted))
        .into_iter()
        .collect()
}

#[test]
fn scoped_updates_preserve_other_parts_graph_existence_and_history() -> Result<()> {
    let cases = [
        SEED,
        "CREATE GRAPH <urn:empty>",
        "INSERT DATA { GRAPH <urn:a> { <urn:s> <urn:p> 10, 15 } }",
        "DELETE DATA { GRAPH <urn:a> { <urn:s> <urn:p> 10 } }",
        "DELETE { GRAPH <urn:c> { ?s <urn:p> ?old } }
         INSERT { GRAPH <urn:e> { ?s <urn:q> ?v } }
         WHERE { GRAPH <urn:c> { ?s <urn:p> ?old } GRAPH <urn:b> { ?s <urn:p> ?v } }",
        "INSERT { GRAPH <urn:f> { ?s <urn:q> ?v } } WHERE { ?s <urn:p> ?v }",
        "DELETE WHERE { GRAPH <urn:b> { ?s ?p ?o } };
         DROP GRAPH <urn:empty>; CREATE GRAPH <urn:other>;
         INSERT DATA { GRAPH <urn:b> { <urn:s> <urn:p> 16 } };
         INSERT { GRAPH <urn:f> { ?s <urn:q> ?v } } WHERE { GRAPH <urn:b> { ?s <urn:p> ?v } }",
        "CLEAR GRAPH <urn:f>; DROP SILENT GRAPH <urn:missing>; CLEAR DEFAULT",
        "DROP GRAPH <urn:d>; INSERT DATA { GRAPH <urn:d> { <urn:s> <urn:p> 14 } }",
        "DELETE { GRAPH ?g { ?s <urn:q> ?v } } WHERE { GRAPH ?g { ?s <urn:q> ?v } }",
        "INSERT { GRAPH <urn:z> { ?s <urn:p> ?o } } USING <urn:b> WHERE { ?s <urn:p> ?o }",
        "DELETE { GRAPH <urn:b> { ?s <urn:p> ?o } } WHERE { GRAPH <urn:b> { ?s <urn:p> ?o } FILTER EXISTS { GRAPH <urn:d> { ?s ?p ?v } } }",
        "CLEAR NAMED",
        "DROP ALL",
    ];
    let dir = tempfile::tempdir()?;
    let control = Database::local(dir.path().join("full"))?.with_write_options(WriteOptions {
        shared_cache: false,
        selective: false,
    })?;
    for (i, case) in cases.iter().enumerate() {
        control.update(&format!("save{i}"), case)?;
    }
    for (shared_cache, selective, prune) in [
        (true, false, false),
        (false, true, false),
        (true, true, false),
        (true, true, true),
        (false, true, true),
    ] {
        let path = dir
            .path()
            .join(format!("{shared_cache}-{selective}-{prune}"));
        let db = Database::local(&path)?
            .with_write_options(WriteOptions {
                shared_cache,
                selective,
            })?
            .with_writer_graph_pruning(prune)?;
        for (i, case) in cases.iter().enumerate() {
            let id = format!("save{i}");
            let commit = db.update(&id, case)?;
            assert_eq!(commit.version, i as u64 + 1);
            assert!(db.update(&id, case)?.replayed);
        }
        drop(db);
        let db = Database::local(&path)?;
        for v in 1..=cases.len() as u64 {
            assert_eq!(
                contents(&db, Some(v))?,
                contents(&control, Some(v))?,
                "version {v}"
            );
        }
        db.restore("restore", 7)?;
        db.gc(1)?;
        assert_eq!(contents(&db, None)?, contents(&control, Some(7))?);
    }
    Ok(())
}

#[test]
fn widening_keeps_private_changes_in_packed_segment_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed", SEED)?;
    db.update("empty", "CREATE GRAPH <urn:empty>")?;
    let old = db.snapshot(None)?;
    let mut tx = db.begin("edit")?;
    tx.apply(
        "DROP GRAPH <urn:b>; CLEAR DEFAULT; CREATE GRAPH <urn:new>;
              DELETE DATA { GRAPH <urn:c> { <urn:s> <urn:p> 13 } };
              INSERT DATA { GRAPH <urn:c> { <urn:s> <urn:p> 99 } }",
    )?;
    assert_eq!(tx.query("ASK { GRAPH <urn:b> {} }")?, Answer::Ask(false));
    assert_eq!(
        tx.query("ASK { GRAPH <urn:new> {} GRAPH <urn:empty> {} GRAPH <urn:d> { ?s ?p ?o } }")?,
        Answer::Ask(true)
    );
    assert_eq!(tx.query("ASK { ?s ?p ?o }")?, Answer::Ask(false));
    assert_eq!(
        tx.query("ASK { GRAPH <urn:c> { ?s ?p 13 } }")?,
        Answer::Ask(false)
    );
    tx.apply("DELETE WHERE { GRAPH <urn:a> { ?s ?p ?o } }")?;
    let expected = sorted(tx.query(NAMED)?);
    tx.commit()?;
    assert_eq!(old.query("ASK { GRAPH <urn:b> {} }")?, Answer::Ask(true));
    assert_eq!(contents(&db, None)?[0], expected);
    let mut tx = db.begin("edit2")?;
    tx.apply("DROP GRAPH <urn:d>")?;
    tx.apply("DELETE WHERE { GRAPH <urn:c> { ?s ?p ?o } }")?;
    tx.commit()?;
    assert_eq!(
        db.snapshot(None)?.query("ASK { GRAPH ?g { ?s ?p ?o } }")?,
        Answer::Ask(false)
    );
    Ok(())
}

#[test]
fn fresh_head_even_after_lost_group_and_concurrent_delete() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed", SEED)?;
    let group = db.begin_group()?;
    let edits = [
        GroupUpdate::Sparql {
            id: "a",
            text: "DROP GRAPH <urn:a>",
        },
        GroupUpdate::Sparql {
            id: "b",
            text: "DELETE WHERE { GRAPH <urn:b> { ?s ?p ?o } }",
        },
    ];
    Database::local(dir.path())?.update("other", "DROP GRAPH <urn:c>")?;
    assert!(group.commit(&edits, None).unwrap_err().is::<Conflict>());
    db.begin_group()?
        .commit(&edits, None)?
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(
        db.snapshot(Some(3))?
            .query("ASK { GRAPH <urn:b> { ?s ?p ?o } }")?,
        Answer::Ask(true)
    );
    let now = db.snapshot(None)?;
    for name in ["a", "b", "c"] {
        assert_eq!(
            now.query(&format!("ASK {{ GRAPH <urn:{name}> {{ ?s ?p ?o }} }}"))?,
            Answer::Ask(false)
        );
    }
    assert_eq!(
        now.query("ASK { GRAPH <urn:d> { ?s ?p ?o } }")?,
        Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn writer_hits_are_bounded_and_optional() -> Result<()> {
    for budget in [0, 1, 8 << 20] {
        let dir = tempfile::tempdir()?;
        let db = Database::local_with_options(
            dir.path(),
            Options {
                cache_bytes: budget,
                ..Default::default()
            },
        )?;
        db.update("seed", SEED)?;
        db.take_io();
        db.update("drop", "DROP GRAPH <urn:b>")?;
        let io = db.take_io();
        assert_eq!(io.metadata_hits > 0, budget > 1);
        assert!(io.reads > 0 && io.writes > 0);
        assert!(db.update("again", "DROP GRAPH <urn:b>").is_err());
    }
    Ok(())
}

#[test]
fn fixed_graph_skips_catalog_ranges_but_variable_graph_visits_every_part() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let setup = Database::local(dir.path())?;
    let mut data = "INSERT DATA {".to_owned();
    for n in 0..512 {
        data += &format!(" GRAPH <urn:g{n:04}> {{ <urn:s> <urn:p> {n} }}");
    }
    data.push('}');
    setup.update("seed", &data)?;
    // Move the current root away from the bulk-loaded leaves.
    setup.update(
        "tail",
        "INSERT DATA { GRAPH <urn:zzz> { <urn:s> <urn:q> 5 } }",
    )?;
    let inspect = |selective, prune, update: &str| -> Result<u64> {
        let db = Database::local(dir.path())?.with_writer_graph_pruning(prune)?;
        let db = if selective {
            db
        } else {
            db.with_write_options(WriteOptions {
                selective: false,
                ..Default::default()
            })?
        };
        let mut tx = db.begin("inspect")?;
        db.take_io();
        tx.apply(update)?;
        Ok(db.take_io().read_bytes)
    };
    let fixed = "DROP GRAPH <urn:g0000>";
    let dynamic = "DELETE WHERE { GRAPH ?g { <urn:s> <urn:unrelated> ?o } }";
    assert!(inspect(true, false, fixed)? < inspect(false, false, fixed)?);
    assert_eq!(
        inspect(true, true, dynamic)?,
        inspect(false, false, dynamic)?
    );
    // Many absent keys make the approximate part summaries admit unrelated
    // leaves, while the exact directory can rule out the entire parts tree.
    let missing = (0..64)
        .map(|i| format!("DROP SILENT GRAPH <urn:g{i:04}-absent>"))
        .collect::<Vec<_>>()
        .join(";");
    let with = inspect(true, true, &missing)?;
    let without = inspect(true, false, &missing)?;
    assert!(with < without, "pruned {with} B, baseline {without} B");
    assert_eq!(
        setup
            .snapshot(None)?
            .query("ASK { GRAPH <urn:g0000> { ?s ?p 0 } }")?,
        Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn batch_isolates_blank_labels_scopes_and_retries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed", SEED)?;
    let docs = [
        "PREFIX x: <urn:a:> INSERT DATA { GRAPH <urn:a> { _:n x:p 1 } }",
        "PREFIX x: <urn:b:> INSERT DATA { GRAPH <urn:b> { _:n x:p 2 } }",
        "DELETE { GRAPH <urn:a> { <urn:s> <urn:p> 11 } } INSERT { GRAPH <urn:e> { ?s <urn:r> 5 } } WHERE { GRAPH <urn:b> { ?s <urn:b:p> 2 } }",
    ];
    let c = db.update_batch("batch", &docs)?;
    assert_eq!(c.version, 2);
    assert!(db.update_batch("batch", &docs)?.replayed);
    assert!(db.update_batch("batch", &docs[..2]).is_err());
    let q = "ASK { GRAPH <urn:a> { ?a <urn:a:p> 1 } GRAPH <urn:b> { ?b <urn:b:p> 2 } GRAPH <urn:e> { ?b <urn:r> 5 } FILTER (?a != ?b) GRAPH <urn:d> { <urn:s> <urn:p> 14 } FILTER NOT EXISTS { GRAPH <urn:a> { <urn:s> <urn:p> 11 } } }";
    assert_eq!(db.snapshot(None)?.query(q)?, Answer::Ask(true));
    assert_eq!(db.snapshot(Some(1))?.query(q)?, Answer::Ask(false));
    let mut aborted = db.begin("bad")?;
    assert!(
        aborted
            .apply_batch(&["PREFIX a: <urn:a:> CLEAR ALL", "INSERT DATA { a:s a:p 2 }"])
            .is_err()
    );
    assert!(aborted.commit().is_err());
    let mut stale = db.begin("edit")?;
    stale.apply_batch(&["CLEAR GRAPH <urn:b>", "CREATE GRAPH <urn:f>"])?;
    db.update("win", "CREATE GRAPH <urn:w>")?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    assert_eq!(db.snapshot(None)?.query(q)?, Answer::Ask(true));
    Ok(())
}

#[test]
fn missing_graph_pruning_is_pinned_and_keeps_default_and_batch_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_writer_graph_pruning(true)?;
    db.update("seed", SEED)?;
    let edit = "DROP SILENT GRAPH <urn:new>";
    let mut stale = db.begin("drop")?;
    stale.apply(edit)?;
    Database::local(dir.path())?.update(
        "create",
        "INSERT DATA { GRAPH <urn:new> { <urn:n> <urn:p> 1 } }",
    )?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    db.update("drop", edit)?;
    assert!(db.update("absent", "DROP GRAPH <urn:new>").is_err());
    assert_eq!(
        db.snapshot(Some(2))?
            .query("ASK { GRAPH <urn:new> { ?s ?p 1 } }")?,
        Answer::Ask(true)
    );
    db.update_batch(
        "mixed",
        &[
            "DROP SILENT GRAPH <urn:missing>; CREATE GRAPH <urn:new>",
            "INSERT { GRAPH <urn:new> { ?s <urn:x> ?o } } WHERE { ?s <urn:p> ?o }",
            "CLEAR DEFAULT; INSERT { ?s <urn:q> ?o } WHERE { GRAPH <urn:new> { ?s <urn:x> ?o } }",
            "DROP GRAPH <urn:new>; DROP SILENT GRAPH <urn:missing>",
        ],
    )?;
    let reader = db.snapshot(None)?;
    assert_eq!(
        reader.query("ASK { <urn:s> <urn:q> 10 . GRAPH <urn:b> { <urn:s> <urn:p> 12 } }")?,
        Answer::Ask(true)
    );
    assert_eq!(reader.query("ASK { ?s <urn:p> ?o }")?, Answer::Ask(false));
    assert_eq!(
        reader.query("ASK { GRAPH <urn:new> {} }")?,
        Answer::Ask(false)
    );
    Ok(())
}
