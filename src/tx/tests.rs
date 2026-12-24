use super::*;
use std::{cell::Cell, process::Command};
thread_local! {
    static LOSE_ACK:Cell<bool>=const {Cell::new(false)};
}

pub(super) fn crash(point: &str) {
    if std::env::var("S3GRAPH_TEST_CRASH").as_deref() == Ok(point) {
        // No destructors until the parent reopens the catalog.
        std::process::exit(73);
    }
}
pub(super) fn after(result: Result<bool>) -> Result<bool> {
    if matches!(result, Ok(true)) {
        crash("after");
        if LOSE_ACK.replace(false) {
            anyhow::bail!("simulated lost response")
        }
    }
    result
}

const ADD: &str = "INSERT DATA { _:a <urn:p> 1 . GRAPH <urn:g> { _:a <urn:p> 2 } }";
#[test]
fn lost_ack_resolves_with_receipt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    LOSE_ACK.set(true);
    let commit = db.update("one", ADD)?;
    assert!(commit.replayed);
    assert_eq!(commit.version, 1);
    assert_eq!(db.snapshot(None)?.version, 1);
    assert_eq!(db.0.list(DATA)?.len(), 1);
    assert_eq!(db.snapshot(None)?.reader.catalog.segment_count(), 2);
    let report = db.activity(1)?;
    assert_eq!(
        (
            report.version,
            report.changes.added,
            report.graphs[""].quads
        ),
        (1, 2, Some(1))
    );
    Ok(())
}

#[test]
fn child_crash() -> Result<()> {
    let Some(dir) = std::env::var_os("S3GRAPH_TEST_DB") else {
        return Ok(());
    };
    Database::local(dir)?.update("crash", ADD)?;
    panic!("missing simulated crash")
}

#[test]
fn restart_on_both_sides_of_publication() -> Result<()> {
    for (stage, version) in [("before", 1), ("after", 2)] {
        let tmp = tempfile::tempdir()?;
        Database::local(tmp.path())?.update("base", "INSERT DATA { <urn:z> <urn:p> 0 }")?;
        let status = Command::new(std::env::current_exe()?)
            .args(["--exact", "tx::tests::child_crash"])
            .env("S3GRAPH_TEST_DB", tmp.path())
            .env("S3GRAPH_TEST_CRASH", stage)
            .status()?;
        assert_eq!(status.code(), Some(73));
        let db = Database::local(tmp.path())?;
        let snap = db.snapshot(None)?;
        assert_eq!(snap.version, version);
        assert_eq!(
            snap.query("ASK { ?b <urn:p> 1 . GRAPH <urn:g> { ?b <urn:p> 2 } }")?,
            Answer::Ask(version == 2)
        );
        drop(snap);
        let retry = db.update("crash", ADD)?;
        assert_eq!(retry.version, 2);
        assert_eq!(retry.replayed, version == 2);
        db.gc(1)?;
        assert_eq!(db.0.list(DATA)?.len(), 2);
        assert_eq!(db.0.list(VERSION)?.len(), 1);
    }
    Ok(())
}

#[test]
fn missing_or_changed_dependency_fails_before_cas() -> Result<()> {
    for remove in [true, false] {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let mut tx = db.begin("id")?;
        tx.apply(ADD)?;
        let second = &tx.work.parts[1];
        let name = dir.path().join(&second.blob.name);
        let offset = second.extent.unwrap().offset;
        assert!(offset > 0);
        if remove {
            fs::remove_file(name)?
        } else {
            // Corrupt only the second segment, preserving the object length.
            let mut bytes = fs::read(&name)?;
            bytes[offset as usize] ^= 1;
            fs::write(name, bytes)?
        }
        assert!(tx.commit().is_err());
        assert_eq!(db.snapshot(None)?.version, 0);
        db.gc(1)?;
        assert!(db.0.list(DATA)?.is_empty());
    }
    Ok(())
}

#[test]
fn insert_packs_whole_segments_without_padding_or_pin_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut text = String::from("INSERT DATA {");
    for i in 0..5 {
        text += &format!(" GRAPH <urn:g{i}> {{ <urn:s> <urn:p> <urn:o> }}");
    }
    text.push('}');
    let encode = |target| -> Result<Manifest> {
        let mut m = Manifest::default();
        m.append(
            &db.0,
            insert::parse(&text)?.unwrap(),
            target,
            manifest::Dedup::Segments(Default::default()),
            &mut Default::default(),
        )?;
        m.validate_parts()?;
        Ok(m)
    };
    // Force a singleton larger than the target. A segment is never split.
    let loose = encode(1)?;
    let len = u32::try_from(loose.parts[0].segment.bytes)?;
    assert!(
        loose
            .parts
            .iter()
            .all(|p| p.extent.is_none() && p.blob.bytes == len as u64)
    );
    // Exact fill, rollover with a partially filled buffer, and one byte short.
    for (target, counts) in [
        (2 * len, vec![2, 2, 1]),
        (2 * len + 1, vec![2, 2, 1]),
        (2 * len - 1, vec![1; 5]),
        (5 * len, vec![5]),
    ] {
        let m = encode(target)?;
        let mut start = 0;
        for n in counts {
            let parts = &m.parts[start..start + n];
            let blob = &parts[0].blob;
            let stored = blob.load(&db.0, target as usize)?;
            assert_eq!(stored.len(), n * len as usize);
            for (i, part) in parts.iter().enumerate() {
                assert_eq!(part.blob.name, blob.name);
                assert_eq!(
                    part.extent.map(|e| e.offset),
                    (n > 1).then_some(i as u32 * len)
                );
                let original = &loose.parts[start + i];
                let range = i * len as usize..(i + 1) * len as usize;
                assert_eq!(
                    &stored[range],
                    original.blob.load(&db.0, len as usize)?.as_ref()
                );
            }
            start += n;
        }
        assert_eq!(start, m.parts.len());
    }
    Ok(())
}

#[test]
fn corrupt_retained_manifest_prevents_collection() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update("v1", ADD)?;
    let root = Head::read(&db.0)?.0.root.unwrap();
    db.update("v2", "DROP ALL")?;
    let original = fs::read(tmp.path().join(HEAD))?;
    fs::write(tmp.path().join(&root.name), b"changed")?;
    assert!(db.snapshot(Some(1)).is_err());
    assert!(db.gc(2).is_err());
    assert_eq!(fs::read(tmp.path().join(HEAD))?, original);
    assert_eq!(db.0.list(DATA)?.len(), 1);
    assert_eq!(db.snapshot(None)?.version, 2);
    Ok(())
}

#[test]
fn collection_leaves_other_files_alone() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    let unknown = [
        "notes",
        ".tx-stage-notes",
        "tx-data-handwritten",
        "tx-version-001",
    ];
    for key in unknown {
        fs::write(tmp.path().join(key), b"keep")?;
    }
    let stage = tmp.path().join(".tx-stage-0123456789abcdef");
    fs::write(&stage, b"incomplete")?;
    db.gc(1)?;
    assert!(!stage.exists());
    for key in unknown {
        assert_eq!(fs::read(tmp.path().join(key))?, b"keep");
    }
    assert_eq!(db.update("first", ADD)?.version, 1);
    Ok(())
}

// Construct the previous binary format independently of the current writer.
fn old_update(db: &Database, id: &str, text: &str) -> Result<Manifest> {
    let mut tx = db.begin(id)?;
    tx.state.full_control = true;
    tx.apply(text)?;
    let version = tx.head.version + 1;
    tx.work.parent = tx.head.root.clone();
    tx.work.version = version;
    tx.work.receipts.insert(
        tx.id,
        Receipt {
            version,
            intent: hex::encode(tx.intent.finalize()),
        },
    );
    let head = Head {
        version,
        root: Some(tx.work.store(&db.0)?),
        ..Default::default()
    };
    assert!(db.0.put(HEAD, head.encode()?.into(), tx.tag.as_deref())?);
    Ok(tx.work)
}

#[test]
fn binary_versions_preserve_parent_masks_and_receipts() -> Result<()> {
    use crate::catalog;
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    old_update(
        &db,
        "v1",
        "INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 . <urn:c> <urn:p> 3 }",
    )?;
    old_update(
        &db,
        "v2",
        "DELETE DATA { <urn:b> <urn:p> 2 . <urn:a> <urn:p> 1 }",
    )?;
    let head = fs::read(tmp.path().join(HEAD))?;
    assert_eq!(head.len(), 96);
    assert_eq!(&head[..8], b"R226HDR1");
    for n in 0..head.len() {
        assert!(Head::decode(&head[..n]).is_err());
    }
    let blob = Head::decode(&head)?.root.unwrap();
    let bytes = catalog::unpack(blob.load(&db.0, 4096)?)?;
    assert_eq!(&bytes[..8], b"R226TXN1");
    let cat_start = 8 + 8 + 56 + 4 + 2 * 72 + 4 + 4 + 48 + 2 * 12;
    assert_eq!(&bytes[cat_start..cat_start + 8], b"R226CAT1");
    let old = db.snapshot(Some(1))?;
    let now = db.snapshot(None)?;
    let q = "ASK { <urn:a> <urn:p> 1 }";
    assert_eq!(old.query(q)?, Answer::Ask(true));
    assert_eq!(now.query(q)?, Answer::Ask(false));
    assert!(!old.reader.catalog.is_materialized() && !now.reader.catalog.is_materialized());
    assert!(
        db.update(
            "v2",
            "DELETE DATA { <urn:b> <urn:p> 2 . <urn:a> <urn:p> 1 }"
        )?
        .replayed
    );
    // Recompute the outer digest so the structural checks do the rejecting.
    for i in [72, 108, 220, 224, cat_start - 12] {
        let mut bad = bytes.to_vec();
        if i == cat_start - 12 {
            bad.copy_within(i - 12..i, i);
        } else {
            bad[i] = 255;
        }
        fs::write(tmp.path().join(&blob.name), &bad)?;
        let mut changed = blob.clone();
        changed.digest = sha(&bad);
        assert!(
            wire::Loaded::load(&db.0, &changed, 2).is_err(),
            "accepted offset {i}"
        );
    }
    Ok(())
}

#[test]
fn legacy_to_binary_chain_and_gc() -> Result<()> {
    use flate2::{Compression, write::ZlibEncoder};
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    let legacy = old_update(&db, "one", ADD)?;
    let (mut head, _) = Head::read(&db.0)?;
    let mut old = ZlibEncoder::new(Vec::new(), Compression::fast());
    serde_json::to_writer(&mut old, &legacy)?;
    let bytes = old.finish()?;
    let blob = head.root.as_mut().unwrap();
    blob.digest = sha(&bytes);
    blob.bytes = bytes.len() as u64;
    fs::write(tmp.path().join(&blob.name), &bytes)?;
    fs::write(tmp.path().join(HEAD), serde_json::to_vec(&head)?)?;
    assert!(db.update("one", ADD)?.replayed);
    db.update("two", "CLEAR ALL")?;
    assert!(fs::read(tmp.path().join(HEAD))?.starts_with(b"R226HDR1"));
    let q = "ASK { ?s <urn:p> 1 }";
    assert_eq!(db.snapshot(Some(1))?.query(q)?, Answer::Ask(true));
    assert_eq!(db.snapshot(None)?.query(q)?, Answer::Ask(false));
    db.gc(1)?;
    assert!(db.snapshot(Some(1)).is_err());
    assert!(db.update("one", ADD)?.replayed);
    Ok(())
}

#[test]
#[ignore = "release control for the history benchmark"]
fn full_manifest_control() -> Result<()> {
    let mode = std::env::var("S3GRAPH_HISTORY_BACKEND")?;
    history_trials::bench(&mode, |db, id, update| {
        let mut tx = db.begin(id)?;
        tx.state.full_control = true;
        tx.apply(update)?;
        tx.commit()
    })
}

#[test]
fn mixed_history_has_indexed_legacy_entries_without_fabricated_dates() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    old_update(&db, "v1", ADD)?;
    old_update(&db, "v2", "CLEAR ALL")?;
    db.update("v3", ADD)?;
    let t = db.snapshot(None)?.timestamp_micros.unwrap();
    assert!(db.snapshot_at(t - 1).is_err());
    assert_eq!(db.snapshot_at(t)?.version, 3);
    assert_eq!(db.snapshot(Some(1))?.timestamp_micros, None);
    assert_eq!(
        db.snapshot(Some(2))?.query("ASK { ?s ?p ?o }")?,
        Answer::Ask(false)
    );
    db.restore("back", 1)?;
    let d = db.diff(1, 4)?;
    assert!(d.added.is_empty() && d.removed.is_empty());
    db.gc(3)?;
    assert!(db.snapshot(Some(1)).is_err());
    assert_eq!(db.snapshot(Some(2))?.version, 2);
    assert!(db.update("v1", ADD)?.replayed);
    Ok(())
}

#[test]
fn lost_pack_ack_resolves_to_one_shared_object() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "data",
        "INSERT DATA { <urn:x> <urn:p> 1 }; INSERT DATA { GRAPH <urn:g> { <urn:x> <urn:p> 2 } }",
    )?;
    LOSE_ACK.set(true);
    let c = db.pack("pack", DEFAULT_OBJECT_BYTES)?.unwrap();
    assert!(c.replayed);
    assert_eq!(c.version, 2);
    assert!(db.pack("pack", DEFAULT_OBJECT_BYTES)?.unwrap().replayed);
    assert_eq!(db.0.list(DATA)?.len(), 3);
    db.gc(1)?;
    assert_eq!(db.0.list(DATA)?.len(), 1);
    assert_eq!(
        db.snapshot(None)?
            .query("ASK { ?b <urn:p> 1 . GRAPH <urn:g> { ?b <urn:p> 2 } }")?,
        Answer::Ask(true)
    );
    Ok(())
}

// Only for isolated test databases, before another commit can reference this
// pack. Provide deterministic commit times and a pre-index B+ tree fixture.
fn fixture_root(db: &Database, micros: u64, legacy: bool) -> Result<()> {
    let (mut head, tag) = Head::read(&db.0)?;
    let blob = head.root.as_mut().unwrap();
    let mut b = blob.load(&db.0, 1 << 24)?.to_vec();
    b[16..24].copy_from_slice(&micros.to_le_bytes());
    if legacy {
        let mask = b.pop().unwrap();
        assert_ne!(mask & 16, 0);
        b.truncate(b.len() - tree::REF);
        b.push(mask & !16);
    }
    let Medium::Disk(dir) = &db.0.storage else {
        unreachable!()
    };
    blob.digest = sha(&b);
    blob.bytes = b.len() as u64;
    fs::write(dir.join(&blob.name), b)?;
    db.clear_metadata_cache();
    assert!(db.0.put(HEAD, head.encode()?.into(), tag.as_deref())?);
    Ok(())
}

#[test]
fn activity_compares_interval_endpoints_independently_of_the_window() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let zero = 1_700_000_000_000_000;
    let append = |v: u64, seconds: u64, op: &str| -> Result<()> {
        db.update(&format!("v{v}"), op)?;
        fixture_root(&db, zero + seconds * 1_000_000, false)
    };
    append(1, 0, "INSERT DATA { <urn:s> <urn:p> 0 }")?;
    append(2, 11, "INSERT DATA { <urn:s> <urn:p> 1,2 }")?;
    append(3, 15, "DELETE DATA { <urn:s> <urn:p> 2 }")?;
    append(4, 16, "DELETE DATA { <urn:s> <urn:p> 1 }")?;
    append(5, 51, "DELETE DATA { <urn:s> <urn:p> 0 }")?;
    append(6, 70, "INSERT DATA { <urn:s> <urn:p> 0 }")?;
    db.take_io();
    let r = db.activity_with_cache(1, WindowEnd::LastCommit, &mut ActivityCache::default())?;
    assert_eq!(db.take_io().data_reads, 0);
    assert_eq!((r.from_version, r.version), (1, 6));
    assert_eq!(
        (r.changes.added, r.changes.removed, r.graphs[""].quads),
        (0, 0, Some(1))
    );
    let mut from = r.from_version;
    for b in &r.bins {
        let d = db.diff(from, b.version)?;
        assert_eq!(
            (b.changes.added, b.changes.removed),
            (d.added.len() as u64, d.removed.len() as u64)
        );
        assert!(!b.changes.partial);
        from = b.version;
    }
    assert_eq!(r.bins[0].version, 4);
    assert_eq!(r.bins[0].changes.added, 0);
    assert_eq!(r.bins[6].changes.removed, 1);
    assert_eq!(r.bins[9].changes.added, 1);
    Ok(())
}

#[test]
fn initialize_old_tree_with_masked_overlap_then_restore_gc_and_retry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let op = "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1,2 } }; INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 2,3,4 } }; DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }";
    db.update("one", op)?;
    fixture_root(&db, 1_700_000_000_000_000, true)?;
    assert!(!db.activity(10)?.indexed);
    db.take_io();
    db.update(
        "two",
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 4,5 } }",
    )?;
    assert_eq!(db.take_io().data_reads, 1);
    assert!(!db.activity(10)?.indexed);
    db.take_io();
    let c = db.index_activity("init")?;
    assert_eq!(c.version, 3);
    let io = db.take_io();
    assert!(io.data_reads > 0);
    assert_eq!(io.data_written_bytes, 0);
    assert!(db.index_activity("init")?.replayed);
    assert!(db.diff(2, 3)?.added.is_empty());
    db.update(
        "four",
        "DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 2 } }",
    )?;
    db.restore("back", 1)?;
    db.gc(3)?;
    let db = Database::local(dir.path())?;
    let report = db.activity(10)?;
    assert_eq!((report.from_version, report.version), (3, 5));
    assert!(report.indexed && !report.changes.partial);
    assert_eq!(
        (
            report.changes.added,
            report.changes.removed,
            report.graphs["urn:g"].quads
        ),
        (0, 1, Some(3))
    );
    assert_eq!(db.take_io().data_reads, 0);
    db.update(
        "restored-duplicate",
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 2,3,4 } }",
    )?;
    let io = db.take_io();
    assert_eq!(
        (
            io.deduplicated_triples,
            io.data_reads,
            io.data_written_bytes
        ),
        (3, 0, 0)
    );
    Ok(())
}

#[test]
fn undated_legacy_history_is_partial_even_after_initialization() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    old_update(&db, "first", ADD)?;
    assert!(db.activity(1)?.changes.partial);
    db.index_activity("init")?;
    let r = db.activity(1)?;
    assert!(r.indexed && r.changes.partial && r.graphs["urn:g"].changes.partial);
    assert_eq!(r.graphs["urn:g"].quads, Some(1));
    db.gc(1)?;
    assert!(!db.activity(1)?.changes.partial);
    Ok(())
}

#[test]
fn indexed_probe_rejects_a_corrupt_immutable_member_pack() -> Result<()> {
    use std::fmt::Write;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut text = String::from("INSERT DATA {");
    for i in 0..3000 {
        write!(
            text,
            "<urn:s{i}> <urn:p> \"{}\" .",
            sha(i.to_string().as_bytes())
        )?;
    }
    text.push('}');
    db.update("seed", &text)?;
    let mut tx = db.begin("inspect")?;
    let (cache, root) = tx.state.membership();
    let page = membership::records(&db.0, cache, root.unwrap())?[""]
        .page
        .unwrap();
    let path = dir.path().join(page.name());
    let mut data = fs::read(&path)?;
    data[page.start as usize] ^= 1;
    fs::write(path, data)?;
    drop(tx);
    db.clear_metadata_cache();
    let mut tx = db.begin("bad")?;
    let error = tx.apply(&text).unwrap_err();
    assert!(
        error.to_string().contains("tree page digest mismatch"),
        "{error}"
    );
    assert!(tx.commit().is_err());
    assert_eq!(Head::read(&db.0)?.0.version, 1);
    Ok(())
}

fn grouped_requests() -> [GroupUpdate<'static>; 2] {
    [
        GroupUpdate::Sparql {
            id: "group-1",
            text: ADD,
        },
        GroupUpdate::Sparql {
            id: "group-2",
            text: "INSERT DATA { <urn:last> <urn:value> 7 }",
        },
    ]
}

#[test]
fn group_lost_ack_is_resolved_by_exact_root() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    LOSE_ACK.set(true);
    let receipts = db.begin_group()?.commit(&grouped_requests(), None)?;
    assert_eq!(receipts.len(), 2);
    assert!(
        receipts
            .into_iter()
            .collect::<Result<Vec<_>>>()?
            .iter()
            .all(|c| c.replayed)
    );
    let (mut head, _) = Head::read(&db.0)?;
    db.update("newer", ADD)?;
    assert!(history::published(&db.0, &head)?);
    head.root.as_mut().unwrap().name = unique(VERSION);
    assert!(!history::published(&db.0, &head)?);
    assert_eq!(db.snapshot(None)?.version, 3);
    Ok(())
}

#[test]
fn group_crash_child() -> Result<()> {
    let Some(path) = std::env::var_os("S3GRAPH_GROUP_CRASH_DB") else {
        return Ok(());
    };
    Database::local(path)?
        .begin_group()?
        .commit(&grouped_requests(), None)?;
    panic!("missing crash")
}

#[test]
fn group_crash_recovery_exposes_all_or_no_versions() -> Result<()> {
    for (point, visible) in [("before", 0), ("after", 2)] {
        let tmp = tempfile::tempdir()?;
        let status = Command::new(std::env::current_exe()?)
            .args(["--exact", "tx::tests::group_crash_child"])
            .env("S3GRAPH_GROUP_CRASH_DB", tmp.path())
            .env("S3GRAPH_TEST_CRASH", point)
            .status()?;
        assert_eq!(status.code(), Some(73));
        let db = Database::local(tmp.path())?;
        assert_eq!(db.snapshot(None)?.version, visible);
        let receipts = db.begin_group()?.commit(&grouped_requests(), None)?;
        for (i, receipt) in receipts.into_iter().enumerate() {
            let c = receipt?;
            assert_eq!((c.version, c.replayed), (i as u64 + 1, visible == 2));
        }
        db.gc(2)?;
        assert_eq!(
            db.snapshot(Some(1))?.query("ASK { <urn:last> ?p ?o }")?,
            Answer::Ask(false)
        );
        assert_eq!(
            db.snapshot(None)?.query("ASK { <urn:last> ?p ?o }")?,
            Answer::Ask(true)
        );
    }
    Ok(())
}
