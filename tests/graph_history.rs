//! Public entry points used by the server and the CLI, including process restart.
use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{Database, GraphDatabase},
};
use std::fs;

const ADD: &str = "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }";
const REMOVE: &str = "DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }";
const ASK: &str = "ASK { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }";
fn present(db: &GraphDatabase, v: Option<u64>) -> Result<bool> {
    Ok(db.read(v)?.query(ASK)? == Answer::Ask(true))
}

#[test]
fn archive_restore_tombstones_and_retention_survive_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || Database::local(dir.path())?.into_graph_store();
    let a = open()?;
    assert_eq!(&fs::read(dir.path().join("HEAD"))?[..8], b"R226GTR1");
    assert_eq!(a.update("one", ADD)?.version, 1);
    let held = a.read(Some(1))?;
    let timestamp = held.timestamp_micros.unwrap();
    let b = open()?;
    assert_eq!(b.update("two", REMOVE)?.version, 2);
    assert!(!present(&a, None)?);
    assert_eq!(held.query(ASK)?, Answer::Ask(true));
    assert_eq!(b.read_at(timestamp)?.version, 1);
    assert_eq!(b.diff(1, Some(2))?.removed.len(), 1);
    assert!(a.restore("restore", 1, Some(1)).is_err());
    assert_eq!(a.restore("restore", 1, Some(2))?.version, 3);
    assert!(present(&open()?, None)?);
    assert_eq!(b.update("three", REMOVE)?.version, 4);
    assert!(!present(&a, None)?);
    assert_eq!(a.update("four", ADD)?.version, 5);
    assert!(b.restore("restore", 1, Some(2))?.replayed);
    assert!(b.gc(2).is_err());
    drop(held);
    let gc = b.gc(2)?;
    assert_eq!(gc.oldest, 4);
    assert!(gc.deleted >= 3);
    let fresh = open()?;
    assert!(fresh.read(Some(3)).is_err());
    assert!(fresh.read_at(timestamp).is_err());
    assert!(!present(&fresh, Some(4))?);
    assert!(present(&fresh, Some(5))?);
    assert!(fresh.update("two", REMOVE)?.replayed);
    assert!(fresh.update("two", ADD).is_err());
    assert!(present(&fresh, None)?);
    assert_eq!(fresh.gc(2)?.deleted, 0);
    Ok(())
}

#[test]
fn compact_restore_and_mutate_without_changing_retained_branches() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.into_graph_store()?;
    db.update("a", ADD)?;
    db.update("b", "INSERT DATA { GRAPH <urn:b> { <urn:s> <urn:p> 2 } }")?;
    db.update("c", "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 3 } }")?;
    let n = db.compact("compact", Some("urn:g"))?.version;
    let diff = db.diff(3, Some(n))?;
    assert!(diff.removed.is_empty() && diff.added.is_empty());
    db.update("d", "DROP ALL")?;
    assert!(!present(&db, None)?);
    db.restore("e", 2, None)?;
    assert!(present(&db, None)?);
    let f = db.update("f", "DELETE WHERE { GRAPH <urn:g> { ?s ?p ?o } }")?;
    assert_eq!(db.diff(2, Some(f.version))?.removed.len(), 1);
    assert!(present(&db, Some(n))?);
    Ok(())
}

#[test]
fn a_plain_head_is_never_overwritten_on_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    Database::local(dir.path())?.update("a", ADD)?;
    let path = dir.path().join("HEAD");
    let old = fs::read(&path)?;
    assert!(Database::local(dir.path())?.into_graph_store().is_err());
    assert_eq!(old, fs::read(path)?);
    Ok(())
}

#[test]
fn cli_seed_preserves_original_and_can_fork_a_local_graph() -> Result<()> {
    let source = tempfile::tempdir()?;
    let target = tempfile::tempdir()?;
    let old = Database::local(source.path())?;
    old.update("seed", ADD)?;
    let head = source.path().join("HEAD");
    for item in fs::read_dir(source.path())? {
        let item = item?;
        if item.file_name().to_string_lossy().starts_with("tx-") {
            fs::copy(item.path(), target.path().join(item.file_name()))?;
        }
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_s3graph"))
        .arg("tx")
        .arg(target.path())
        .arg("seed")
        .arg(head)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let db = GraphDatabase::local(target.path())?;
    assert!(present(&db, Some(1))?);
    db.update("clear", REMOVE)?;
    assert!(!present(&db, None)?);
    assert_eq!(old.snapshot(None)?.query(ASK)?, Answer::Ask(true));
    Ok(())
}

#[test]
fn resumable_gc_only_sweeps_expired_bookmarks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || GraphDatabase::local(dir.path());
    let db = open()?;
    db.update("first", ADD)?;
    let opaque = db.snapshot()?;
    for i in 2..=22 {
        db.update(
            &format!("change-{i}"),
            if i % 2 == 0 { REMOVE } else { ADD },
        )?;
    }
    let expired = fs::read(dir.path().join("tx-gh-0000000000000001"))?;
    let id = u64::from_le_bytes(expired[8..16].try_into()?);
    let orphan = dir.path().join(format!("tx-gp-{id:016x}00000000"));
    fs::write(&orphan, b"orphaned page")?;
    assert_eq!(db.gc(2)?.deleted, 21);
    assert!(!orphan.exists());
    let fresh = open()?;
    let before = fresh.database().io().reads;
    assert_eq!(fresh.gc(2)?.deleted, 0);
    assert!(fresh.database().io().reads - before <= 2);
    // Simulate a crash between physical deletes and the cursor write.
    let cursor = dir.path().join("tx-gp-ffffffff0000000000000015");
    fs::remove_file(&cursor)?;
    fs::write(&orphan, b"remaining page")?;
    assert_eq!(fresh.gc(2)?.deleted, 1);
    assert!(!orphan.exists());
    assert!(fresh.read(Some(20)).is_err());
    assert!(present(&fresh, Some(21))?);
    assert!(!present(&fresh, Some(22))?);
    assert!(fresh.prepare_query(Some(opaque), ASK, false).is_ok());
    assert!(fresh.update("first", ADD)?.replayed);
    fs::write(cursor, [0u8; 40])?;
    assert!(fresh.gc(2).is_err());
    assert!(!present(&fresh, None)?);
    Ok(())
}

#[test]
fn offline_sweep_keeps_handles_restores_and_idempotency() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || GraphDatabase::local(dir.path());
    let db = open()?;
    let both =
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } GRAPH <urn:b> { <urn:s> <urn:q> 2 } }";
    db.update("both", both)?;
    let opaque = db.snapshot()?;
    db.update("mask", REMOVE)?;
    db.compact("compact", None)?;
    let empty = db.update("clear", "CLEAR ALL")?.version;
    db.update("again", ADD)?;
    let held = db.read(Some(empty))?;
    assert!(db.reclaim_offline().is_err());
    drop(held);
    assert_eq!(db.gc(2)?.oldest, empty);
    let orphan = dir.path().join(format!("tx-data-{}", "a".repeat(32)));
    fs::write(&orphan, b"unreachable")?;
    let spare = dir.path().join("tx-data-not-a-transaction-object");
    fs::write(&spare, b"user file")?;
    drop(db);
    let reclaimed = open()?.reclaim_offline()?;
    assert!(reclaimed > 1);
    assert!(!orphan.exists() && spare.exists());
    assert_eq!(open()?.reclaim_offline()?, 0);
    let db = open()?;
    assert_eq!(
        db.prepare_query(Some(opaque), ASK, false)?.execute()?,
        Answer::Ask(true)
    );
    assert!(!present(&db, Some(empty))?);
    assert!(present(&db, None)?);
    assert!(db.update("both", both)?.replayed);
    db.restore("revert", empty, None)?;
    assert!(!present(&db, None)?);
    db.update("new", ADD)?;
    assert!(present(&db, None)?);
    Ok(())
}

#[test]
fn broken_retained_cut_aborts_reclamation_before_any_delete() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    db.update("a", ADD)?;
    let handle = db.snapshot()?;
    let orphan = dir.path().join(format!("tx-data-{}", "b".repeat(32)));
    fs::write(&orphan, b"unreachable")?;
    fs::write(dir.path().join(format!("tx-gc-{handle:016x}")), b"corrupt")?;
    assert!(db.reclaim_offline().is_err());
    assert!(orphan.exists());
    assert!(present(&db, None)?);
    Ok(())
}

#[test]
fn physical_reclamation_preserves_shared_segments_and_masks_across_epochs() -> Result<()> {
    check_shared_reclamation(false)
}

#[test]
fn online_gc_preserves_shared_segments_and_masks_across_epochs() -> Result<()> {
    check_shared_reclamation(true)
}

fn check_shared_reclamation(online: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || Database::local(dir.path())?.into_shared_inserts(None);
    let db = open()?;
    let db = if online { db.enable_online_gc()? } else { db };
    let both =
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } GRAPH <urn:b> { <urn:s> <urn:q> 2 } }";
    db.update("both", both)?;
    db.update("one-mask", REMOVE)?;
    let h = db.snapshot()?;
    db.compact_inserts()?;
    db.update("new-add", ADD)?;
    db.update("move", "MOVE GRAPH <urn:b> TO GRAPH <urn:c>")?;
    db.gc(1)?;
    if online {
        db.reclaim_online()?;
        drop(db);
    } else {
        drop(db);
        open()?.reclaim_offline()?;
    }
    let db = open()?;
    assert!(present(&db, None)?);
    let q = "ASK {GRAPH <urn:c> {<urn:s> <urn:q> 2}}";
    assert_eq!(db.read(None)?.query(q)?, Answer::Ask(true));
    assert_eq!(
        db.prepare_query(Some(h), ASK, false)?.execute()?,
        Answer::Ask(false)
    );
    assert_eq!(
        db.prepare_query(Some(h), "ASK {GRAPH <urn:b> {<urn:s> <urn:q> 2}}", false)?
            .execute()?,
        Answer::Ask(true)
    );
    db.update("new-mask", REMOVE)?;
    assert!(!present(&db, None)?);
    Ok(())
}
