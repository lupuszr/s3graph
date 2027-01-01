//! Independent revision handles, concurrency, replay and retention.
use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{Conflict, Database, GraphDatabase, GroupUpdate, HistoryError},
};
use std::fs;

const A: &str = "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }";
const B: &str = "INSERT DATA { GRAPH <urn:b> { <urn:y> <urn:p> 2 } }";
const DEL: &str = "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }";
const ASK: &str = "ASK { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }";
const OTHER: &str = "ASK { GRAPH <urn:b> { <urn:y> <urn:p> 2 } }";

#[test]
fn graph_restore_uses_its_own_precondition_and_keeps_other_writers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || GraphDatabase::local(dir.path()).map(|db| db.with_graph_history(true));
    let db = open()?;
    let first = db.update("one", A)?.revision.unwrap();
    assert!(db.update("one", B)?.revision.is_some()); // graph-scoped idempotency
    let empty = db.update("two", DEL)?.revision.unwrap();
    assert!(
        db.restore_graph("stale", "urn:a", &first, &first)
            .unwrap_err()
            .is::<Conflict>()
    );
    let peer = open()?;
    peer.update("add", "INSERT DATA { GRAPH <urn:b> { <urn:z> <urn:p> 3 } }")?;
    assert_eq!(
        db.read_revision("urn:a", &first)?.query(ASK)?,
        Answer::Ask(true)
    );
    assert_eq!(
        db.read_revision("urn:a", &first)?.query(OTHER)?,
        Answer::Ask(false)
    );
    assert_eq!(
        db.read_revision("urn:a", &empty)?.query(ASK)?,
        Answer::Ask(false)
    );
    assert!(db.read_revision("urn:b", &first).is_err());
    let restored = db
        .restore_graph("r", "urn:a", &first, &empty)?
        .revision
        .unwrap();
    assert!(db.restore_graph("r", "urn:a", &first, &empty)?.replayed);
    assert_eq!(
        peer.read(None)?
            .query("ASK { GRAPH <urn:b> { <urn:z> <urn:p> 3 } }")?,
        Answer::Ask(true)
    );
    assert_eq!(peer.read(None)?.query(ASK)?, Answer::Ask(true));
    let second = db.update("again", DEL)?.revision.unwrap();
    assert_eq!(db.read(None)?.query(ASK)?, Answer::Ask(false));
    let replay = peer.update("one", A)?;
    assert!(replay.replayed);
    assert_eq!(replay.revision.as_deref(), Some(&*first));
    assert!(peer.update("one", DEL).is_err());
    assert_eq!(peer.graph_revisions("urn:a")?.len(), 4);
    assert!(!fs::read_dir(dir.path())?.any(|p| {
        p.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("tx-gh-")
    }));
    let pin = db.read_revision("urn:a", &restored)?;
    assert!(peer.gc_graph("urn:a", 1).is_err());
    drop(pin);
    assert_eq!(peer.gc_graph("urn:a", 1)?, 3);
    assert_eq!(peer.gc_graph("urn:a", 1)?, 0);
    assert!(matches!(db.read_revision("urn:a",&first),Err(e) if e.is::<HistoryError>()));
    assert_eq!(peer.graph_revisions("urn:b")?.len(), 2);
    drop(db);
    drop(peer);
    let cold = open()?;
    assert_eq!(cold.graph_revisions("urn:a")?[0].id, second);
    assert_eq!(
        cold.read_revision("urn:a", &second)?.query(ASK)?,
        Answer::Ask(false)
    );
    assert!(cold.update("one", A)?.replayed);
    assert_eq!(cold.read(None)?.query(ASK)?, Answer::Ask(false));
    Ok(())
}

#[test]
fn two_independent_writers_keep_all_adds_and_an_explicit_consistent_snapshot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || GraphDatabase::local(dir.path()).map(|db| db.with_graph_history(true));
    let a = open()?;
    let b = open()?;
    let barrier = std::sync::Barrier::new(2);
    let handles = std::thread::scope(|s| {
        let x = s.spawn(|| {
            barrier.wait();
            a.update("x", A)
        });
        let y = s.spawn(|| {
            barrier.wait();
            b.update("y", "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 2 } }")
        });
        [x.join().unwrap(), y.join().unwrap()]
    });
    for (i, c) in handles.into_iter().enumerate() {
        let q = format!("ASK {{ GRAPH <urn:a> {{ <urn:x> <urn:p> {} }} }}", i + 1);
        assert_eq!(
            a.read_revision("urn:a", &c?.revision.unwrap())?.query(&q)?,
            Answer::Ask(true)
        );
    }
    assert_eq!(a.graph_revisions("urn:a")?.len(), 2);
    let both = "ASK { GRAPH <urn:a> { <urn:x> <urn:p> 1, 2 } }";
    assert_eq!(a.read(None)?.query(both)?, Answer::Ask(true));
    let v = a.checkpoint()?;
    assert_eq!(v, 1);
    let moved = b
        .update("move", "MOVE GRAPH <urn:a> TO GRAPH <urn:b>")?
        .revision
        .unwrap();
    assert_eq!(a.read(Some(v))?.query(both)?, Answer::Ask(true));
    assert_eq!(
        a.read_revision("urn:a", &moved)?.query(both)?,
        Answer::Ask(false)
    );
    assert_eq!(
        a.read_revision("urn:b", &moved)?
            .query(&both.replace("urn:a", "urn:b"))?,
        Answer::Ask(true)
    );
    assert_eq!(a.read(None)?.query(both)?, Answer::Ask(false));
    Ok(())
}

#[test]
fn graph_gc_protects_another_alias_and_old_tips_after_reclaim() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || {
        Database::local(dir.path())?
            .into_shared_inserts(None)
            .map(|db| db.with_graph_history(true))
    };
    let db = open()?;
    let id=db.update("pair","INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } GRAPH <urn:b> { <urn:y> <urn:p> 2 } }")?.revision.unwrap();
    let edited = db
        .update(
            "edit",
            "INSERT { GRAPH <urn:b> { <urn:y> <urn:p> 3 } } WHERE {}",
        )?
        .revision
        .unwrap();
    db.update("drop", "DROP ALL")?;
    assert_eq!(db.gc_graph("urn:a", 1)?, 1);
    drop(db);
    open()?.reclaim_offline()?;
    let db = open()?;
    assert_eq!(
        db.read_revision("urn:b", &id)?.query(OTHER)?,
        Answer::Ask(true)
    );
    assert_eq!(
        db.read_revision("urn:b", &edited)?
            .query("ASK {GRAPH <urn:b> {<urn:y> <urn:p> 2, 3}}")?,
        Answer::Ask(true)
    );
    assert!(db.read_revision("urn:a", &id).is_err());
    Ok(())
}

#[test]
fn seed_is_scoped_and_default_graph_is_independent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?.with_graph_history(true);
    let seed=db.apply(&[GroupUpdate::NQuads{id:"nq", bytes:b"<urn:x> <urn:p> <urn:y> <urn:a> .\n<urn:x> <urn:p> <urn:z> <urn:b> .\n<urn:z> <urn:p> <urn:w> .\n"}],4).pop().unwrap()?.revision.unwrap();
    let a = db.read_revision("urn:a", &seed)?;
    assert_eq!(
        a.query("ASK { GRAPH <urn:b> { ?s ?p ?o } }")?,
        Answer::Ask(false)
    );
    assert_eq!(a.query("ASK { ?s ?p ?o }")?, Answer::Ask(false));
    assert_eq!(
        a.query("ASK { GRAPH <urn:a> { ?s ?p ?o } }")?,
        Answer::Ask(true)
    );
    let d = db.read_revision("", &seed)?;
    assert_eq!(
        d.query("ASK { GRAPH ?g { ?s ?p ?o } }")?,
        Answer::Ask(false)
    );
    assert_eq!(d.query("ASK { ?s ?p ?o }")?, Answer::Ask(true));
    let current = db.update("clear", "CLEAR DEFAULT")?.revision.unwrap();
    db.restore_graph("reset", "", &seed, &current)?;
    assert_eq!(db.read(None)?.query("ASK { ?s ?p ?o }")?, Answer::Ask(true));
    Ok(())
}

#[test]
fn corrupt_or_swapped_revision_cannot_be_queried_or_swept() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?
        .with_graph_history(true)
        .with_revision_options(optimization(0));
    let a = db.update("one", A)?.revision.unwrap();
    let b = db.update("two", B)?.revision.unwrap();
    let key = |id: &str| dir.path().join(format!("tx-gj-{id}"));
    fs::copy(key(&b), key(&a))?;
    assert!(db.read_revision("urn:a", &a).is_err());
    assert!(db.graph_revisions("urn:a").is_err());
    assert!(db.reclaim_offline().is_err());
    assert_eq!(db.read(None)?.query(ASK)?, Answer::Ask(true));
    Ok(())
}

#[test]
fn update_drop_clear_restore_and_reopen_keep_blank_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?.with_graph_history(true);
    let update = "INSERT DATA { GRAPH <urn:a> { _:b <urn:p> 1 ; <urn:q> 2 } }";
    let before = db.update("one", update)?.revision.unwrap();
    let after = db
        .update(
            "two",
            "WITH <urn:a> DELETE { ?x <urn:p> 1 } INSERT { ?x <urn:p> 3 } WHERE { ?x <urn:p> 1 }",
        )?
        .revision
        .unwrap();
    let cleared = db.update("clear", "CLEAR GRAPH <urn:a>")?.revision.unwrap();
    let dropped = db.update("drop", "DROP GRAPH <urn:a>")?.revision.unwrap();
    let graph = "ASK { GRAPH <urn:a> {} }";
    let joined = "ASK { GRAPH <urn:a> { ?x <urn:p> 3 ; <urn:q> 2 FILTER(isBlank(?x)) } }";
    assert_eq!(
        db.read_revision("urn:a", &cleared)?.query(graph)?,
        Answer::Ask(true)
    );
    assert_eq!(
        db.read_revision("urn:a", &dropped)?.query(graph)?,
        Answer::Ask(false)
    );
    let restored = db
        .restore_graph("r", "urn:a", &after, &dropped)?
        .revision
        .unwrap();
    let cold = GraphDatabase::local(dir.path())?;
    assert_eq!(cold.read(None)?.query(joined)?, Answer::Ask(true));
    assert_eq!(
        cold.read_revision("urn:a", &restored)?.query(joined)?,
        Answer::Ask(true)
    );
    assert_eq!(
        cold.read_revision("urn:a", &before)?.query(joined)?,
        Answer::Ask(false)
    );
    Ok(())
}

#[test]
fn retry_after_publication_gap_reuses_the_insert_and_records_one_revision() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || GraphDatabase::local(dir.path()).map(|db| db.with_graph_history(true));
    let raw = open()?;
    // Stop after the first durable write, before the history record.
    let receipt = raw
        .commit(
            &[GroupUpdate::Sparql {
                id: "first",
                text: A,
            }],
            1,
        )
        .pop()
        .unwrap()?;
    assert!(receipt.revision.is_none());
    assert!(raw.graph_revisions("urn:a")?.is_empty());
    drop(raw);
    let db = open()?;
    let retry = db.update("first", A)?;
    assert_eq!(retry.version, receipt.version);
    assert!(retry.replayed);
    let id = retry.revision.unwrap();
    let entries = db.graph_revisions("urn:a")?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, id);
    let record = fs::read(dir.path().join(format!("tx-gj-{id}")))?;
    assert_eq!(record.len(), 214);
    assert_eq!(&record[..8], b"R226REV1");
    assert_eq!(record[56], 1);
    assert_eq!(&record[105..113], b"R226CUD1");
    assert_eq!(
        db.read_revision("urn:a", &id)?.query(ASK)?,
        Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn late_insert_blocks_stale_restore_even_without_a_new_history_record() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?.with_graph_history(true);
    let old = db.update("one", A)?.revision.unwrap();
    let seen = db.update("two", DEL)?.revision.unwrap();
    let other = GraphDatabase::local(dir.path())?;
    other
        .commit(
            &[GroupUpdate::Sparql {
                id: "three",
                text: "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:q> 42 } }",
            }],
            1,
        )
        .pop()
        .unwrap()?;
    assert!(
        db.restore_graph("undo", "urn:a", &old, &seen)
            .unwrap_err()
            .is::<Conflict>()
    );
    let live = db.read(None)?;
    assert_eq!(live.query(ASK)?, Answer::Ask(false));
    assert_eq!(
        live.query("ASK { GRAPH <urn:a> { <urn:x> <urn:q> 42 } }")?,
        Answer::Ask(true)
    );
    assert_eq!(db.graph_revisions("urn:a")?.len(), 2);
    Ok(())
}

fn optimization(mask: u8) -> s3graph::tx::RevisionOptions {
    s3graph::tx::RevisionOptions {
        probe: Some(mask & 1 != 0),
        inline: mask & 2 != 0,
        parent: Some(mask & 4 != 0),
    }
}

#[test]
fn all_revision_combinations_see_peers_replay_and_survive_gc() -> Result<()> {
    for mask in 0..8 {
        let dir = tempfile::tempdir()?;
        let open = || {
            GraphDatabase::local(dir.path()).map(|g| {
                g.with_graph_history(true)
                    .with_revision_options(optimization(mask))
            })
        };
        let a = open()?;
        let b = open()?;
        let x = a.update("x", A)?.revision.unwrap();
        let y = b
            .update("y", "INSERT DATA {GRAPH <urn:a> {<urn:x> <urn:p> 2}}")?
            .revision
            .unwrap();
        let both = "ASK { GRAPH <urn:a> {<urn:x> <urn:p> 1, 2} }";
        assert_eq!(
            a.read_revision("urn:a", &y)?.query(both)?,
            Answer::Ask(true)
        );
        let z = a.update("z", DEL)?.revision.unwrap();
        assert_eq!(
            b.read_revision("urn:a", &z)?.query(ASK)?,
            Answer::Ask(false)
        );
        assert_eq!(
            b.read_revision("urn:a", &z)?
                .query("ASK {GRAPH <urn:a> {<urn:x> <urn:p> 2}}")?,
            Answer::Ask(true)
        );
        for id in [&x, &y, &z] {
            assert_eq!(
                dir.path().join(format!("tx-gj-{id}")).exists(),
                mask & 2 == 0
            );
        }
        assert!(b.update("x", DEL).is_err());
        assert!(a.update("z", A).is_err());
        assert_eq!(a.read(None)?.query(ASK)?, Answer::Ask(false));
        assert!(b.update("x", A)?.replayed);
        assert!(b.update("z", DEL)?.replayed);
        assert_eq!(a.graph_revisions("urn:a")?.len(), 3);
        let restored = b.restore_graph("back", "urn:a", &x, &z)?.revision.unwrap();
        assert_eq!(a.read(None)?.query(ASK)?, Answer::Ask(true));
        assert_eq!(a.read(None)?.query(both)?, Answer::Ask(false));
        assert!(a.update("z", DEL)?.replayed);
        assert_eq!(a.read(None)?.query(ASK)?, Answer::Ask(true));
        drop((a, b));
        // Reopen with all writer options disabled.
        GraphDatabase::local(dir.path())?.reclaim_offline()?;
        let cold = GraphDatabase::local(dir.path())?.with_graph_history(true);
        assert_eq!(cold.graph_revisions("urn:a")?.len(), 4);
        assert_eq!(
            cold.read_revision("urn:a", &y)?.query(both)?,
            Answer::Ask(true)
        );
        assert_eq!(
            cold.read_revision("urn:a", &restored)?.query(ASK)?,
            Answer::Ask(true)
        );
        assert!(cold.update("z", DEL)?.replayed);
        assert!(cold.update("z", A).is_err());
        assert!(cold.update("x", A)?.replayed);
        assert_eq!(cold.gc_graph("urn:a", 1)?, 3);
        assert!(cold.read_revision("urn:a", &x).is_err());
        assert!(cold.update("x", A)?.replayed);
    }
    Ok(())
}

#[test]
fn inline_revision_protects_a_previously_materialized_graph() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?
        .with_graph_history(true)
        .with_revision_options(optimization(7));
    db.update("one", A)?;
    db.update(
        "two",
        "WITH <urn:a> DELETE { ?x <urn:p> 1 } INSERT { ?x <urn:p> 2 } WHERE { ?x <urn:p> 1 }",
    )?;
    let embedded = db.update("three", A)?.revision.unwrap();
    db.update("four", "DROP ALL")?;
    drop(db);
    GraphDatabase::local(dir.path())?.reclaim_offline()?;
    let db = GraphDatabase::local(dir.path())?;
    let both = "ASK { GRAPH <urn:a> { <urn:x> <urn:p> 1, 2 } }";
    assert_eq!(
        db.read_revision("urn:a", &embedded)?.query(both)?,
        Answer::Ask(true)
    );
    assert_eq!(db.read(None)?.query(ASK)?, Answer::Ask(false));
    Ok(())
}

#[test]
fn embedded_revision_rejects_modified_headers_and_masks() -> Result<()> {
    for delete in [false, true] {
        let dir = tempfile::tempdir()?;
        let db = GraphDatabase::local(dir.path())?
            .with_graph_history(true)
            .with_revision_options(optimization(7));
        let id = db.update("initial", A)?.revision.unwrap();
        let id = if delete {
            db.update("del", DEL)?.revision.unwrap()
        } else {
            id
        };
        let key = dir
            .path()
            .join(format!("tx-gi-{id}{}", if delete { "01" } else { "" }));
        let mut bytes = fs::read(&key)?;
        assert_eq!(&bytes[..8], if delete { b"R226DEL2" } else { b"R226INS4" });
        let pos = if delete { bytes.len() - 36 } else { 100 };
        bytes[pos..pos + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&key, bytes)?;
        drop(db);
        let cold = GraphDatabase::local(dir.path())?;
        assert!(cold.read_revision("urn:a", &id).is_err());
        assert!(cold.graph_revisions("urn:a").is_err());
        assert!(cold.reclaim_offline().is_err());
    }
    Ok(())
}

#[test]
fn racing_identical_creates_return_the_winning_embedded_observation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || {
        GraphDatabase::local(dir.path()).map(|db| {
            db.with_graph_history(true)
                .with_revision_options(optimization(7))
        })
    };
    let a = open()?;
    let b = open()?;
    for (id, text) in [("add", A), ("remove", DEL)] {
        let barrier = std::sync::Barrier::new(2);
        let (c, d) = std::thread::scope(|s| {
            let one = s.spawn(|| {
                barrier.wait();
                a.update(id, text)
            });
            let two = s.spawn(|| {
                barrier.wait();
                b.update(id, text)
            });
            (one.join().unwrap(), two.join().unwrap())
        });
        let (c, d) = (c?, d?);
        assert_ne!(c.replayed, d.replayed);
        assert_eq!(c.revision, d.revision);
        assert_eq!(c.version, d.version);
    }
    let cold = open()?;
    assert_eq!(cold.graph_revisions("urn:a")?.len(), 2);
    assert_eq!(cold.read(None)?.query(ASK)?, Answer::Ask(false));
    Ok(())
}

#[test]
fn default_history_embeds_plain_deltas_but_keeps_reader_opt_out() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    assert!(!db.graph_history());
    let db = db.with_graph_history(true);
    let add = db.update("a", A)?.revision.unwrap();
    let remove = db.update("b", DEL)?.revision.unwrap();
    for (id, suffix, magic) in [(&add, "", b"R226INS4"), (&remove, "01", b"R226DEL2")] {
        assert!(!dir.path().join(format!("tx-gj-{id}")).exists());
        let bytes = fs::read(dir.path().join(format!("tx-gi-{id}{suffix}")))?;
        assert_eq!(&bytes[..8], magic);
    }
    drop(db);
    let db = GraphDatabase::local(dir.path())?;
    assert_eq!(
        db.read_revision("urn:a", &add)?.query(ASK)?,
        Answer::Ask(true)
    );
    assert_eq!(
        db.read_revision("urn:a", &remove)?.query(ASK)?,
        Answer::Ask(false)
    );
    Ok(())
}
