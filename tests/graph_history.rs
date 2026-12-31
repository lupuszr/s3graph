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
