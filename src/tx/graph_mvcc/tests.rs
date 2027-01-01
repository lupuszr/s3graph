use super::*;
use crate::query::Answer;
use tempfile::{TempDir, tempdir};

fn write(db: &GraphDatabase, id: &str, text: &str) -> Result<Commit> {
    db.commit(&[GroupUpdate::Sparql { id, text }], 8)
        .pop()
        .unwrap()
}
fn ask(db: &GraphDatabase, cut: Option<u64>, pattern: &str) -> Result<bool> {
    Ok(db
        .prepare_query(cut, &format!("ASK {{ {pattern} }}"), false)?
        .execute()?
        == Answer::Ask(true))
}
const A: &str = "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }";
const B: &str = "INSERT DATA { GRAPH <urn:b> { <urn:y> <urn:q> 2 } }";
// Exercise the graph-local edit path independently of blind INSERT DATA.
const EDIT_A: &str = "INSERT { GRAPH <urn:a> { <urn:x> <urn:p> 1 } } WHERE {}";
const EDIT_B: &str = "INSERT { GRAPH <urn:b> { <urn:y> <urn:q> 2 } } WHERE {}";
const BOTH: &str = "GRAPH <urn:a> { <urn:x> <urn:p> 1 } GRAPH <urn:b> { <urn:y> <urn:q> 2 }";
const MOVE: &str = "DELETE { GRAPH <urn:a> { ?s <urn:p> ?x } } INSERT { GRAPH <urn:b> { ?s <urn:p> ?x } } WHERE { GRAPH <urn:a> { ?s <urn:p> ?x } GRAPH <urn:b> { ?y <urn:q> ?z } }";
const MOVED: &str =
    "GRAPH <urn:b> { <urn:x> <urn:p> 1 } FILTER NOT EXISTS { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }";

#[test]
fn replay_hints_verify_hits_and_observe_peers_after_gc() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    let peer = GraphDatabase::local(dir.path())?;
    assert_eq!(db.update("first", A)?.version, 1);
    let mut collision = graph("first");
    collision[31] ^= 1;
    let before = db.database().io().reads;
    assert!(db.replay(graph("other"), graph(A))?.is_none());
    assert_eq!(db.database().io().reads, before);
    assert!(db.replay(collision, graph(A))?.is_none());
    assert_eq!(db.database().io().reads, before + 1);
    assert_eq!(peer.update("peer", B)?.version, 2);
    let retry = db.update("peer", B)?;
    assert!(retry.replayed && retry.version == 2);
    assert!(db.update("peer", A).is_err());
    db.gc(1)?;
    let replay = db.update("first", A)?;
    assert!(replay.replayed && replay.version == 1);
    let reopened = GraphDatabase::local(dir.path())?;
    assert!(reopened.update("first", A)?.replayed);
    assert!(reopened.update("first", B).is_err());
    Ok(())
}

#[test]
fn independent_slots_retry_and_snapshot_survive_restart() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let b = local_updates(&dir)?;
    let initial = a.db.read(HEAD, 80)?.unwrap().0;
    assert_eq!(write(&a, "a", EDIT_A)?.version, 1);
    assert_eq!(write(&b, "b", EDIT_B)?.version, 1);
    assert_eq!(a.db.read(HEAD, 80)?.unwrap().0, initial);
    assert!(write(&b, "a", EDIT_A)?.replayed);
    assert!(write(&a, "a", "CLEAR GRAPH <urn:a>").is_err());
    let id = b.snapshot()?;
    let prepared = a.prepare_query(None, &format!("ASK {{ {BOTH} }}"), false)?;
    assert_eq!(write(&a, "drop", "DROP GRAPH <urn:b>")?.version, 2);
    assert_eq!(prepared.execute()?, Answer::Ask(true));
    assert!(ask(&local_updates(&dir)?, Some(id), BOTH)?);
    assert!(!ask(&b, None, "GRAPH <urn:b> {}")?);
    assert!(Database::local(dir.path())?.gc(1).is_err());
    assert!(Database::local(dir.path())?.update("no", A).is_err());
    Ok(())
}

#[test]
fn barrier_masks_replay_and_late_writer() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let b = local_updates(&dir)?;
    write(&a, "a", A)?;
    write(&b, "b", B)?;
    let id = b.snapshot()?;
    let stale = local_updates(&dir)?;
    let commit = write(&a, "move", MOVE)?;
    assert!(ask(&a, None, MOVED)?);
    assert!(ask(&a, Some(id), BOTH)?);
    // Blind inserts do not depend on the writer's cached epoch.
    assert!(ask(&b, None, MOVED)?);
    let late = stale
        .commit(
            &[GroupUpdate::Sparql {
                id: "reinsert",
                text: A,
            }],
            0,
        )
        .pop()
        .unwrap()?;
    assert_eq!(late.version >> 63, 1);
    assert!(write(&stale, "reinsert", A)?.replayed);
    let replay = write(&local_updates(&dir)?, "move", MOVE)?;
    assert!(replay.replayed && replay.version == commit.version);
    assert!(ask(&a, None, BOTH)?);
    assert!(write(&a, "a", A)?.replayed);
    assert!(write(&a, "bad", "DROP GRAPH <urn:a>; DROP GRAPH <urn:missing>").is_err());
    assert!(ask(&b, None, BOTH)?);
    write(&a, "clear", "CLEAR ALL")?;
    assert!(!ask(&b, None, "GRAPH ?g { ?s ?p ?o }")?);
    assert!(ask(&b, None, "GRAPH <urn:a> {} GRAPH <urn:b> {}")?);
    write(&a, "again", A)?;
    assert!(ask(&b, None, "GRAPH <urn:a> { <urn:x> <urn:p> 1 }")?);
    Ok(())
}

#[test]
fn multi_graph_upload_shared_pack_and_default_graph() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let bytes=b"_:x <urn:p> <urn:o> <urn:a> .\n_:x <urn:q> <urn:o> <urn:b> .\n<urn:d> <urn:p> <urn:o> .\n";
    let upload = super::super::PreparedUpload::nquads(&bytes[..], None)?;
    a.commit(
        &[GroupUpdate::Upload {
            id: "upload",
            data: &upload,
        }],
        2,
    )
    .pop()
    .unwrap()?;
    let pat = "<urn:d> <urn:p> <urn:o> . GRAPH <urn:a> { ?s <urn:p> <urn:o> } GRAPH <urn:b> { ?s <urn:q> <urn:o> }";
    assert!(ask(&local_updates(&dir)?, None, pat)?);
    let cut = a.snapshot()?;
    let batch = vec!["CLEAR DEFAULT".into(), "DROP GRAPH <urn:b>".into()];
    a.commit(
        &[GroupUpdate::Batch {
            id: "batch",
            updates: &batch,
        }],
        2,
    )
    .pop()
    .unwrap()?;
    assert!(!ask(&a, None, pat)?);
    assert!(ask(&a, Some(cut), pat)?);
    assert!(ask(&a, None, "GRAPH <urn:a> { ?s ?p ?o }")?);
    Ok(())
}
#[test]
fn barrier_crash_requires_fenced_recovery() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    write(&a, "a", A)?;
    let (gate, tag) = Gate::read(&a.db)?;
    let locked = Gate {
        lock: rand::random(),
        ..gate
    };
    assert!(a.db.put_head(locked.bytes(), Some(&tag))?.written);
    let (_, stale) = Gate::read(&a.db)?;
    let b = local_updates(&dir)?;
    assert!(b.snapshot().unwrap_err().is::<Conflict>());
    assert!(b.recover()?);
    assert!(
        !a.db
            .put_head(Gate::new(0, gate.mode).bytes(), Some(&stale))?
            .written
    );
    assert!(!a.recover()?);
    assert!(ask(&b, None, "GRAPH <urn:a> { ?s ?p ?o }")?);
    Ok(())
}
#[test]
fn contending_writers_no_lost_edits_or_duplicate_versions() -> Result<()> {
    let dir = tempdir()?;
    let writers: Vec<_> = (0..4).map(|_| local_updates(&dir)).collect::<Result<_>>()?;
    let mut numbers = std::thread::scope(|scope| {
        let jobs: Vec<_> = writers
            .iter()
            .enumerate()
            .map(|(i, w)| {
                scope.spawn(move || -> Result<Vec<_>> {
                    (0..8)
                        .map(|j| {
                            let id = format!("s{i}-{j}");
                            let sql = format!(
                                "INSERT {{ GRAPH <urn:a> {{ <urn:{id}> <urn:p> 1 }} }} WHERE {{}}"
                            );
                            Ok(w.commit(
                                &[GroupUpdate::Sparql {
                                    id: &id,
                                    text: &sql,
                                }],
                                64,
                            )
                            .pop()
                            .unwrap()?
                            .version)
                        })
                        .collect()
                })
            })
            .collect();
        jobs.into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Result<Vec<_>>>()
    })?
    .concat();
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=32).collect::<Vec<_>>());
    let Answer::Select { rows, .. } = local_updates(&dir)?
        .prepare_query(
            None,
            "SELECT ?s WHERE { GRAPH <urn:a> { ?s ?p ?o } }",
            false,
        )?
        .execute()?
    else {
        panic!()
    };
    assert_eq!(rows.len(), 32);
    Ok(())
}
#[test]
fn swapped_tip_or_cut_is_rejected() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    write(&a, "a", EDIT_A)?;
    write(&a, "b", EDIT_B)?;
    let cut = a.snapshot()?;
    let keys = a.db.list(delta::PREFIX)?;
    assert_eq!(keys.len(), 2);
    std::fs::copy(dir.path().join(&keys[0]), dir.path().join(&keys[1]))?;
    assert!(ask(&local_updates(&dir)?, Some(cut), BOTH).is_err());
    let path = dir.path().join(format!("tx-gc-{cut:016x}"));
    let mut bytes = std::fs::read(&path)?;
    bytes[21] ^= 1;
    std::fs::write(path, bytes)?;
    assert!(ask(&a, Some(cut), BOTH).is_err());
    Ok(())
}

#[test]
fn seeded_updates_fork_only_their_own_graph_and_keep_masks() -> Result<()> {
    let source = tempdir()?;
    let dir = tempdir()?;
    let db = Database::local(source.path())?;
    db.update("seed","INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1, 2 } GRAPH <urn:b> { <urn:y> <urn:q> 2 } GRAPH <urn:c> { <urn:z> <urn:r> 3 } }")?;
    db.update(
        "masked",
        "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 2 } }",
    )?;
    for f in std::fs::read_dir(source.path())? {
        let f = f?;
        if f.file_name().to_string_lossy().starts_with("tx-") {
            std::fs::copy(f.path(), dir.path().join(f.file_name()))?;
        }
    }
    let raw = std::fs::read(source.path().join(HEAD))?;
    let a = Database::local(dir.path())?.into_graph_updates(Some(&raw))?;
    assert!(
        Database::local(dir.path())?
            .into_graph_updates(Some(&raw))
            .is_err()
    );
    let id = a.snapshot()?;
    assert!(ask(&a, None, BOTH)?);
    write(&a, "move", MOVE)?;
    assert!(ask(&a, None, MOVED)?);
    assert!(ask(&a, None, "GRAPH <urn:c> { <urn:z> <urn:r> 3 }")?);
    assert!(!ask(&a, None, "GRAPH <urn:a> { <urn:x> <urn:p> 2 }")?);
    let b = local_updates(&dir)?;
    write(&b, "again", A)?;
    assert!(ask(&b, None, BOTH)?);
    write(&b, "clear", "CLEAR GRAPH <urn:c>")?;
    assert!(!ask(&b, None, "GRAPH <urn:c> { ?x ?p ?o }")?);
    assert!(ask(&b, Some(id), "GRAPH <urn:c> { <urn:z> <urn:r> 3 }")?);
    assert!(ask(&b, Some(id), BOTH)?);
    assert!(ask(&b, None, "GRAPH <urn:c> {}")?);
    Ok(())
}

#[test]
fn one_publisher_per_graph_and_one_snapshot_across_the_join() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let updates = [
        GroupUpdate::Sparql {
            id: "a",
            text: EDIT_A,
        },
        GroupUpdate::Sparql {
            id: "b",
            text: EDIT_B,
        },
    ];
    for r in a.commit(&updates, 1) {
        assert_eq!(r?.version, 1);
    }
    let db = local_updates(&dir)?;
    let pinned = db.prepare_query(None, &format!("ASK {{ {BOTH} }}"), false)?;
    let v = db.snapshot()?;
    let multi = "DELETE { GRAPH <urn:a> { ?s <urn:p> ?v } GRAPH <urn:b> { ?y <urn:q> ?w } } WHERE { GRAPH <urn:a> { ?s <urn:p> ?v } GRAPH <urn:b> { ?y <urn:q> ?w } }";
    write(&a, "del", multi)?;
    assert_eq!(pinned.execute()?, Answer::Ask(true));
    assert!(ask(&a, Some(v), BOTH)?);
    assert!(!ask(&db, None, "GRAPH ?g { ?s ?p ?o }")?);
    write(&db, "insert", A)?;
    assert!(ask(&db, None, "GRAPH <urn:a> { <urn:x> <urn:p> 1 }")?);
    assert_eq!(
        db.prepare_query(None, "ASK { GRAPH <urn:a> { ?x ?p ?v } }", false)?
            .candidate_segments(),
        2
    );
    Ok(())
}

#[test]
fn writer_recorded_before_gate_rollover_resolves_its_original_receipt() -> Result<()> {
    let dir = tempdir()?;
    let writer = local_updates(&dir)?;
    let observer = local_updates(&dir)?;
    let stale = *writer.gate.lock().unwrap();
    let update = GroupUpdate::Sparql {
        id: "uncertain",
        text: EDIT_A,
    };
    // Simulate a stopped writer between its slot PUT and final gate read.
    let seen = writer.list(stale, Some(graph("urn:a")))?;
    let published = writer.publish_local(stale, &seen, "urn:a", update)?;
    assert_eq!(published.version, 1);
    write(
        &observer,
        "both",
        "DROP GRAPH <urn:a>; CREATE GRAPH <urn:b>",
    )?;
    let resolved = writer.commit(&[update], 8).pop().unwrap()?;
    assert!(resolved.replayed && resolved.version == 1);
    assert!(!ask(&writer, None, "GRAPH <urn:a> {}")?);
    assert!(ask(&writer, None, "GRAPH <urn:b> {}")?);
    Ok(())
}

#[test]
fn conservative_routing_covers_where_inputs_and_variable_graphs() -> Result<()> {
    let dir = tempdir()?;
    let db = local_updates(&dir)?;
    write(&db, "a", A)?;
    write(&db, "b", B)?;
    write(
        &db,
        "copy",
        "INSERT { GRAPH <urn:c> { ?s <urn:x> ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }",
    )?;
    assert!(ask(
        &db,
        None,
        "GRAPH <urn:c> { <urn:x> <urn:x> 1 . <urn:y> <urn:x> 2 }"
    )?);
    write(
        &db,
        "default",
        "INSERT { ?s ?p ?v } WHERE { GRAPH <urn:c> { ?s ?p ?v } }",
    )?;
    assert!(ask(&db, None, "<urn:x> <urn:x> 1 . <urn:y> <urn:x> 2")?);
    let explicit=db.prepare_query(None,"ASK FROM <urn:a> FROM NAMED <urn:b> { <urn:x> <urn:p> 1 GRAPH <urn:b> { <urn:y> <urn:q> 2 } }",false)?;
    assert_eq!(explicit.execute()?, Answer::Ask(true));
    assert_eq!(
        db.prepare_query(None, "ASK { <urn:y> <urn:q> 2 }", true)?
            .execute()?,
        Answer::Ask(true)
    );
    assert!(
        db.prepare_query(Some(0), "ASK {}", false)
            .err()
            .is_some_and(|e| e.is::<super::super::HistoryError>())
    );
    Ok(())
}

#[test]
fn graph_tip_cache_evicts_by_charge_and_checks_the_entire_slot() -> Result<()> {
    let dir = tempdir()?;
    let db = local_updates(&dir)?;
    let mut cache = storage::TipCache::new(8 << 20);
    let slot = Slot {
        epoch: [3; 16],
        ordinal: 1,
    };
    for i in 0..300 {
        cache.put(graph(&format!("urn:{i}")), (slot, Head::default()));
    }
    assert!(cache.get(&graph("urn:0")).is_some());
    let head = Head::default();
    let mut small = storage::TipCache::new(size_of::<Head>() + 512);
    small.put(graph("a"), (slot, head.clone()));
    small.put(graph("a"), (slot, head.clone()));
    small.put(graph("b"), (slot, head));
    assert!(small.get(&graph("a")).is_none());
    assert_eq!(small.used, size_of::<Head>() + 512);
    write(&db, "a", EDIT_A)?;
    let cut = db.current()?;
    let g = graph("urn:a");
    let mut other = cut[&g];
    let tip = db.tip(g, other)?;
    // An oversized entry leaves unrelated cached graphs alone.
    small.put(g, (other, tip.clone()));
    assert!(small.get(&g).is_none());
    assert!(small.get(&graph("b")).is_some());
    assert_eq!(small.used, size_of::<Head>() + 512);
    // An oversized replacement evicts the stale slot for its own graph.
    small.put(g, (slot, Head::default()));
    small.put(g, (other, tip));
    assert_eq!(small.used, 0);
    assert!(small.get(&g).is_none());
    other.epoch[0] ^= 1;
    assert!(db.tip(g, other).is_err());
    Ok(())
}

fn independent(dir: &TempDir) -> Result<GraphDatabase> {
    Database::local(dir.path())?.into_insert_deltas(None)
}

#[test]
fn independent_receipts_are_stable_across_compaction_delete_and_restart() -> Result<()> {
    let dir = tempdir()?;
    let a = independent(&dir)?;
    let b = independent(&dir)?;
    assert!(local_updates(&dir).is_err());
    let gate = a.db.read(HEAD, 80)?.unwrap().0;
    let first = write(&a, "first", A)?;
    assert!(first.version >> 63 == 1 && !first.replayed);
    assert!(write(&b, "duplicate", A)?.version != first.version);
    assert_eq!(a.db.read(HEAD, 80)?.unwrap().0, gate);
    assert_eq!(a.db.list(delta::PREFIX)?.len(), 2);
    let query = "ASK { {SELECT (COUNT(*) AS ?n) WHERE {GRAPH <urn:a> {?s ?p ?o}}} FILTER(?n=1) }";
    assert_eq!(
        a.prepare_query(None, query, false)?.execute()?,
        Answer::Ask(true)
    );
    let cut = b.snapshot()?;
    let view = a.prepare_query(None, query, false)?;
    assert_eq!(b.compact_inserts()?, 2);
    assert_eq!(a.compact_inserts()?, 0);
    assert_eq!(
        a.prepare_query(None, query, false)?.execute()?,
        Answer::Ask(true)
    );
    let after = a.snapshot()?;
    write(
        &b,
        "delete",
        "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }",
    )?;
    let restarted = independent(&dir)?;
    let replay = write(&restarted, "first", A)?;
    assert!(replay.replayed && replay.version == first.version);
    assert!(
        write(
            &restarted,
            "first",
            "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 2 } }"
        )
        .unwrap_err()
        .is::<super::super::RequestError>()
    );
    let pat = "GRAPH <urn:a> { <urn:x> <urn:p> 1 }";
    assert!(!ask(&a, None, pat)?);
    assert!(ask(&a, Some(cut), pat)? && ask(&a, Some(after), pat)?);
    assert_eq!(view.execute()?, Answer::Ask(true));
    write(&b, "new", A)?;
    assert!(ask(&a, None, pat)?);
    write(&a, "drop", "DROP GRAPH <urn:a>")?;
    assert!(!ask(&b, None, "GRAPH <urn:a> {}")?);
    assert!(write(&b, "new", A)?.replayed);
    assert!(!ask(&a, None, pat)?);
    Ok(())
}

#[test]
fn independent_concurrent_writers_do_not_race_for_the_same_slot() -> Result<()> {
    let dir = tempdir()?;
    let writers = (0..4)
        .map(|_| independent(&dir))
        .collect::<Result<Vec<_>>>()?;
    let sync = std::sync::Barrier::new(4);
    std::thread::scope(|scope| -> Result<()> {
        let handles = writers
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let barrier = &sync;
                scope.spawn(move || -> Result<bool> {
                    barrier.wait();
                    let c = write(w, "same", A)?;
                    for n in 0..8 {
                        let id = format!("item-{i}-{n}");
                        let text =
                            format!("INSERT DATA {{ GRAPH <urn:a> {{ <urn:{id}> <urn:p> 2 }} }}");
                        let row = write(w, &id, &text)?;
                        assert_eq!(row.conflicts, 0);
                    }
                    Ok(c.replayed)
                })
            })
            .collect::<Vec<_>>();
        let mut replays = 0;
        for handle in handles {
            replays += usize::from(handle.join().unwrap()?);
        }
        assert_eq!(replays, 3);
        Ok(())
    })?;
    let db = &writers[0];
    assert!(db.db.list("tx-gv-")?.is_empty());
    assert_eq!(db.db.list(delta::PREFIX)?.len(), 33);
    let pat = "{SELECT (COUNT(*) AS ?n) WHERE {GRAPH <urn:a> {?s ?p ?o}}} FILTER(?n=33)";
    assert!(ask(db, None, pat)?);
    assert_eq!(db.compact_inserts()?, 33);
    assert!(ask(&writers[1], None, pat)?);
    Ok(())
}

#[test]
fn delta_scope_masks_blank_nodes_and_atomic_barriers() -> Result<()> {
    let dir = tempdir()?;
    let db = independent(&dir)?;
    let b = independent(&dir)?;
    let both = db.commit(
        &[
            GroupUpdate::Sparql { id: "a", text: A },
            GroupUpdate::Sparql { id: "b", text: B },
        ],
        2,
    );
    for r in both {
        r?;
    }
    let old = b.snapshot()?;
    write(&db, "move", MOVE)?;
    assert!(ask(&b, None, MOVED)? && ask(&b, Some(old), BOTH)?);
    assert!(write(&b, "move", MOVE)?.replayed);
    write(&db, "again", A)?;
    assert!(ask(&b, None, BOTH)?);
    write(&db, "clear", "CLEAR GRAPH <urn:a>")?;
    assert!(ask(
        &b,
        None,
        "GRAPH <urn:a> {} FILTER NOT EXISTS {GRAPH <urn:a> {?s ?p ?o}}"
    )?);
    write(&db, "after-clear", A)?;
    let blank = r#"INSERT DATA { _:a <urn:title> "power"@en ; <urn:n> 42 }"#;
    write(&db, "bn1", blank)?;
    write(&db, "bn2", blank)?;
    assert!(write(&b, "bn1", blank)?.replayed);
    let pat = r#"{SELECT (COUNT(DISTINCT ?s) AS ?n) WHERE {?s <urn:title> "power"@en ; <urn:n> 42 }} FILTER(?n=2)"#;
    assert!(ask(&db, None, pat)?);
    db.compact_inserts()?;
    assert!(ask(&b, None, pat)? && ask(&b, None, BOTH)?);
    Ok(())
}

#[test]
fn failed_operation_does_not_consume_insert_receipts() -> Result<()> {
    let dir = tempdir()?;
    let db = independent(&dir)?;
    write(&db, "a", A)?;
    let before = db.current()?;
    assert!(write(&db, "error", "CREATE GRAPH <urn:a>").is_err());
    assert_eq!(db.current()?, before);
    assert!(write(&db, "bad", "INSERT DATA { <urn:s> <urn:p> }").is_err());
    assert_eq!(db.current()?, before);
    let (gate, tag) = Gate::read(&db.db)?;
    let lock = Gate {
        lock: rand::random(),
        ..gate
    };
    assert!(db.db.put_head(lock.bytes(), Some(&tag))?.written);
    let captured = db.frozen_cut(gate, None)?;
    write(&db, "b", B)?;
    assert_eq!(captured.inserts.len(), 1);
    assert!(db.recover()?);
    assert!(ask(&db, None, BOTH)?);
    Ok(())
}
#[test]
fn retired_ordered_prefix_is_rejected_without_writing() -> Result<()> {
    let dir = tempdir()?;
    let mut header = b"R226GAT1".to_vec();
    header.extend([1; 16]);
    header.extend([0; 24]);
    let raw = storage::seal(HEAD, header);
    let path = dir.path().join(HEAD);
    std::fs::write(&path, &raw)?;
    for result in [independent(&dir), local_updates(&dir)] {
        assert!(
            result
                .err()
                .is_some_and(|e| e.to_string().contains("unsupported graph HEAD"))
        );
        assert_eq!(std::fs::read(&path)?, raw);
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn delta_checksum_and_mode_are_checked_on_restart() -> Result<()> {
    let dir = tempdir()?;
    let db = independent(&dir)?;
    write(&db, "a", A)?;
    let key = db.db.list(delta::PREFIX)?.pop().unwrap();
    let file = dir.path().join(&key);
    let mut bytes = std::fs::read(&file)?;
    bytes[47] ^= 1;
    std::fs::write(file, bytes)?;
    let b = independent(&dir)?;
    assert!(
        b.prepare_query(None, "ASK { GRAPH <urn:a> {?s ?p ?o} }", false)
            .is_err()
    );
    assert!(write(&b, "a", A).is_err());
    let dir2 = tempdir()?;
    local_updates(&dir2)?;
    assert!(independent(&dir2).is_err());
    Ok(())
}

#[test]
fn insert_after_a_frozen_delete_cut_survives_the_gate_swap() -> Result<()> {
    let dir = tempdir()?;
    let a = independent(&dir)?;
    let b = independent(&dir)?;
    write(&a, "old", A)?;
    let (gate, tag) = Gate::read(&a.db)?;
    let frozen = Gate {
        lock: rand::random(),
        ..gate
    };
    assert!(a.db.put_head(frozen.bytes(), Some(&tag))?.written);
    let (_, tag) = Gate::read(&a.db)?;
    // Stage a real deletion, then append the same RDF before publishing
    // its cut. Only the receipt observed by the deletion can be consumed.
    let req = GroupUpdate::Sparql {
        id: "del",
        text: "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }",
    };
    let (_, base) = a.stage_wide(a.frozen_cut(gate, None)?, req, route(req)?.as_ref())?;
    let base = base.unwrap();
    let pat = "GRAPH <urn:a> {<urn:x> <urn:p> 1}";
    // This is an unpublished internal base. Exercise the exact staged cut
    // through a public snapshot handle, as an ordinary reader would.
    assert!(ask(&a, Some(base), pat).is_err());
    let staged = a.save_cut(&a.load_cut(base)?)?;
    assert!(!ask(&a, Some(staged), pat)?);
    write(&b, "new", A)?;
    assert!(
        a.db.put_head(Gate::new(base, Mode::Inserts).bytes(), Some(&tag))?
            .written
    );
    assert!(ask(&a, None, pat)?);
    let db = independent(&dir)?;
    assert!(db.commit(&[req], 0).pop().unwrap()?.replayed);
    assert!(ask(&db, None, pat)?);
    assert_eq!(db.compact_inserts()?, 1);
    assert!(ask(&db, None, pat)?);
    Ok(())
}

#[test]
fn large_single_object_insert_and_filtered_snapshot_survive_restart() -> Result<()> {
    let dir = tempdir()?;
    let db = independent(&dir)?;
    let text = large_insert(3000);
    write(&db, "bulk", &text)?;
    assert!(db.db.list("tx-data-")?.is_empty());
    assert_eq!(db.db.list(delta::PREFIX)?.len(), 1);
    write(&db, "a", A)?;
    let snapshot = db.snapshot()?;
    let reopened = independent(&dir)?;
    let pat = "{ SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:bulk> {?s ?p ?o} } } FILTER(?n=3000)";
    assert!(ask(&reopened, None, pat)?);
    assert_eq!(reopened.compact_inserts()?, 2);
    write(&reopened, "clear", "CLEAR GRAPH <urn:bulk>")?;
    assert!(!ask(&reopened, None, pat)?);
    assert!(ask(&reopened, Some(snapshot), pat)?);
    assert!(ask(&reopened, None, "GRAPH <urn:a> { <urn:x> <urn:p> 1 }")?);
    Ok(())
}

#[test]
fn mixed_batch_uses_one_atomic_cut_and_preserves_input_order() -> Result<()> {
    let dir = tempdir()?;
    let db = independent(&dir)?;
    let batch = vec![
        "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }".to_owned(),
        B.to_owned(),
    ];
    let rows = db
        .commit(
            &[
                GroupUpdate::Sparql { id: "a", text: A },
                GroupUpdate::Sparql { id: "a", text: A },
                GroupUpdate::Batch {
                    id: "batch",
                    updates: &batch,
                },
                GroupUpdate::Sparql { id: "a", text: A },
            ],
            1,
        )
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    assert!(rows[1].replayed && rows[3].replayed);
    assert!(!ask(&db, None, BOTH)?);
    assert!(ask(&db, None, "GRAPH <urn:b> {<urn:y> <urn:q> 2}")?);
    let doc = b"<urn:x> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:a> .\n";
    db.commit(
        &[GroupUpdate::NQuads {
            id: "nq",
            bytes: doc,
        }],
        1,
    )
    .pop()
    .unwrap()?;
    assert!(ask(&db, None, BOTH)?);
    Ok(())
}

#[test]
fn paged_cut_preserves_tips_active_and_folded_keys_and_rejects_missing_pages() -> Result<()> {
    let dir = tempdir()?;
    let db = independent(&dir)?;
    write(&db, "a", A)?;
    write(&db, "b", B)?;
    db.compact_inserts()?;
    for n in 0..10 {
        write(&db, &format!("fresh-{n}"), A)?;
    }
    let cut = db.current()?;
    assert_eq!(cut.tips.len(), 2);
    assert_eq!(cut.inserts.len(), 12);
    let id = db.write_cut(&cut, 174)?;
    assert_eq!(db.load_cut(id)?, cut);
    assert!(ask(&independent(&dir)?, Some(id), BOTH)?);
    let pages = db.db.list("tx-gp-")?;
    assert!(pages.len() > 2);
    let p = dir.path().join(&pages[1]);
    let body = std::fs::read(&p)?;
    std::fs::write(&p, std::fs::read(dir.path().join(&pages[0]))?)?;
    assert!(db.load_cut(id).is_err());
    std::fs::write(&p, body)?;
    assert_eq!(db.load_cut(id)?, cut);
    std::fs::remove_file(p)?;
    assert!(db.load_cut(id).is_err());
    Ok(())
}

fn local_updates(dir: &TempDir) -> Result<GraphDatabase> {
    Database::local(dir.path())?.into_graph_updates(None)
}

#[test]
fn local_delete_replacement_and_graph_resets_leave_gate_untouched() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let b = local_updates(&dir)?;
    assert!(independent(&dir).is_err());
    let gate = a.db.read(HEAD, 80)?.unwrap().0;
    write(&a, "a", A)?;
    write(&a, "duplicate", A)?;
    write(&b, "b", B)?;
    let snapshot = a.snapshot()?;
    let replace = "DELETE WHERE { GRAPH <urn:a> { ?s <urn:p> ?v } }; INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 2,3 } }";
    assert_eq!(write(&a, "replace", replace)?.version, 1);
    assert!(ask(&b, None, "GRAPH <urn:a> { <urn:x> <urn:p> 2,3 }")?);
    assert!(!ask(&b, None, BOTH)?);
    assert!(write(&b, "a", A)?.replayed);
    assert!(write(&b, "replace", replace)?.replayed);
    assert!(write(&b, "replace", "DROP GRAPH <urn:a>").is_err());
    write(&b, "new", A)?;
    write(
        &b,
        "del",
        "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 2 } }",
    )?;
    assert!(ask(&a, None, BOTH)?);
    assert!(!ask(&a, None, "GRAPH <urn:a> { <urn:x> <urn:p> 2 }")?);
    assert!(ask(&a, None, "GRAPH <urn:a> { <urn:x> <urn:p> 3 }")?);
    write(&a, "clear", "CLEAR GRAPH <urn:b>")?;
    assert!(ask(&b, None, "GRAPH <urn:b> {}")? && !ask(&b, None, BOTH)?);
    write(&b, "drop", "DROP GRAPH <urn:b>")?;
    assert!(!ask(&a, None, "GRAPH <urn:b> {}")?);
    assert!(write(&a, "fail", "DROP GRAPH <urn:b>").is_err());
    write(&a, "silent", "DROP SILENT GRAPH <urn:a>")?;
    assert!(write(&b, "new", A)?.replayed);
    assert!(!ask(&a, None, "GRAPH <urn:a> {}")?);
    assert_eq!(a.db.read(HEAD, 80)?.unwrap().0, gate);
    assert!(ask(&local_updates(&dir)?, Some(snapshot), BOTH)?);
    Ok(())
}

#[test]
fn concurrent_reinsert_survives_observed_drop_or_where_and_old_id_stays_consumed() -> Result<()> {
    for text in [
        "DROP SILENT GRAPH <urn:a>",
        "DELETE WHERE { GRAPH <urn:a> {?s ?p ?o} }",
    ] {
        let dir = tempdir()?;
        let a = local_updates(&dir)?;
        let b = local_updates(&dir)?;
        write(&a, "old", A)?;
        let gate = a.refresh()?;
        let seen = a.list(gate, Some(graph("urn:a")))?;
        // A distinct request for the SAME quad arrives after the observation.
        write(&b, "new", A)?;
        let req = GroupUpdate::Sparql { id: "erase", text };
        a.publish_local(gate, &seen, "urn:a", req)?;
        let old = b.snapshot()?;
        assert!(ask(&b, None, "GRAPH <urn:a> {<urn:x> <urn:p> 1}")?);
        assert!(write(&b, "erase", text)?.replayed);
        assert_eq!(b.compact_inserts()?, 1);
        write(&b, "again", text)?;
        assert!(write(&a, "old", A)?.replayed && write(&b, "new", A)?.replayed);
        assert!(!ask(&a, None, "GRAPH <urn:a> {?s ?p ?o}")?);
        assert!(ask(
            &local_updates(&dir)?,
            Some(old),
            "GRAPH <urn:a> {<urn:x> <urn:p> 1}"
        )?);
    }
    Ok(())
}

#[test]
fn local_crossing_a_wide_commit_rechecks_epoch_and_receipt() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let b = local_updates(&dir)?;
    write(&a, "a", A)?;
    write(&a, "b", B)?;
    let before = a.refresh()?;
    let local = "DELETE WHERE { GRAPH <urn:a> { ?s <urn:p> 9 } }";
    write(&a, "first", local)?;
    write(&a, "move", MOVE)?;
    assert!(a.refresh()?.epoch != before.epoch);
    assert!(ask(&a, None, MOVED)?);
    let request = GroupUpdate::Sparql {
        id: "stale",
        text: "DROP GRAPH <urn:a>",
    };
    assert!(
        b.commit(&[request], 0)
            .pop()
            .unwrap()
            .unwrap_err()
            .is::<Conflict>()
    );
    assert!(ask(&b, None, MOVED)?);
    assert!(write(&b, "first", local)?.replayed);
    assert!(write(&a, "move", MOVE)?.replayed);
    Ok(())
}

#[test]
fn local_slot_collision_recomputes_where_and_preserves_later_receipts() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let b = local_updates(&dir)?;
    write(&a, "init", A)?;
    let gate = a.refresh()?;
    let seen = a.list(gate, Some(graph("urn:a")))?;
    let text = "DELETE {GRAPH <urn:a>{<urn:x> <urn:p> ?x}} INSERT {GRAPH <urn:a>{<urn:x> <urn:p> ?y}} WHERE {GRAPH <urn:a>{<urn:x> <urn:p> ?x} VALUES (?x ?y) { (1 2) (2 3) }}";
    let req = GroupUpdate::Sparql { id: "second", text };
    write(&b, "first", text)?;
    assert!(
        a.publish_local(gate, &seen, "urn:a", req)
            .unwrap_err()
            .is::<Conflict>()
    );
    write(&a, "second", text)?;
    assert!(write(&b, "first", text)?.replayed);
    assert!(ask(&b, None, "GRAPH <urn:a> {<urn:x> <urn:p> 3}")?);
    assert!(!ask(&a, None, "GRAPH <urn:a> {<urn:x> <urn:p> 2}")?);
    assert_eq!(
        b.current()?
            .inserts
            .values()
            .filter(|&&active| active)
            .count(),
        0
    );
    Ok(())
}

#[test]
fn local_failed_batch_does_not_mask_default_graph_or_consume_blank_nodes() -> Result<()> {
    let dir = tempdir()?;
    let db = local_updates(&dir)?;
    let blank = r#"INSERT DATA { _:a <urn:title> "power"@en ; <urn:n> 42 }"#;
    write(&db, "blank1", blank)?;
    write(&db, "blank2", blank)?;
    write(&db, "a", A)?;
    let gate = db.refresh()?;
    let before = db.current()?;
    let fail = vec![
        "DROP GRAPH <urn:a>".to_owned(),
        "DROP GRAPH <urn:a>".to_owned(),
    ];
    assert!(
        db.commit(
            &[GroupUpdate::Batch {
                id: "failed",
                updates: &fail
            }],
            1
        )
        .remove(0)
        .is_err()
    );
    assert_eq!(db.current()?, before);
    let batch = vec![
        "DELETE WHERE { ?s <urn:n> ?n }".to_owned(),
        "INSERT DATA { <urn:s> <urn:ok> 1 }".to_owned(),
    ];
    db.commit(
        &[GroupUpdate::Batch {
            id: "batch",
            updates: &batch,
        }],
        1,
    )
    .remove(0)?;
    let b = local_updates(&dir)?;
    assert!(ask(
        &b,
        None,
        r#"{SELECT (COUNT(DISTINCT ?s) AS ?n) WHERE {?s <urn:title> "power"@en }} FILTER(?n=2) <urn:s> <urn:ok> 1 . GRAPH <urn:a> {<urn:x> <urn:p> 1}"#
    )?);
    assert!(!ask(&b, None, "?s <urn:n> 42")?);
    assert!(gate == b.refresh()?);
    let snapshot = b.snapshot()?;
    write(&b, "clear", "CLEAR DEFAULT")?;
    assert!(!ask(&db, None, "?s ?p ?o")?);
    assert!(ask(&db, Some(snapshot), "<urn:s> <urn:ok> 1")?);
    Ok(())
}

#[test]
fn local_observation_checksum_and_count_are_checked_on_restart() -> Result<()> {
    let dir = tempdir()?;
    let db = local_updates(&dir)?;
    write(&db, "a", A)?;
    write(&db, "remove", "DROP GRAPH <urn:a>")?;
    let key = db
        .db
        .list(delta::PREFIX)?
        .into_iter()
        .find(|s| s.len() == delta::PREFIX.len() + 112)
        .unwrap();
    let path = dir.path().join(&key);
    let mut bytes = std::fs::read(&path)?;
    assert_eq!(&bytes[..8], b"R226LOC1");
    assert_eq!(&bytes[8..12], &1u32.to_le_bytes());
    bytes[12] ^= 1;
    std::fs::write(&path, &bytes)?;
    assert!(local_updates(&dir)?.current().is_err());
    bytes[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    bytes.truncate(bytes.len() - 32);
    std::fs::write(path, storage::seal(&key, bytes))?;
    assert!(local_updates(&dir)?.current().is_err());
    Ok(())
}

#[test]
fn local_unknown_scope_and_cross_graph_inputs_stay_coordinated() -> Result<()> {
    let dir = tempdir()?;
    let db = local_updates(&dir)?;
    write(&db, "a", A)?;
    let initial = db.refresh()?;
    let op = "INSERT { GRAPH <urn:b> { ?s <urn:copy> ?o } } WHERE {GRAPH <urn:a> {?s <urn:p> ?o}}";
    write(&db, "copy", op)?;
    let copied = db.refresh()?;
    assert!(initial.epoch != copied.epoch);
    assert!(ask(&db, None, "GRAPH <urn:b>{<urn:x> <urn:copy> 1}")?);
    let variable = "DELETE {GRAPH ?g {?s ?p ?o}} WHERE {GRAPH ?g {?s ?p ?o}}";
    write(&db, "erase", variable)?;
    assert!(db.refresh()?.epoch != copied.epoch);
    assert!(!ask(&db, None, "GRAPH ?g {?s ?p ?o}")?);
    Ok(())
}

#[test]
fn delta_options_preserve_peer_writes_and_historical_visibility() -> Result<()> {
    let dir = tempdir()?;
    let fast = local_updates(&dir)?
        .with_delta_write_cache(true)
        .with_fast_delta_discovery(true);
    let peer = local_updates(&dir)?;
    write(&fast, "first", A)?;
    write(&peer, "other", B)?;
    let saved = fast.snapshot()?;
    assert!(ask(&fast, None, BOTH)?);
    write(
        &peer,
        "peer-insert",
        "INSERT DATA { GRAPH <urn:a> { <urn:z> <urn:p> 2 } }",
    )?;
    write(
        &fast,
        "clear",
        "DELETE WHERE { GRAPH <urn:a> { ?s <urn:p> ?o } }",
    )?;
    assert!(!ask(&peer, None, "GRAPH <urn:a> { ?s <urn:p> ?o }")?);
    write(&peer, "again", A)?;
    assert!(ask(&fast, None, BOTH)?);
    fast.compact_inserts()?;
    let reopened = local_updates(&dir)?;
    assert!(ask(&reopened, Some(saved), BOTH)?);
    assert!(ask(&reopened, None, BOTH)?);
    assert!(!ask(
        &reopened,
        None,
        "GRAPH <urn:a> { <urn:z> <urn:p> 2 }"
    )?);
    Ok(())
}

#[test]
fn disjoint_deletes_share_a_slot_and_retry_preserves_both_masks() -> Result<()> {
    let dir = tempdir()?;
    let a = local_updates(&dir)?;
    let b = local_updates(&dir)?;
    let g = graph("urn:a");
    write(
        &a,
        "seed",
        "INSERT {GRAPH <urn:a> {<urn:x> <urn:p> 1, 2, 3}} WHERE {}",
    )?;
    let snapshot = a.snapshot()?;
    let gate = a.refresh()?;
    let seen = a.list(gate, Some(g))?;
    assert_eq!(seen[&g].ordinal, 1);
    let delete_two = GroupUpdate::Sparql {
        id: "remove-two",
        text: "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 2 } }",
    };
    // Both writers start from the same slot. No RDF triple is shared
    // by the two DELETE DATA operations, but they target the same key.
    write(
        &b,
        "remove-one",
        "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }",
    )?;
    assert!(
        a.publish_local(gate, &seen, "urn:a", delete_two)
            .unwrap_err()
            .is::<Conflict>()
    );
    assert_eq!(a.current()?[&g].ordinal, 2);
    assert!(ask(&a, None, "GRAPH <urn:a> {<urn:x> <urn:p> 2, 3}")?);
    let result = a.commit(&[delete_two], 0).pop().unwrap()?;
    assert!(!result.replayed);
    assert_eq!(a.current()?[&g].ordinal, 3);
    assert!(b.commit(&[delete_two], 0).pop().unwrap()?.replayed);
    let reopened = local_updates(&dir)?;
    assert!(ask(&reopened, None, "GRAPH <urn:a> { <urn:x> <urn:p> 3 }")?);
    assert!(!ask(
        &reopened,
        None,
        "GRAPH <urn:a> { <urn:x> <urn:p> ?o FILTER(?o IN (1, 2)) }"
    )?);
    assert!(ask(
        &reopened,
        Some(snapshot),
        "GRAPH <urn:a> {<urn:x> <urn:p> 1, 2, 3}"
    )?);
    Ok(())
}

#[test]
fn blind_inserts_bypass_frozen_gate_and_preserve_running_reads() -> Result<()> {
    let dir = tempdir()?;
    let reader = local_updates(&dir)?;
    let writer = local_updates(&dir)?;
    write(&reader, "first", A)?;
    let pattern = "GRAPH <urn:a> { <urn:x> <urn:p> 2 }";
    let running = reader.prepare_query(None, &format!("ASK {{ {pattern} }}"), false)?;
    let (gate, tag) = Gate::read(&reader.db)?;
    let locked = Gate {
        lock: [1; 16],
        ..gate
    };
    assert!(reader.db.put_head(locked.bytes(), Some(&tag))?.written);
    let value = "INSERT DATA {GRAPH <urn:a> {<urn:x> <urn:p> 2}}";
    for id in ["second", "duplicate"] {
        let commit = writer
            .commit(&[GroupUpdate::Sparql { id, text: value }], 0)
            .pop()
            .unwrap()?;
        assert_eq!(commit.conflicts, 0);
        assert!(!commit.replayed);
    }
    assert_eq!(running.execute()?, Answer::Ask(false));
    assert!(reader.recover()?);
    let state = reader.current()?;
    assert!(state.tips.is_empty());
    assert_eq!(state.inserts.len(), 3);
    assert!(ask(&reader, None, pattern)?);
    assert!(ask(
        &reader,
        None,
        "{ SELECT (COUNT(*) AS ?count) WHERE {GRAPH <urn:a> {?s ?p ?o}} } FILTER(?count=2)"
    )?);
    Ok(())
}

fn tombstones(dir: &TempDir) -> Result<GraphDatabase> {
    Database::local(dir.path())?.into_graph_tombstones(None)
}
const REMOVE_X: &str = "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }";
const HAS_X: &str = "GRAPH <urn:a> { <urn:x> <urn:p> 1 }";

#[test]
fn removal_receipts_on_a_shared_observation_do_not_contend() -> Result<()> {
    let dir = tempdir()?;
    let a = tombstones(&dir)?;
    let b = tombstones(&dir)?;
    write(
        &a,
        "seed",
        "INSERT {GRAPH <urn:a> {<urn:x> <urn:p> 1, 2, 3}} WHERE {}",
    )?;
    let g = graph("urn:a");
    let gate = a.refresh()?;
    let seen = a.list(gate, Some(g))?;
    let first = a.snapshot()?;
    let reader = a.prepare_query(None, &format!("ASK {{ {HAS_X} }}"), false)?;
    let one = write(&b, "one", REMOVE_X)?;
    assert_eq!(one.conflicts, 0);
    assert_eq!(one.version >> 63, 1);
    a.publish_removal(
        seen.clone(),
        "urn:a",
        "two",
        "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 2 } }",
    )?;
    a.publish_removal(seen, "urn:a", "again", REMOVE_X)?;
    let cut = a.current()?;
    assert_eq!(cut.removes.len(), 3);
    assert_eq!(cut[&g].ordinal, 1);
    assert!(gate == a.refresh()?);
    let saved = a.write_cut(&cut, 109)?;
    assert_eq!(b.load_cut(saved)?, cut);
    assert!(reader.execute()? == Answer::Ask(true));
    assert!(ask(
        &b,
        Some(first),
        "GRAPH <urn:a> {<urn:x> <urn:p> 1, 2, 3}"
    )?);
    assert!(!ask(
        &b,
        None,
        "GRAPH <urn:a> {<urn:x> <urn:p> ?o FILTER(?o IN(1,2))}"
    )?);
    assert!(ask(&b, None, "GRAPH <urn:a> {<urn:x> <urn:p> 3}")?);
    write(&a, "new", A)?;
    let replay = write(&tombstones(&dir)?, "one", REMOVE_X)?;
    assert!(replay.replayed && replay.version == one.version);
    assert!(
        write(
            &a,
            "one",
            "DELETE DATA { GRAPH <urn:a> {<urn:x> <urn:p> 3} }"
        )
        .is_err()
    );
    assert!(ask(&a, None, HAS_X)?);
    assert!(!ask(&a, Some(saved), HAS_X)?);
    assert!(local_updates(&dir).is_err());
    Ok(())
}

#[test]
fn removal_targets_survive_promotion_and_preserve_later_adds() -> Result<()> {
    let dir = tempdir()?;
    let a = tombstones(&dir)?.with_delta_write_cache(true);
    let b = tombstones(&dir)?;
    write(&a, "x", A)?;
    write(
        &a,
        "duplicate",
        "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 . <urn:a> <urn:p> 2 } }",
    )?;
    let seen = b.current()?;
    assert_eq!(a.compact_inserts()?, 2);
    b.publish_removal(seen, "urn:a", "remove", REMOVE_X)?;
    assert!(!ask(&a, None, HAS_X)?);
    assert!(ask(&a, None, "GRAPH <urn:a> { <urn:a> <urn:p> 2 }")?);
    write(&a, "next", A)?;
    let seen = b.current()?;
    write(&a, "readd", A)?;
    write(
        &a,
        "local",
        "INSERT { GRAPH <urn:a> { <urn:y> <urn:p> 2 } } WHERE {}",
    )?;
    b.publish_removal(seen, "urn:a", "late", REMOVE_X)?;
    assert!(ask(&a, None, HAS_X)?);
    write(&a, "mask-all", REMOVE_X)?;
    assert!(!ask(&b, None, HAS_X)?);
    write(
        &a,
        "delete-dependent",
        "DELETE { GRAPH <urn:a> { <urn:y> <urn:p> 2 } } WHERE { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }",
    )?;
    assert!(ask(&b, None, "GRAPH <urn:a> { <urn:y> <urn:p> 2 }")?);
    let old = a.snapshot()?;
    write(&a, "drop", "DROP GRAPH <urn:a>")?;
    write(&a, "recreate", A)?;
    assert!(ask(&tombstones(&dir)?, None, HAS_X)?);
    assert!(!ask(&b, Some(old), HAS_X)?);
    Ok(())
}

#[test]
fn exact_delete_patterns_only_and_no_op_receipts() -> Result<()> {
    let dir = tempdir()?;
    let db = tombstones(&dir)?;
    let wildcard = "DELETE WHERE { GRAPH <urn:a> { ?s <urn:p> ?o } }";
    assert!(tombstone::eligible(wildcard)?);
    assert!(!tombstone::eligible(MOVE)?);
    assert!(!tombstone::eligible(
        "DELETE WHERE { ?s ?p ?o . ?s ?p2 ?o2 }"
    )?);
    let no_op = write(&db, "empty", wildcard)?;
    write(&db, "a", A)?;
    write(&db, "b", B)?;
    assert_eq!(write(&db, "empty", wildcard)?.version, no_op.version);
    assert!(ask(&db, None, BOTH)?);
    assert_eq!(write(&db, "now", wildcard)?.version >> 63, 1);
    assert!(!ask(&db, None, HAS_X)?);
    assert!(ask(
        &db,
        None,
        "GRAPH <urn:a> {} GRAPH <urn:b> { <urn:y> <urn:q> 2 }"
    )?);
    write(&db, "default", "INSERT DATA { <urn:x> <urn:p> 1 }")?;
    write(&db, "remove", "DELETE WHERE { ?s ?p ?o }")?;
    assert!(!ask(&db, None, "?s ?p ?o")?);
    write(&db, "move", MOVE)?;
    assert!(!ask(&db, None, "GRAPH <urn:b> { <urn:x> <urn:p> 1 }")?);
    assert!(!ask(&tombstones(&dir)?, None, HAS_X)?);
    Ok(())
}

#[test]
fn immutable_removal_is_bound_to_its_key_and_checked_on_reopen() -> Result<()> {
    let dir = tempdir()?;
    let a = tombstones(&dir)?;
    write(&a, "x", A)?;
    write(&a, "remove", REMOVE_X)?;
    write(&a, "remove2", REMOVE_X)?;
    let cut = a.current()?;
    let records = cut
        .removes
        .iter()
        .map(|k| dir.path().join(format!("{}01", k.name())))
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 2);
    let data = std::fs::read(&records[0])?;
    assert_eq!(data.len(), 120);
    std::fs::write(&records[1], data)?;
    assert!(ask(&tombstones(&dir)?, None, HAS_X).is_err());
    std::fs::remove_file(&records[1])?;
    let handle = a.save_cut(&cut)?;
    assert!(ask(&tombstones(&dir)?, Some(handle), HAS_X).is_err());
    Ok(())
}

#[test]
fn removal_on_a_seed_pack_does_not_leak_to_a_sibling_graph() -> Result<()> {
    let source = tempdir()?;
    let dir = tempdir()?;
    let db = Database::local(source.path())?;
    db.update("initial","INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1,2 } GRAPH <urn:b> { <urn:x> <urn:p> 1,2 } }")?;
    for f in std::fs::read_dir(source.path())? {
        let f = f?;
        if f.file_name().to_string_lossy().starts_with("tx-") {
            std::fs::copy(f.path(), dir.path().join(f.file_name()))?;
        }
    }
    let raw = std::fs::read(source.path().join(HEAD))?;
    let seeded = Database::local(dir.path())?.into_graph_tombstones(Some(&raw))?;
    let before = seeded.snapshot()?;
    write(&seeded, "remove", REMOVE_X)?;
    assert!(!ask(&seeded, None, HAS_X)?);
    write(
        &seeded,
        "edit",
        "INSERT { GRAPH <urn:a> { <urn:q> <urn:r> 17 } } WHERE {}",
    )?;
    let peer = tombstones(&dir)?;
    assert!(!ask(&peer, None, HAS_X)?);
    assert!(ask(
        &peer,
        None,
        "GRAPH <urn:b> { <urn:x> <urn:p> 1,2 } GRAPH <urn:a> { <urn:x> <urn:p> 2 }"
    )?);
    assert!(ask(&peer, Some(before), HAS_X)?);
    let restore = b"<urn:x> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:a> .\n";
    peer.commit(
        &[GroupUpdate::NQuads {
            id: "nq",
            bytes: restore,
        }],
        0,
    )
    .pop()
    .unwrap()?;
    assert!(ask(&seeded, None, HAS_X)?);
    Ok(())
}

#[test]
fn removal_across_a_wide_commit_preserves_fresh_occurrences_and_bindings() -> Result<()> {
    let dir = tempdir()?;
    let a = tombstones(&dir)?;
    let b = tombstones(&dir)?;
    write(&a, "seed", A)?;
    let observed = b.current()?;
    write(
        &a,
        "together",
        "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } GRAPH <urn:b> { <urn:y> <urn:q> 2 } }",
    )?;
    b.publish_removal(observed, "urn:a", "late", REMOVE_X)?;
    assert!(ask(&a, None, BOTH)?);
    let id = a.snapshot()?;
    write(&a, "delete-all", REMOVE_X)?;
    write(&a, "move", MOVE)?;
    assert!(!ask(&a, None, "GRAPH <urn:b> { <urn:x> <urn:p> 1 }")?);
    assert!(ask(&a, Some(id), BOTH)?);
    write(&b, "new-value", A)?;
    write(&a, "really-move", MOVE)?;
    assert!(ask(&tombstones(&dir)?, None, MOVED)?);
    Ok(())
}

#[test]
fn removal_of_shared_blank_and_literal_terms_is_graph_local() -> Result<()> {
    let dir = tempdir()?;
    let db = tombstones(&dir)?;
    let bytes=b"_:s <urn:label> \"Blue\"@en <urn:a> .\n_:s <urn:label> \"Blue\"@en <urn:b> .\n_:s <urn:label> \"Blue\"@fr <urn:a> .\n";
    db.commit(&[GroupUpdate::NQuads { id: "seed", bytes }], 0)
        .pop()
        .unwrap()?;
    let old = db.snapshot()?;
    let common =
        "GRAPH <urn:a> { ?s <urn:label> \"Blue\"@en } GRAPH <urn:b> { ?s <urn:label> \"Blue\"@en }";
    assert!(ask(&db, None, common)?);
    let del = write(
        &db,
        "en",
        "DELETE WHERE { GRAPH <urn:a> { ?s <urn:label> \"Blue\"@en } }",
    )?;
    assert_eq!(del.version >> 63, 1);
    let peer = tombstones(&dir)?;
    assert!(ask(&peer, Some(old), common)?);
    assert!(!ask(&peer, None, common)?);
    assert!(ask(
        &peer,
        None,
        "GRAPH <urn:a> { ?s <urn:label> \"Blue\"@fr } GRAPH <urn:b> { ?s <urn:label> \"Blue\"@en }"
    )?);
    Ok(())
}

#[test]
fn duplicate_removal_request_uses_one_winning_observation() -> Result<()> {
    let dir = tempdir()?;
    let a = tombstones(&dir)?;
    let b = tombstones(&dir)?;
    write(&a, "old", A)?;
    let earlier = a.current()?;
    write(&b, "new", A)?;
    let later = b.current()?;
    let first = a.publish_removal(earlier, "urn:a", "one", REMOVE_X)?;
    let replay = b.publish_removal(later, "urn:a", "one", REMOVE_X)?;
    assert!(replay.replayed && replay.version == first.version);
    assert_eq!(b.current()?.removes.len(), 1);
    assert!(ask(&tombstones(&dir)?, None, HAS_X)?);
    Ok(())
}

fn members(db: &GraphDatabase, name: &str) -> Result<u64> {
    let cut = db.current()?;
    let target = if cut.contains_key(&graph(name)) {
        graph(name)
    } else {
        SEED
    };
    let mut tx = db.transaction(&cut, target, "inspect")?;
    let (cache, root) = tx.state.membership();
    let records = super::super::membership::records(
        &tx.lease.backend,
        cache,
        root.context("missing membership root")?,
    )?;
    Ok(records.get(name).map_or(0, |r| r.quads))
}

#[test]
fn incremental_masks_preserve_a_later_occurrence_and_reinsert() -> Result<()> {
    let dir = tempdir()?;
    let db = tombstones(&dir)?.with_incremental_membership(true);
    let peer = tombstones(&dir)?;
    write(&db, "base", EDIT_A)?;
    let seen = peer.current()?;
    write(
        &db,
        "duplicate",
        "INSERT DATA { GRAPH <urn:a> { <urn:a> <urn:p> 2 . <urn:x> <urn:p> 1 } }",
    )?;
    peer.publish_removal(seen, "urn:a", "late", REMOVE_X)?;
    assert_eq!(db.compact_inserts()?, 1);
    assert_eq!(members(&db, "urn:a")?, 2);
    assert!(ask(&db, None, HAS_X)?);
    let old = db.snapshot()?;
    write(&db, "remove", REMOVE_X)?;
    write(
        &db,
        "other",
        "INSERT { GRAPH <urn:a> { <urn:y> <urn:p> 3 } } WHERE {}",
    )?;
    assert_eq!(members(&db, "urn:a")?, 2);
    assert!(!ask(&peer, None, HAS_X)?);
    write(&db, "readd", EDIT_A)?;
    assert_eq!(members(&db, "urn:a")?, 3);
    write(&db, "again", REMOVE_X)?;
    write(&db, "immediate", EDIT_A)?;
    assert_eq!(members(&db, "urn:a")?, 3);
    assert!(ask(&peer, None, HAS_X)?);
    assert!(ask(&peer, Some(old), HAS_X)?);
    Ok(())
}

#[test]
fn incremental_masks_preserve_graph_and_term_identity_in_wide_edits() -> Result<()> {
    let dir = tempdir()?;
    let db = tombstones(&dir)?.with_incremental_membership(true);
    db.commit(&[GroupUpdate::NQuads {id:"shared",bytes:b"_:b <urn:p> \"blue\"@fr <urn:a> .\n_:b <urn:p> \"blue\"@en <urn:a> .\n_:b <urn:p> \"blue\"@en <urn:b> .\n<urn:x> <urn:p> \"one\" .\n"}],0).pop().unwrap()?;
    write(&db, "base", EDIT_A)?;
    write(
        &db,
        "remove-en",
        r#"DELETE WHERE { GRAPH <urn:a> { ?b <urn:p> "blue"@en } }"#,
    )?;
    write(
        &db,
        "remove-default",
        r#"DELETE DATA { <urn:x> <urn:p> "one" }"#,
    )?;
    write(
        &db,
        "wide",
        r#"INSERT DATA { GRAPH <urn:a> { <urn:new> <urn:p> 4 } <urn:y> <urn:p> "two" }"#,
    )?;
    assert_eq!(members(&db, "urn:a")?, 3);
    assert_eq!(members(&db, "urn:b")?, 1);
    assert_eq!(members(&db, "")?, 1);
    assert!(ask(
        &db,
        None,
        r#"GRAPH <urn:a> { ?b <urn:p> "blue"@fr } GRAPH <urn:b> { ?b <urn:p> "blue"@en }"#
    )?);
    assert!(!ask(
        &db,
        None,
        r#"GRAPH <urn:a> { ?b <urn:p> "blue"@en }"#
    )?);
    Ok(())
}

#[test]
fn packs_are_optional_verified_and_never_extend_the_saved_cut() -> Result<()> {
    let dir = tempdir()?;
    let open = || -> Result<GraphDatabase> {
        Ok(tombstones(&dir)?
            .with_incremental_membership(true)
            .with_tombstone_packs(true))
    };
    let db = open()?;
    write(&db, "initial", EDIT_A)?;
    for i in 0..31 {
        write(
            &db,
            &format!("noop-{i}"),
            "DELETE DATA { GRAPH <urn:a> { <urn:missing> <urn:p> 1 } }",
        )?;
    }
    let old = db.snapshot()?;
    write(&db, "remove", REMOVE_X)?;
    let paths = db.db.list(bundle::PREFIX)?;
    assert_eq!(paths.len(), 2);
    let reader = open()?;
    assert!(ask(&reader, Some(old), HAS_X)?);
    assert!(!ask(&reader, None, HAS_X)?);
    assert!(write(&reader, "remove", REMOVE_X)?.replayed);
    assert!(!ask(&tombstones(&dir)?, None, HAS_X)?);
    // Invalid or missing hints must fall back to authoritative receipts.
    let a = dir.path().join(&paths[0]);
    let b = dir.path().join(&paths[1]);
    std::fs::copy(&a, &b)?;
    std::fs::remove_file(&a)?;
    let reader = open()?;
    assert!(!ask(&reader, None, HAS_X)?);
    assert!(ask(&reader, Some(old), HAS_X)?);
    write(&reader, "again", EDIT_A)?;
    assert!(ask(&open()?, None, HAS_X)?);
    assert_eq!(members(&reader, "urn:a")?, 1);
    Ok(())
}

#[test]
fn dense_masks_rebuild_the_exact_final_membership() -> Result<()> {
    let dir = tempdir()?;
    let db = tombstones(&dir)?.with_incremental_membership(true);
    let rows: String = (0..4100)
        .map(|i| format!("<urn:s{i}> <urn:p> 1 . "))
        .collect();
    write(
        &db,
        "seed",
        &format!("INSERT {{ GRAPH <urn:a> {{ {rows} }} }} WHERE {{}}"),
    )?;
    write(
        &db,
        "dense",
        "DELETE WHERE { GRAPH <urn:a> { ?s <urn:p> 1 } }",
    )?;
    write(&db, "later", EDIT_A)?;
    assert!(ask(&db, None, HAS_X)?);
    assert_eq!(members(&db, "urn:a")?, 1);
    Ok(())
}

#[test]
fn delete_layouts_preserve_replay_snapshot_folding_and_reinsert_order() -> Result<()> {
    for split in [false, true] {
        for indexed in [false, true] {
            let dir = tempdir()?;
            let open = || -> Result<GraphDatabase> {
                Ok(Database::local(dir.path())?
                    .into_graph_tombstones_with_layout(None, split, indexed)?
                    .with_tombstone_packs(true)
                    .with_shared_delete_reads(true)
                    .with_incremental_membership(true))
            };
            let db = open()?;
            assert!(
                Database::local(dir.path())?
                    .into_graph_tombstones_with_layout(None, !split, indexed)
                    .is_err()
            );
            assert!(
                Database::local(dir.path())?
                    .into_graph_tombstones_with_layout(None, split, !indexed)
                    .is_err()
            );
            let peer = open()?;
            write(&db, "start", A)?;
            write(&db, "seed-b", EDIT_B)?;
            let old = db.snapshot()?;
            let requests = [
                GroupUpdate::Sparql {
                    id: "mask1",
                    text: REMOVE_X,
                },
                GroupUpdate::Sparql {
                    id: "mask2",
                    text: REMOVE_X,
                },
                GroupUpdate::Sparql { id: "add", text: A },
                GroupUpdate::Sparql {
                    id: "mask1",
                    text: REMOVE_X,
                },
                GroupUpdate::Sparql {
                    id: "other",
                    text: "DELETE WHERE { GRAPH <urn:a> { ?s <urn:z> ?o } }",
                },
            ];
            let acks = peer
                .commit(&requests, 2)
                .into_iter()
                .collect::<Result<Vec<_>>>()?;
            assert_eq!(acks.len(), 5);
            assert!(acks[3].replayed && acks[0].version == acks[3].version);
            assert!(ask(&db, None, BOTH)?);
            assert!(write(&db, "mask1", "DELETE WHERE { GRAPH <urn:a> { ?s ?p ?o } }").is_err());
            assert_eq!(db.compact_inserts()?, 2);
            write(&peer, "after-fold", REMOVE_X)?;
            assert!(!ask(&db, None, HAS_X)?);
            assert!(ask(&db, Some(old), BOTH)?);
            assert!(write(&db, "start", A)?.replayed);
            assert!(!ask(&db, None, HAS_X)?);
            write(&db, "restart", A)?;
            write(&db, "move", MOVE)?;
            assert!(ask(&open()?, None, MOVED)?);
            assert!(ask(&peer, Some(old), BOTH)?);
            write(&db, "default", "INSERT DATA { <urn:x> <urn:p> 1 }")?;
            write(&peer, "default-del", "DELETE WHERE { ?s ?p ?o }")?;
            assert!(!ask(&db, None, "?s ?p ?o")?);
            for i in 0..16 {
                write(&db, &format!("p-{i}"), REMOVE_X)?;
            }
            assert!(!open()?.db.list(bundle::PREFIX)?.is_empty());
            assert!(ask(&open()?, None, MOVED)?);
        }
    }
    Ok(())
}

#[test]
fn shared_deletes_stop_at_graph_barriers_duplicate_ids_and_invalid_commands() -> Result<()> {
    let dir = tempdir()?;
    let db = tombstones(&dir)?.with_shared_delete_reads(true);
    write(&db, "x", EDIT_A)?;
    write(&db, "y", EDIT_B)?;
    let delete_b = "DELETE WHERE { GRAPH <urn:b> { ?s ?p ?o } }";
    let responses = db.commit(
        &[
            GroupUpdate::Sparql {
                id: "mask",
                text: REMOVE_X,
            },
            GroupUpdate::Sparql {
                id: "mask",
                text: REMOVE_X,
            },
            GroupUpdate::Sparql {
                id: "mask2",
                text: REMOVE_X,
            },
            GroupUpdate::Sparql {
                id: "bad",
                text: "DELETE DATA { ",
            },
            GroupUpdate::Sparql {
                id: "other",
                text: delete_b,
            },
            GroupUpdate::Sparql { id: "add", text: A },
            GroupUpdate::Sparql {
                id: "dep",
                text: MOVE,
            },
        ],
        0,
    );
    assert_eq!(responses.len(), 7);
    assert!(responses[1].as_ref().unwrap().replayed);
    assert!(
        responses
            .iter()
            .enumerate()
            .all(|(i, r)| r.is_err() == (i == 3))
    );
    assert!(ask(&db, None, HAS_X)?);
    assert!(!ask(&db, None, "GRAPH <urn:b> { ?s ?p ?o }")?);
    Ok(())
}

#[test]
fn cold_directory_finds_prior_inserts_and_all_graph_slots() -> Result<()> {
    let dir = tempdir()?;
    let open = || Database::local(dir.path())?.into_graph_tombstones_with_layout(None, true, true);
    let db = open()?;
    for i in 0..130 {
        write(
            &db,
            &format!("id-{i}"),
            &format!("INSERT DATA {{ GRAPH <urn:a> {{ <urn:s{i}> <urn:p> 1 }} }}"),
        )?;
    }
    let cold = open()?;
    write(&cold, "newest", A)?;
    assert_eq!(cold.current()?.inserts.len(), 131);
    write(&open()?, "masked", REMOVE_X)?;
    assert!(!ask(&db, None, HAS_X)?);
    assert!(ask(&db, None, "GRAPH <urn:a> { <urn:s129> <urn:p> 1 }")?);
    for i in 0..6 {
        write(
            &db,
            &format!("local-{i}"),
            &format!("INSERT {{ GRAPH <urn:a> {{ <urn:l{i}> <urn:p> 2 }} }} WHERE {{}}"),
        )?;
    }
    write(
        &open()?,
        "new-local",
        "DELETE DATA { GRAPH <urn:a> { <urn:l5> <urn:p> 2 } }",
    )?;
    assert!(!ask(
        &open()?,
        None,
        "GRAPH <urn:a> { <urn:l5> <urn:p> 2 }"
    )?);
    assert!(ask(&open()?, None, "GRAPH <urn:a> { <urn:l4> <urn:p> 2 }")?);
    Ok(())
}

#[test]
fn competing_index_writers_and_same_id_replays_claim_contiguous_positions() -> Result<()> {
    let dir = tempdir()?;
    let open = || Database::local(dir.path())?.into_graph_tombstones_with_layout(None, false, true);
    let writer = open()?;
    let peer = open()?;
    let (x, y) = rayon::join(|| write(&writer, "one", A), || write(&peer, "one", A));
    let (x, y) = (x?, y?);
    assert_eq!(x.version, y.version);
    assert_ne!(x.replayed, y.replayed);
    let (x, y) = rayon::join(|| write(&writer, "two", A), || write(&peer, "three", A));
    assert!(!x?.replayed && !y?.replayed);
    let cold = open()?;
    assert_eq!(cold.current()?.inserts.len(), 3);
    let observed = cold.deletion_cut(cold.refresh()?, graph("urn:a"))?;
    assert_eq!(observed.inserts.len(), 3);
    write(&writer, "four", A)?;
    cold.publish_removal(observed, "urn:a", "mask", REMOVE_X)?;
    assert!(ask(&peer, None, HAS_X)?);
    write(&peer, "mask-again", REMOVE_X)?;
    assert!(!ask(&open()?, None, HAS_X)?);
    Ok(())
}

#[test]
fn indexed_directory_rejects_corruption_and_listing_holes() -> Result<()> {
    let dir = tempdir()?;
    let open = || Database::local(dir.path())?.into_graph_tombstones_with_layout(None, true, true);
    let db = open()?;
    write(&db, "one", A)?;
    write(&db, "two", A)?;
    let mut names = db.db.list(delta::PREFIX)?;
    names.sort();
    assert_eq!(names.len(), 2);
    let file = dir.path().join(&names[0]);
    let mut bytes = std::fs::read(&file)?;
    assert_eq!(bytes.len(), 72);
    bytes[18] ^= 1;
    std::fs::write(&file, bytes)?;
    assert!(write(&open()?, "mask", REMOVE_X).is_err());
    assert!(open()?.current().is_err());
    std::fs::remove_file(file)?;
    assert!(open()?.current().is_err());
    Ok(())
}

fn large_insert(rows: u32) -> String {
    use std::fmt::Write;
    let mut text = String::from("INSERT DATA { GRAPH <urn:bulk> { ");
    for i in 0..rows {
        let value = super::super::sha(&i.to_le_bytes());
        write!(&mut text, "<urn:s{i}> <urn:p> \"{value}\" . ").unwrap();
    }
    text.push_str("} }");
    text
}

#[test]
fn single_insert_range_verifies_header_survives_fold_and_keeps_removals() -> Result<()> {
    let dir = tempdir()?;
    let db = tombstones(&dir)?.with_delta_write_cache(true);
    let text = large_insert(7000);
    let probe = "GRAPH <urn:bulk> { <urn:s2000> <urn:p> ?o }";
    let v = write(&db, "bulk", &text)?;
    let keys = db.db.list(delta::PREFIX)?;
    assert_eq!(keys.len(), 1);
    assert!(db.db.list("tx-data-")?.is_empty());
    let path = dir.path().join(&keys[0]);
    let raw = std::fs::read(&path)?;
    assert_eq!(&raw[..8], b"R226INS3");
    assert!(raw.len() > 200_000);
    let start = 132 + u32::from_le_bytes(raw[96..100].try_into()?) as usize;
    assert_eq!(
        raw.len(),
        start + u64::from_le_bytes(raw[88..96].try_into()?) as usize
    );
    let old = db.snapshot()?;
    let peer = tombstones(&dir)?;
    let before = peer.database().io().read_bytes;
    assert!(ask(&peer, Some(old), probe)?);
    let after = peer.database().io().read_bytes;
    assert!(
        after - before < raw.len() as u64 / 2,
        "read {} of {}",
        after - before,
        raw.len()
    );
    assert_eq!(write(&peer, "bulk", &text)?.version, v.version);
    assert!(
        write(
            &peer,
            "bulk",
            "INSERT DATA { GRAPH <urn:bulk> { <urn:x> <urn:p> 1 } }"
        )
        .is_err()
    );
    let mut damaged = raw.clone();
    damaged[100] ^= 1;
    std::fs::write(&path, &damaged)?;
    assert!(ask(&tombstones(&dir)?, Some(old), probe).is_err());
    std::fs::write(&path, &raw[..raw.len() - 1])?;
    assert!(ask(&tombstones(&dir)?, Some(old), probe).is_err());
    std::fs::write(&path, &raw)?;
    write(
        &db,
        "erase",
        "DELETE WHERE { GRAPH <urn:bulk> { <urn:s2000> <urn:p> ?o } }",
    )?;
    assert!(!ask(&peer, None, probe)?);
    assert_eq!(peer.compact_inserts()?, 1);
    let fresh = tombstones(&dir)?;
    assert!(!ask(&fresh, None, probe)?);
    assert!(ask(&fresh, Some(old), probe)?);
    assert!(ask(
        &fresh,
        None,
        "GRAPH <urn:bulk> { <urn:s2001> <urn:p> ?o }"
    )?);
    assert!(write(&fresh, "bulk", &text)?.replayed);
    assert!(!ask(&fresh, None, probe)?);
    Ok(())
}

#[test]
fn reads_prior_small_and_external_insert_records() -> Result<()> {
    for (n, external) in [(1, false), (3000, true)] {
        let dir = tempdir()?;
        let db = independent(&dir)?;
        let text = large_insert(n);
        write(&db, "first", &text)?;
        let key = db.db.list(delta::PREFIX)?.pop().unwrap();
        let path = dir.path().join(&key);
        let raw = std::fs::read(&path)?;
        let end = 100 + u32::from_le_bytes(raw[96..100].try_into()?) as usize;
        let mut legacy = raw[..end].to_vec();
        legacy[..8].copy_from_slice(b"R226INS2");
        let rdf = &raw[end + 32..];
        assert_eq!(external, rdf.len() > 65536);
        if external {
            let data = dir
                .path()
                .join(format!("tx-data-{}", hex::encode(&raw[40..56])));
            std::fs::write(data, rdf)?;
        } else {
            legacy.extend_from_slice(rdf)
        }
        std::fs::write(&path, storage::seal(&key, legacy))?;
        let peer = independent(&dir)?;
        assert!(ask(
            &peer,
            None,
            "GRAPH <urn:bulk> { <urn:s0> <urn:p> ?o }"
        )?);
        assert!(write(&peer, "first", &text)?.replayed);
    }
    Ok(())
}

#[test]
fn physical_insert_limit_checks_eof_before_large_allocations() -> Result<()> {
    // Sparse file tests physical prefix validation only. It is not a generated
    // 1 GiB RDF graph and has no valid RDF payload.
    let dir = tempdir()?;
    let db = independent(&dir)?;
    let key = delta::Key(graph("urn:bulk"), graph("sparse")).name();
    let mut header = vec![0u8; 101];
    header[..8].copy_from_slice(b"R226INS3");
    header[88..96].copy_from_slice(&((1u64 << 30) - 133).to_le_bytes());
    header[96..100].copy_from_slice(&1u32.to_le_bytes());
    let path = dir.path().join(&key);
    std::fs::write(&path, storage::seal(&key, header))?;
    let file = std::fs::OpenOptions::new().write(true).open(&path)?;
    file.set_len(1 << 30)?;
    let before = db.database().io().read_bytes;
    assert_eq!(record::load(&db.db, &key)?.len(), 133);
    assert_eq!(db.database().io().read_bytes - before, 4096);
    file.set_len((1 << 30) + 1)?;
    assert!(record::load(&db.db, &key).is_err());
    Ok(())
}

#[test]
fn streamed_insert_keeps_batched_dictionaries_in_one_receipt() -> Result<()> {
    use super::super::{ParsedUpload, PreparedUpload};
    use std::fmt::Write;
    let dir = tempdir()?;
    let mut db = tombstones(&dir)?;
    db.insert_chunk_bytes = 1024;
    let mut text = String::from("INSERT DATA { GRAPH <urn:bulk> { _:a <urn:before> 1 . ");
    let word = "x".repeat(16_000);
    for i in 0..600 {
        writeln!(&mut text, "<urn:s{i}> <urn:p> \"{i}{word}\" .").unwrap();
    }
    text.push_str("_:a <urn:after> 2 . } }");
    let ParsedUpload::Insert(data) = PreparedUpload::sparql(text.as_bytes(), None)? else {
        panic!("expected a streamed insert")
    };
    let request = GroupUpdate::Upload {
        id: "multi",
        data: &data,
    };
    let commit = db.commit(&[request], 0).pop().unwrap()?;
    assert!(!commit.replayed);
    assert!(db.commit(&[request], 0).pop().unwrap()?.replayed);
    assert!(write(&db, "multi", &text)?.replayed);
    let keys = db.db.list(delta::PREFIX)?;
    assert_eq!(keys.len(), 1);
    assert!(db.db.list("tx-data-")?.is_empty());
    let bytes = std::fs::read(dir.path().join(&keys[0]))?;
    let n = u32::from_le_bytes(bytes[96..100].try_into()?) as usize;
    let catalog = crate::catalog::CatalogView::parse(crate::catalog::unpack(
        bytes[100..100 + n].to_vec().into(),
    )?)?;
    assert!(catalog.segment_count() >= 2);
    let peer = tombstones(&dir)?;
    let snapshot = peer.snapshot()?;
    let join = "GRAPH <urn:bulk> { ?node <urn:before> 1 ; <urn:after> 2 }";
    let end = "GRAPH <urn:bulk> { <urn:s599> <urn:p> ?v }";
    assert!(ask(&peer, None, join)?);
    assert!(ask(&peer, None, end)?);
    write(
        &peer,
        "delete",
        "DELETE WHERE { GRAPH <urn:bulk> { <urn:s599> <urn:p> ?v } }",
    )?;
    assert!(!ask(&peer, None, end)?);
    assert_eq!(peer.compact_inserts()?, 1);
    let after = tombstones(&dir)?;
    assert!(ask(&after, None, join)?);
    assert!(ask(&after, Some(snapshot), end)?);
    assert!(!ask(&after, None, end)?);
    assert!(ask(
        &after,
        None,
        "GRAPH <urn:bulk> { <urn:s1> <urn:p> ?v }"
    )?);
    Ok(())
}

#[test]
fn streamed_multi_graph_writes_keep_their_exact_scope() -> Result<()> {
    use crate::tx::{ParsedUpload, PreparedUpload};
    let text = b"INSERT DATA { <urn:s> <urn:p> 1 . GRAPH <urn:a> { <urn:s> <urn:p> 2 } }";
    let ParsedUpload::Insert(upload) = PreparedUpload::sparql(text.as_slice(), None)? else {
        anyhow::bail!("expected a streamed insert")
    };
    let request = GroupUpdate::Upload {
        id: "pair",
        data: &upload,
    };
    assert_eq!(
        route(request)?.unwrap().exact_names().unwrap(),
        [graph(""), graph("urn:a")].into_iter().collect()
    );
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    db.update(
        "unrelated",
        "INSERT DATA { GRAPH <urn:b> { <urn:s> <urn:p> 3 } }",
    )?;
    let result = db.update_recorded(request, 1)?;
    assert!(db.update_recorded(request, 1)?.replayed);
    assert_eq!(db.diff(1, Some(result.version))?.added.len(), 2);
    assert_eq!(db.read(None)?.query("ASK { <urn:s> <urn:p> 1 GRAPH <urn:a> { <urn:s> <urn:p> 2 } GRAPH <urn:b> { <urn:s> <urn:p> 3 } }")?,Answer::Ask(true));

    // Stop retaining names once the selection budget is exceeded. The
    // fallback must never accidentally treat a later graph as the only one.
    let wide = (0..66)
        .map(|i| format!("<urn:s> <urn:p> <urn:o> <urn:g{i}> .\n"))
        .collect::<String>();
    let nq = PreparedUpload::nquads(wide.as_bytes(), None)?;
    assert!(
        route(GroupUpdate::Upload {
            id: "bulk",
            data: &nq
        })?
        .is_none()
    );
    Ok(())
}

const REPLACE_STAGE: &str = "DROP SILENT GRAPH <urn:stage>; INSERT DATA { GRAPH <urn:stage> { <urn:fresh> <urn:p> 3 } }; MOVE GRAPH <urn:stage> TO GRAPH <urn:b>";
const SHARED_DOC: &str =
    "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } GRAPH <urn:b> { <urn:y> <urn:q> 2 } }";

fn experimental(dir: &TempDir, bits: u8) -> Result<GraphDatabase> {
    let db = Database::local(dir.path())?;
    let db = if bits & 16 != 0 {
        db.into_routed_inserts(None)?
    } else if bits & 1 != 0 {
        db.into_shared_inserts(None)?
    } else {
        db.into_graph_store()?
    };
    Ok(db
        .with_fast_delta_discovery(true)
        .with_delta_write_cache(true)
        .with_direct_move(bits & 2 != 0)
        .with_parallel_publish(bits & 4 != 0)
        .with_deferred_fold(bits & 8 != 0))
}

#[test]
fn wide_variants_keep_receipts_masks_and_restore() -> Result<()> {
    for bits in 0..16 {
        let dir = tempdir()?;
        let db = experimental(&dir, bits)?;
        write(&db, "init", A)?;
        let first = write(&db, "pair", SHARED_DOC)?;
        assert!(ask(&db, None, BOTH)?, "{bits}");
        assert_eq!(first.version >> 63, u64::from(bits & 1 != 0));
        let saved = db.checkpoint()?;
        write(&db, "erase", REMOVE_X)?;
        assert!(!ask(&db, None, HAS_X)?);
        assert!(ask(&db, None, "GRAPH <urn:b> { <urn:y> <urn:q> 2 }")?);
        write(&db, "replace", REPLACE_STAGE)?;
        assert!(ask(&db, None, "GRAPH <urn:b> { <urn:fresh> <urn:p> 3 }")?);
        assert!(!ask(&db, None, "GRAPH <urn:stage> { ?s ?p ?o }")?);
        assert!(!ask(&db, None, "GRAPH <urn:b> { <urn:y> <urn:q> 2 }")?);
        assert!(write(&db, "replace", REPLACE_STAGE)?.replayed);
        assert!(write(&db, "pair", SHARED_DOC)?.replayed);
        assert!(!ask(&db, None, HAS_X)?);
        drop(db);
        let db = GraphDatabase::local(dir.path())?;
        assert!(!ask(&db, None, HAS_X)?);
        assert_eq!(
            db.read(Some(saved))?.query(&format!("ASK {{ {BOTH} }}"))?,
            Answer::Ask(true)
        );
        db.restore("rewind", saved, None)?;
        assert!(ask(&db, None, BOTH)?);
        db.compact_inserts()?;
        assert!(ask(&db, None, BOTH)?);
        db.gc(1)?;
        assert!(ask(&db, None, BOTH)?);
    }
    Ok(())
}

#[test]
fn shared_receipt_is_one_object_and_subgraphs_advance_independently() -> Result<()> {
    let dir = tempdir()?;
    let db = experimental(&dir, 15)?;
    let gate = Gate::read(&db.db)?.0;
    let doc = "INSERT DATA { _:t <urn:p> 1 . GRAPH <urn:a> { _:t <urn:q> 2 } GRAPH <urn:b> { <urn:z> <urn:p> 3 } }";
    let original = write(&db, "shared", doc)?;
    assert!(Gate::read(&db.db)?.0 == gate);
    assert_eq!(db.db.list(delta::PREFIX)?.len(), 1);
    assert_eq!(db.current()?.shared.len(), 3);
    assert!(write(&db, "shared", SHARED_DOC).is_err());
    let query = "?t <urn:p> 1 . GRAPH <urn:a> { ?t <urn:q> 2 }";
    assert!(ask(&db, None, query)?);
    let old = db.snapshot()?;
    write(&db, "drop-b", "DROP GRAPH <urn:b>")?;
    assert!(ask(&db, None, query)?);
    assert!(!ask(&db, None, "GRAPH <urn:b> { ?s ?p ?o }")?);
    write(&db, "put-a", EDIT_A)?;
    assert!(ask(&db, None, query)?);
    assert!(ask(&db, None, HAS_X)?);
    let fresh = GraphDatabase::local(dir.path())?;
    assert_eq!(original.version, write(&fresh, "shared", doc)?.version);
    assert!(ask(&fresh, None, query)?);
    assert!(ask(&fresh, Some(old), "GRAPH <urn:b> { ?s ?p ?o }")?);
    fresh.compact_inserts()?;
    assert!(ask(&fresh, None, query)?);
    Ok(())
}

#[test]
fn moved_graph_keeps_physical_dictionary_occurrences_and_history() -> Result<()> {
    let dir = tempdir()?;
    let db = experimental(&dir, 15)?;
    write(
        &db,
        "source",
        "INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1, 2 . <urn:y> <urn:q> \"hello\"@en } }",
    )?;
    db.compact_inserts()?;
    write(&db, "mask", REMOVE_X)?;
    write(&db, "dest", B)?;
    let old = db.snapshot()?;
    let get = |db: &GraphDatabase, name: &str| -> Result<_> {
        let (m, _, _) = db.assemble(&db.current()?, Selection::one(name).as_ref(), false)?;
        Ok(m.parts[0].clone())
    };
    let before = get(&db, "urn:a")?;
    write(&db, "move", "MOVE GRAPH <urn:a> TO GRAPH <urn:b>")?;
    let after = get(&db, "urn:b")?;
    assert!(before.blob == after.blob);
    assert_eq!(after.origin.as_ref().unwrap().graph.as_ref(), "urn:a");
    assert!(ask(
        &db,
        None,
        "GRAPH <urn:b> { <urn:x> <urn:p> 2 . <urn:y> <urn:q> \"hello\"@en }"
    )?);
    assert!(!ask(&db, None, "GRAPH <urn:b> { <urn:x> <urn:p> 1 }")?);
    assert!(!ask(&db, None, "GRAPH <urn:a> { ?s ?p ?o }")?);
    assert!(ask(&db, Some(old), "GRAPH <urn:a> { <urn:x> <urn:p> 2 }")?);
    write(&db, "back", "MOVE <urn:b> TO <urn:a>")?;
    let back = get(&db, "urn:a")?;
    assert!(before.blob == back.blob);
    assert_ne!(
        after.origin.unwrap().occurrence,
        back.origin.unwrap().occurrence
    );
    write(&db, "return", "MOVE <urn:a> TO <urn:b>")?;
    let db = GraphDatabase::local(dir.path())?;
    let q = "GRAPH <urn:b> { <urn:x> <urn:p> 2 }";
    assert!(ask(&db, None, q)?);
    write(
        &db,
        "mask-later",
        "DELETE DATA { GRAPH <urn:b> { <urn:x> <urn:p> 2 } }",
    )?;
    assert!(!ask(&db, None, q)?);
    assert!(ask(
        &db,
        None,
        "GRAPH <urn:b> { <urn:y> <urn:q> \"hello\"@en }"
    )?);
    Ok(())
}

#[test]
fn narrowed_move_and_missing_source_use_standard_update_semantics() -> Result<()> {
    for bits in [0, 15] {
        let dir = tempdir()?;
        let db = experimental(&dir, bits)?;
        write(&db, "before", B)?;
        write(
            &db,
            "copy",
            "DROP SILENT GRAPH <urn:a>; INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1, 2 } }; DROP SILENT GRAPH <urn:b>; INSERT { GRAPH <urn:b> { ?s ?p ?o } } WHERE { GRAPH <urn:a> { ?s ?p ?o FILTER (?o=1) } }; DROP GRAPH <urn:a>",
        )?;
        assert!(ask(&db, None, "GRAPH <urn:b> { <urn:x> <urn:p> 1 }")?);
        assert!(!ask(&db, None, "GRAPH <urn:b> { <urn:x> <urn:p> 2 }")?);
        assert!(write(&db, "failed-move", "MOVE <urn:missing> TO <urn:b>").is_err());
        assert!(ask(&db, None, "GRAPH <urn:b> { <urn:x> <urn:p> 1 }")?);
    }
    Ok(())
}

#[test]
fn deferred_append_keeps_receipts_until_explicit_fold() -> Result<()> {
    let dir = tempdir()?;
    let db = experimental(&dir, 8)?;
    write(&db, "one", A)?;
    write(&db, "more", SHARED_DOC)?;
    assert_eq!(
        db.current()?.inserts.values().filter(|live| **live).count(),
        1
    );
    write(&db, "mask", REMOVE_X)?;
    assert!(!ask(&db, None, HAS_X)?);
    assert_eq!(db.compact_inserts()?, 1);
    assert!(!ask(&db, None, HAS_X)?);
    assert_eq!(db.compact_inserts()?, 0);
    Ok(())
}

#[test]
fn shared_receipt_deals_with_racing_writers_and_spilled_groups() -> Result<()> {
    let dir = tempdir()?;
    let writers = (0..4)
        .map(|_| experimental(&dir, 15))
        .collect::<Result<Vec<_>>>()?;
    let barrier = std::sync::Barrier::new(writers.len());
    std::thread::scope(|s| -> Result<()> {
        let handles = writers
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let barrier = &barrier;
                s.spawn(move || -> Result<bool> {
                    barrier.wait();
                    let c = write(w, "same", SHARED_DOC)?;
                    for n in 0..4 {
                        write(w, &format!("item-{i}-{n}"), SHARED_DOC)?;
                        let snapshot = w.current()?;
                        for k in &snapshot.shared {
                            let other = if k.0 == graph("urn:a") {
                                graph("urn:b")
                            } else {
                                graph("urn:a")
                            };
                            assert!(snapshot.shared.contains(&delta::Key(other, k.1)));
                        }
                    }
                    Ok(c.replayed)
                })
            })
            .collect::<Vec<_>>();
        let mut replays = 0;
        for h in handles {
            replays += usize::from(h.join().unwrap()?);
        }
        assert_eq!(replays, 3);
        Ok(())
    })?;
    let mut db = experimental(&dir, 15)?;
    assert_eq!(db.db.list(delta::PREFIX)?.len(), 17);
    assert!(ask(&db, None, BOTH)?);
    db.insert_chunk_bytes = 1024;
    let mut text = String::from("INSERT DATA {");
    for g in ["urn:a", "urn:b"] {
        text.push_str(&format!("GRAPH <{g}> {{"));
        for n in 0..2048 {
            text.push_str(&format!("<urn:s{n}> <urn:p> {n} ."));
        }
        text.push('}');
    }
    text.push('}');
    write(&db, "spill", &text)?;
    let fresh = GraphDatabase::local(dir.path())?;
    assert_eq!(fresh.db.list(delta::PREFIX)?.len(), 18);
    assert!(ask(
        &fresh,
        None,
        "GRAPH <urn:a> { <urn:s2047> <urn:p> 2047 } GRAPH <urn:b> { <urn:s2047> <urn:p> 2047 }"
    )?);
    Ok(())
}

#[test]
fn reverse_index_tracks_peer_inserts_resets_and_older_cuts() -> Result<()> {
    check_tracks_peer_inserts_resets_and_older_cuts(false)
}

#[test]
fn routed_tracks_peer_inserts_resets_and_older_cuts() -> Result<()> {
    check_tracks_peer_inserts_resets_and_older_cuts(true)
}

fn check_tracks_peer_inserts_resets_and_older_cuts(persistent: bool) -> Result<()> {
    let dir = tempdir()?;
    let a = experimental(&dir, if persistent { 31 } else { 15 })?.with_reverse_index(!persistent);
    let b = experimental(&dir, if persistent { 31 } else { 15 })?;
    let check = |db: &GraphDatabase| -> Result<()> {
        let gate = db.refresh()?;
        let all = b.list(gate, None)?;
        for name in ["urn:a", "urn:b", "urn:other", ""] {
            let g = graph(name);
            assert_eq!(
                db.list(gate, Some(g))?,
                GraphDatabase::graph_base(&all, g, true)
            );
        }
        Ok(())
    };
    check(&a)?;
    write(
        &b,
        "other",
        "INSERT DATA { GRAPH <urn:other> { <urn:p> <urn:q> 5 } <urn:def> <urn:p> 1 }",
    )?;
    check(&a)?;
    assert!(!ask(&a, None, HAS_X)?);
    write(&b, "both", SHARED_DOC)?;
    check(&a)?;
    assert!(ask(&a, None, HAS_X)?);
    let old = a.snapshot()?;
    let pinned = a.prepare_query(None, &format!("ASK {{ {HAS_X} }}"), false)?;
    let first = a.checkpoint()?;
    write(&a, "mask", REMOVE_X)?;
    assert!(!ask(&a, None, HAS_X)?);
    assert_eq!(pinned.execute()?, Answer::Ask(true));
    check(&a)?;
    write(&a, "gone", "DROP GRAPH <urn:b>")?;
    check(&a)?;
    assert!(!ask(&a, None, "GRAPH <urn:b> { ?s ?p ?o }")?);
    assert!(ask(&a, Some(old), BOTH)?);
    write(&b, "pair2", SHARED_DOC)?;
    assert!(ask(&a, None, HAS_X)?);
    assert!(ask(&a, None, BOTH)?);
    check(&a)?;
    write(&a, "move", REPLACE_STAGE)?;
    check(&a)?;
    a.restore("reverse-restore", first, None)?;
    check(&a)?;
    assert!(ask(&a, None, BOTH)?);
    write(
        &b,
        "post",
        "INSERT DATA { <urn:def2> <urn:p> 2 . GRAPH <urn:a> { <urn:added> <urn:p> 3 } }",
    )?;
    let fresh = GraphDatabase::local(dir.path())?.with_reverse_index(!persistent);
    check(&fresh)?;
    assert!(ask(&fresh, None, "<urn:def2> <urn:p> 2")?);
    assert!(ask(
        &fresh,
        None,
        "GRAPH <urn:a> { <urn:added> <urn:p> 3 }"
    )?);
    assert!(!ask(
        &fresh,
        Some(old),
        "GRAPH <urn:a> { <urn:added> <urn:p> 3 }"
    )?);
    fresh.compact_inserts()?;
    fresh.gc(1)?;
    check(&fresh)?;
    assert!(ask(&fresh, None, BOTH)?);
    Ok(())
}

#[test]
fn reverse_index_and_ordinary_peers_race_on_shared_receipts() -> Result<()> {
    check_and_ordinary_peers_race_on_shared_receipts(false)
}

#[test]
fn routed_and_ordinary_peers_race_on_shared_receipts() -> Result<()> {
    check_and_ordinary_peers_race_on_shared_receipts(true)
}

fn check_and_ordinary_peers_race_on_shared_receipts(persistent: bool) -> Result<()> {
    let dir = tempdir()?;
    let reader =
        experimental(&dir, if persistent { 31 } else { 15 })?.with_reverse_index(!persistent);
    let writer = experimental(&dir, if persistent { 31 } else { 15 })?;
    let sync = std::sync::Barrier::new(2);
    std::thread::scope(|s| -> Result<()> {
        let peer = s.spawn(|| -> Result<()> {
            sync.wait();
            for i in 0..24 {
                write(&writer, &format!("pair-{i}"), SHARED_DOC)?;
                write(&writer, &format!("item-{i}"), A)?;
            }
            Ok(())
        });
        sync.wait();
        for _ in 0..32 {
            match reader.current_for(Selection::one("urn:a").as_ref()) {
                Ok(c) => {
                    let n = c.shared.len();
                    let singles = c.inserts.len() - n;
                    // Writers alternate SHARED then local. Neither kind
                    // may come from a later observation than the other.
                    assert!(n == singles || n == singles + 1);
                    assert!(c.inserts.keys().all(|k| k.0 == graph("urn:a")));
                }
                Err(e) if e.is::<Conflict>() => (),
                Err(e) => return Err(e),
            }
        }
        peer.join().unwrap()
    })?;
    let c = reader.current_for(Selection::one("urn:a").as_ref())?;
    assert_eq!((c.shared.len(), c.inserts.len()), (24, 48));
    Ok(())
}

#[test]
fn routed_reservation_is_not_a_commit_and_never_grants_the_wrong_owner() -> Result<()> {
    let dir = tempdir()?;
    let writer = experimental(&dir, 31)?;
    let reader = GraphDatabase::local(dir.path())?;
    assert!(reader.routes.is_some());
    assert!(
        Database::local(dir.path())?
            .into_shared_inserts(None)
            .is_err()
    );
    let g = graph("urn:a");
    let other = graph("urn:other");
    let route = writer.routes.as_ref().unwrap();
    let id = Sha256::new()
        .chain_update(b"shared-insert\0")
        .chain_update("pair")
        .finalize()
        .into();
    // A stopped writer installed the first of two routes, but not the object.
    route.reserve(&writer, g, routes::Event::Shared(id))?;
    let scoped = |name: &str| reader.current_for(Selection::one(name).as_ref());
    assert!(scoped("urn:a")?.inserts.is_empty());
    assert!(reader.current()?.inserts.is_empty());
    let early = reader.snapshot()?;
    write(&writer, "pair", SHARED_DOC)?;
    assert!(ask(&reader, None, HAS_X)?);
    assert!(!ask(&reader, Some(early), HAS_X)?);
    assert!(write(&writer, "pair", SHARED_DOC)?.replayed);
    let wrong = SHARED_DOC.replace("urn:a", "urn:other");
    assert!(write(&writer, "pair", &wrong).is_err());
    assert!(scoped("urn:other")?.inserts.is_empty());
    assert!(
        !reader
            .current()?
            .inserts
            .contains_key(&delta::Key(other, id))
    );
    // Unpublished tombstones and slots must not shadow the committed pair.
    route.reserve(&writer, g, routes::Event::Remove(graph("later")))?;
    route.reserve(
        &writer,
        g,
        routes::Event::Tip(Slot {
            epoch: writer.refresh()?.epoch,
            ordinal: 1,
        }),
    )?;
    assert!(ask(&reader, None, HAS_X)?);
    write(&writer, "later", REMOVE_X)?;
    assert!(!ask(&reader, None, HAS_X)?);
    write(&writer, "replace", A)?;
    assert!(ask(&reader, None, HAS_X)?);
    let before = reader.database().io().lists;
    assert!(ask(&reader, None, HAS_X)?);
    assert_eq!(reader.database().io().lists, before);
    Ok(())
}

#[test]
fn routed_stale_writers_preserve_every_insert_across_a_page_boundary() -> Result<()> {
    let dir = tempdir()?;
    let db = experimental(&dir, 31)?;
    let writers = (0..4)
        .map(|_| GraphDatabase::local(dir.path()))
        .collect::<Result<Vec<_>>>()?;
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|s| -> Result<()> {
        let threads = writers
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let start = &start;
                s.spawn(move || -> Result<()> {
                    start.wait();
                    for n in 0..66 {
                        write(w, &format!("row-{i}-{n}"), A)
                            .with_context(|| format!("writer {i}, row {n}"))?;
                    }
                    Ok(())
                })
            })
            .collect::<Vec<_>>();
        for th in threads {
            th.join().unwrap()?;
        }
        Ok(())
    })?;
    let scope = Selection::one("urn:a");
    let complete = db.current()?;
    assert_eq!(complete.inserts.len(), 264);
    assert_eq!(db.current_for(scope.as_ref())?, complete);
    // A hot retry of an earlier page cannot reapply data, even after a clear.
    write(&db, "clear", "CLEAR GRAPH <urn:a>")?;
    assert!(write(&db, "row-0-0", A)?.replayed);
    let cold = GraphDatabase::local(dir.path())?;
    assert!(!ask(&cold, None, HAS_X)?);
    assert_eq!(cold.current_for(scope.as_ref())?, cold.current()?);
    Ok(())
}

#[test]
fn routed_partial_page_corruption_is_an_error() -> Result<()> {
    let dir = tempdir()?;
    let db = experimental(&dir, 31)?;
    write(&db, "first", A)?;
    let path = std::fs::read_dir(dir.path())?
        .flatten()
        .find(|p| is_route(&p.file_name().to_string_lossy()))
        .unwrap()
        .path();
    let mut b = std::fs::read(&path)?;
    b[10] ^= 1;
    std::fs::write(path, b)?;
    let cold = GraphDatabase::local(dir.path())?;
    assert!(ask(&cold, None, HAS_X).is_err());
    Ok(())
}

#[test]
fn stranded_renewable_fence_is_released_once_without_publishing_private_work() -> Result<()> {
    let dir = tempdir()?;
    let a = GraphDatabase::local(dir.path())?;
    let b = GraphDatabase::local(dir.path())?;
    write(&a, "keep", A)?;
    write(&a, "before", B)?;
    let (gate, tag) = Gate::read(&a.db)?;
    let locked = Gate {
        lock: rand::random(),
        renewable: true,
        ..gate
    };
    assert_eq!(locked.bytes().len(), 88);
    assert!(a.db.put_head(locked.bytes(), Some(&tag))?.written);
    let (_, stale) = Gate::read_raw(&a.db)?;
    let req = GroupUpdate::Sparql {
        id: "lost",
        text: MOVE,
    };
    let (_, base) = a.stage_wide(a.frozen_cut(gate, None)?, req, route(req)?.as_ref())?;
    let (one, two) = rayon::join(
        || b.current(),
        || GraphDatabase::local(dir.path())?.current(),
    );
    assert_eq!(one?, two?);
    assert!(
        !a.db
            .put_head(Gate::new(base.unwrap(), gate.mode).bytes(), Some(&stale))?
            .written
    );
    assert!(ask(&b, None, BOTH)?);
    assert!(!ask(&b, None, MOVED)?);
    assert!(!write(&b, "lost", MOVE)?.replayed);
    assert!(ask(&a, None, MOVED)?);
    assert!(write(&a, "lost", MOVE)?.replayed);
    Ok(())
}

#[test]
fn slow_coordinator_renews_and_finishes_under_the_latest_validator() -> Result<()> {
    let dir = tempdir()?;
    let a = GraphDatabase::local(dir.path())?;
    let b = GraphDatabase::local(dir.path())?;
    let original = Gate::read_raw(&a.db)?.0;
    a.barrier(|_| {
        let (locked, stale) = Gate::read_raw(&a.db)?;
        assert!(locked.renewable);
        let (pulse, _) = Gate::read(&b.db)?;
        assert!(pulse.renewable && pulse.lock != locked.lock);
        assert!(!b.db.put_head(original.bytes(), Some(&stale))?.written);
        Ok(((), None))
    })?;
    assert!(Gate::read(&a.db)?.0 == original);
    Ok(())
}

#[test]
fn grouped_edits_keep_per_request_receipts_read_order_and_replay() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    let a = "DELETE WHERE { GRAPH <urn:a> { <urn:x> ?p ?o } }; INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 10 } }";
    let b = "INSERT { GRAPH <urn:a> { <urn:y> <urn:copied> ?o } } WHERE { GRAPH <urn:a> { <urn:x> <urn:p> ?o } }";
    let requests = [
        GroupUpdate::Sparql { id: "one", text: a },
        GroupUpdate::Sparql {
            id: "parallel",
            text: EDIT_B,
        },
        GroupUpdate::Sparql { id: "two", text: b },
    ];
    let results = db
        .grouped(&requests, 2)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].version, results[2].version);
    assert_eq!(db.current()?[&graph("urn:a")].ordinal, 1);
    assert!(ask(
        &db,
        None,
        "GRAPH <urn:a> { <urn:y> <urn:copied> 10 } GRAPH <urn:b> { ?s ?p ?o }"
    )?);
    let peer = GraphDatabase::local(dir.path())?;
    for result in peer.grouped(&requests, 2) {
        assert!(result?.replayed);
    }
    assert!(write(&peer, "two", a).is_err());
    assert!(write(&peer, "one", a)?.replayed);
    Ok(())
}

#[test]
fn grouped_streamed_multi_graph_inserts_keep_masks_and_independent_keys() -> Result<()> {
    use crate::tx::{ParsedUpload, PreparedUpload};
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    write(&db, "seed", EDIT_A)?;
    let snapshot = db.snapshot()?;
    let a =
        "INSERT DATA { GRAPH <urn:a> { <urn:y> <urn:n> 1 } GRAPH <urn:b> { _:same <urn:n> 1 } }";
    let b =
        "INSERT DATA { GRAPH <urn:a> { <urn:z> <urn:n> 2 } GRAPH <urn:b> { _:same <urn:n> 2 } }";
    let ParsedUpload::Insert(x) = PreparedUpload::sparql(a.as_bytes(), None)? else {
        panic!()
    };
    let ParsedUpload::Insert(y) = PreparedUpload::sparql(b.as_bytes(), Some(b.len() as u64))?
    else {
        panic!()
    };
    let group = [
        GroupUpdate::Upload { id: "x", data: &x },
        GroupUpdate::Upload { id: "y", data: &y },
    ];
    let results = db
        .grouped(&group, 2)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(results[0].version, results[1].version);
    assert_eq!(db.tip(RECEIPTS, db.current()?[&RECEIPTS])?.version, 1);
    let both = "GRAPH <urn:a> { <urn:y> <urn:n> 1 . <urn:z> <urn:n> 2 } GRAPH <urn:b> { ?a <urn:n> 1 . ?b <urn:n> 2 FILTER(?a != ?b) }";
    assert!(ask(&db, None, both)?);
    assert!(!ask(&db, Some(snapshot), both)?);
    write(
        &db,
        "delete",
        "DELETE DATA { GRAPH <urn:a> { <urn:z> <urn:n> 2 } }",
    )?;
    let peer = GraphDatabase::local(dir.path())?;
    assert!(write(&peer, "y", b)?.replayed);
    assert!(write(&peer, "x", a)?.replayed);
    assert!(write(&peer, "y", a).is_err());
    assert!(!ask(&peer, None, both)?);
    Ok(())
}

#[test]
fn grouped_errors_retries_and_unknown_scopes_are_isolated() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    let reqs = [
        GroupUpdate::Sparql {
            id: "a",
            text: EDIT_A,
        },
        GroupUpdate::Sparql {
            id: "b",
            text: "CREATE GRAPH <urn:a>",
        },
        GroupUpdate::Sparql {
            id: "a",
            text: EDIT_A,
        },
        GroupUpdate::Sparql {
            id: "bad",
            text: "INVALID",
        },
        GroupUpdate::Sparql {
            id: "clear",
            text: "CLEAR ALL",
        },
        GroupUpdate::Sparql {
            id: "after",
            text: EDIT_B,
        },
    ];
    let mut out = db.grouped(&reqs, 2).into_iter();
    assert!(!out.next().unwrap()?.replayed);
    assert!(out.next().unwrap().is_err());
    assert!(out.next().unwrap()?.replayed);
    assert!(out.next().unwrap().is_err());
    out.next().unwrap()?;
    out.next().unwrap()?;
    assert!(out.next().is_none());
    assert!(!ask(&db, None, "GRAPH <urn:a> { ?s ?p ?o }")?);
    assert!(ask(&db, None, "GRAPH <urn:b> { ?s ?p ?o }")?);
    Ok(())
}

#[test]
fn grouped_counters_preserve_dependent_updates_and_each_retry() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    write(&db, "base", A)?;
    let edit = "DELETE { GRAPH <urn:a> { <urn:x> <urn:p> ?n } } INSERT { GRAPH <urn:a> { <urn:x> <urn:p> ?m } } WHERE { GRAPH <urn:a> { <urn:x> <urn:p> ?n } BIND(?n + 1 AS ?m) }";
    let ids = (0..8).map(|i| format!("inc-{i}")).collect::<Vec<_>>();
    let reqs = ids
        .iter()
        .map(|id| GroupUpdate::Sparql { id, text: edit })
        .collect::<Vec<_>>();
    for result in db.grouped(&reqs, 4) {
        assert!(!result?.replayed);
    }
    let peer = GraphDatabase::local(dir.path())?;
    for id in ids.iter().rev() {
        assert!(write(&peer, id, edit)?.replayed);
    }
    assert!(ask(&peer, None, "GRAPH <urn:a> { <urn:x> <urn:p> 9 }")?);
    assert!(!ask(
        &peer,
        None,
        "GRAPH <urn:a> { <urn:x> <urn:p> ?n FILTER(?n != 9) }"
    )?);
    Ok(())
}

#[test]
fn malformed_fences_never_enable_automatic_recovery() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    let (open, tag) = Gate::read_raw(&db.db)?;
    let invalid = Gate {
        renewable: true,
        ..open
    };
    assert!(db.db.put_head(invalid.bytes(), Some(&tag))?.written);
    assert!(Gate::read(&db.db).is_err());
    assert_eq!(std::fs::read(dir.path().join(HEAD))?, invalid.bytes());
    Ok(())
}

#[test]
fn publisher_keys_include_read_dependencies_and_streamed_graphs() -> Result<()> {
    use crate::tx::{ParsedUpload, PreparedUpload};
    let key = |text: &str| GroupUpdate::Sparql { id: "id", text }.publication_graph();
    assert_eq!(key(EDIT_A), Some(graph("urn:a")));
    assert_eq!(key(B), Some(graph("urn:b")));
    assert_eq!(key("CLEAR DEFAULT"), Some(graph("")));
    assert_eq!(key(MOVE), None);
    assert_eq!(
        key("INSERT { GRAPH <urn:a> { ?s <urn:x> ?o } } WHERE { GRAPH <urn:b> { ?s ?p ?o } }"),
        None
    );
    assert_eq!(key("DELETE WHERE { GRAPH ?g { ?s ?p ?o } }"), None);
    assert_eq!(key("CLEAR ALL"), None);
    assert_eq!(key("INVALID"), None);
    let ParsedUpload::Insert(upload) = PreparedUpload::sparql(A.as_bytes(), None)? else {
        panic!()
    };
    let streamed =
        |data: &PreparedUpload| GroupUpdate::Upload { id: "stream", data }.publication_graph();
    assert_eq!(streamed(&upload), key(EDIT_A));
    let quad = b"<urn:a> <urn:p> <urn:v> <urn:g> .\n";
    assert_eq!(
        streamed(&PreparedUpload::nquads(&quad[..], None)?),
        Some(graph("urn:g"))
    );
    let multiple = b"<urn:a> <urn:p> <urn:v> <urn:g> .\n<urn:a> <urn:p> <urn:v> .\n";
    assert_eq!(
        streamed(&PreparedUpload::nquads(&multiple[..], None)?),
        None
    );
    Ok(())
}

#[test]
fn online_gc_reclaims_after_oldest_reader_without_stopping_new_work() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    assert!(db.reclaim_online().is_err());
    let db = db.enable_online_gc()?;
    let peer = GraphDatabase::local(dir.path())?;
    write(&db, "before", EDIT_A)?;
    let prior = peer.prepare_query(None, "ASK { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }", false)?;
    let old = db.current()?.tips[&graph("urn:a")];
    let key = dir.path().join(db.slot_key(graph("urn:a"), old));
    drop(peer);
    write(&db, "clear", "CLEAR GRAPH <urn:a>")?;
    assert_eq!(db.db.list(epoch::PREFIX)?.len(), 2);
    std::thread::scope(|scope| -> Result<()> {
        let job = scope.spawn(|| db.reclaim_online());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Gate::read_raw(&db.db)?.0.generation < 2 {
            ensure!(std::time::Instant::now() < deadline, "rotation stalled");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!job.is_finished());
        assert!(key.is_file());
        write(&db, "during", EDIT_B)?;
        assert!(ask(&db, None, "GRAPH <urn:b> { ?s ?p ?o }")?);
        assert_eq!(prior.execute()?, Answer::Ask(true));
        drop(prior);
        assert!(job.join().unwrap()? > 0);
        Ok(())
    })?;
    assert!(!key.exists());
    drop(db);
    let fresh = GraphDatabase::local(dir.path())?;
    assert!(fresh.online_gc_enabled());
    assert!(ask(&fresh, None, "GRAPH <urn:b> { ?s ?p ?o }")?);
    assert!(!ask(&fresh, None, "GRAPH <urn:a> { ?s ?p ?o }")?);
    assert!(write(&fresh, "before", EDIT_A)?.replayed);
    Ok(())
}

#[test]
fn online_gc_keeps_history_restore_masks_and_unpublished_objects() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?.enable_online_gc()?;
    write(&db, "a", A)?;
    let old = db.checkpoint()?;
    let handle = db.snapshot()?;
    db.compact_inserts()?;
    write(
        &db,
        "remove",
        "DELETE DATA { GRAPH <urn:a> { <urn:x> <urn:p> 1 } }",
    )?;
    db.checkpoint()?;
    let staged = super::super::backend::unique("tx-data-");
    let ticket = db.ticket()?;
    db.db
        .put(&staged, bytes::Bytes::from_static(b"abandoned"), None)?;
    std::thread::scope(|s| -> Result<()> {
        let gc = s.spawn(|| db.reclaim_online());
        for _ in 0..250 {
            if Gate::read_raw(&db.db)?.0.generation == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(Gate::read_raw(&db.db)?.0.generation, 2);
        assert!(!gc.is_finished());
        assert!(dir.path().join(&staged).exists());
        let late = super::super::backend::unique("tx-pack-");
        db.db
            .put(&late, bytes::Bytes::from_static(b"future"), None)?;
        drop(ticket);
        gc.join().unwrap()?;
        assert!(!dir.path().join(staged).exists());
        assert!(dir.path().join(late).exists());
        Ok(())
    })?;
    let pat = "GRAPH <urn:a> { <urn:x> <urn:p> 1 }";
    assert!(!ask(&db, None, pat)?);
    assert!(ask(&db, Some(handle), pat)?);
    db.restore("reset", old, None)?;
    db.gc(1)?;
    db.reclaim_online()?;
    assert!(ask(&db, None, pat)?);
    assert!(ask(&db, Some(handle), pat)?);
    assert!(db.read(Some(old)).is_err());
    Ok(())
}

#[test]
fn online_gc_corrupt_registration_stops_deletion_and_expiry_fences_io() -> Result<()> {
    let dir = tempdir()?;
    let db = GraphDatabase::local(dir.path())?.enable_online_gc()?;
    let key = super::super::backend::unique("tx-version-");
    db.db
        .put(&key, bytes::Bytes::from_static(b"orphan"), None)?;
    let broken = super::super::backend::unique(epoch::PREFIX);
    db.db
        .put(&broken, bytes::Bytes::from_static(b"bad lease"), None)?;
    assert!(db.reclaim_online().is_err());
    assert!(dir.path().join(&key).exists());
    db.db.remove(&broken)?;
    db.db
        .lease_clock
        .get()
        .unwrap()
        .lock()
        .unwrap()
        .simulate_suspend();
    assert!(db.read(None).is_err());
    assert!(write(&db, "dead", A).is_err());
    assert!(db.db.physical_range(&key, 0, 1, 6, false).is_err());
    assert!(db.reclaim_online().is_err());
    Ok(())
}

#[test]
fn online_gc_revalidates_prepared_slots_and_new_receipts() -> Result<()> {
    for split in [false, true] {
        let dir = tempdir()?;
        let open =
            || Database::local(dir.path())?.into_graph_tombstones_with_layout(None, split, false);
        let collector = open()?.enable_online_gc()?;
        let writer = open()?;
        write(&writer, "original", EDIT_A)?;
        let gate = collector.refresh()?;
        let inventory = collector.db.list("tx-")?;
        let hints = collector.rotation_hints(&inventory, gate)?;
        let g = graph("urn:a");
        let old = collector.current()?.tips[&g];
        assert!(hints.observed(g, old).is_some());
        let mut other_epoch = old;
        other_epoch.epoch[0] ^= 1;
        assert!(hints.observed(g, other_epoch).is_none());

        // After inventory, another client consumes a new receipt. Reusing
        // the previous slot's empty ID list would resurrect the cleared row.
        write(&writer, "overlay", A)?;
        write(&writer, "clear", "CLEAR GRAPH <urn:a>")?;
        write(&writer, "new-graph", EDIT_B)?;
        write(
            &writer,
            "new-overlay",
            "INSERT DATA { GRAPH <urn:a> { <urn:v> <urn:p> 3 } }",
        )?;
        let expected = writer.current()?;
        assert!(hints.observed(g, expected.tips[&g]).is_none());
        assert!(expected.inserts.values().any(|live| !live));
        let (actual, _) = collector.rotate_for_gc(&hints)?;
        assert_eq!(actual, expected);
        drop(writer);
        drop(collector);
        let reopened = open()?;
        assert!(!ask(
            &reopened,
            None,
            "GRAPH <urn:a> { <urn:x> <urn:p> 1 }"
        )?);
        assert!(ask(
            &reopened,
            None,
            "GRAPH <urn:a> { <urn:v> <urn:p> 3 } GRAPH <urn:b> { ?s ?p ?o }"
        )?);
    }
    Ok(())
}

#[test]
fn online_gc_corrupt_prefetch_leaves_gate_and_garbage_untouched() -> Result<()> {
    let dir = tempdir()?;
    let writer = GraphDatabase::local(dir.path())?.enable_online_gc()?;
    write(&writer, "first", EDIT_A)?;
    let g = graph("urn:a");
    let slot = writer.current()?.tips[&g];
    let path = dir.path().join(writer.slot_key(g, slot));
    let data = std::fs::read(&path)?;
    let orphan = super::super::backend::unique("tx-version-");
    writer
        .db
        .put(&orphan, bytes::Bytes::from_static(b"orphan"), None)?;
    drop(writer);
    let db = GraphDatabase::local(dir.path())?;
    let before = Gate::read_raw(&db.db)?;
    let mut corrupt = data.clone();
    corrupt[8] ^= 1;
    std::fs::write(&path, corrupt)?;
    let err = db.reclaim_online().unwrap_err();
    assert!(err.to_string().contains("checksum"), "{err}");
    assert!(Gate::read_raw(&db.db)? == before);
    assert!(dir.path().join(&orphan).is_file());
    std::fs::write(&path, data)?;
    assert!(db.reclaim_online()? > 0);
    assert!(!dir.path().join(&orphan).exists());
    assert!(ask(&db, None, "GRAPH <urn:a> { <urn:x> <urn:p> 1 }")?);
    Ok(())
}
