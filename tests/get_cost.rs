use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{Conflict, Database, Maintenance, Options},
};
use std::{collections::BTreeSet, fs};

const ALL: &str = "SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } }";
const FIXED: &str = "SELECT ?s ?o WHERE { GRAPH <urn:g7> { ?s <urn:kind> ?o } }";
const HOT: &str = "SELECT ?v WHERE {GRAPH <urn:g> { <urn:s> <urn:p> ?v }}";
fn sorted(mut a: Answer) -> Answer {
    if let Answer::Select { rows, .. } = &mut a {
        rows.sort()
    }
    a
}
fn seed(db: &Database) -> Result<()> {
    // Separate operations deliberately produce loose inputs for explicit packing.
    let mut s = "INSERT DATA { <urn:s> <urn:p> 1 }; ".to_owned();
    for i in 0..61 {
        s += &format!("INSERT DATA {{ GRAPH <urn:g{i}> {{ <urn:s{i}> <urn:kind> <urn:T> }} }}; ");
    }
    s += "CREATE GRAPH <urn:empty>";
    db.update("seed", &s)?;
    db.update("add", "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 2 } }")?;
    Ok(())
}
#[test]
fn routing_and_cache_keep_graph_scope_and_recheck_head() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    seed(&db)?;
    let mut full = db.snapshot(None)?;
    let ts = full.timestamp_micros.unwrap();
    for q in [
        ALL,
        FIXED,
        HOT,
        "SELECT * WHERE { GRAPH ?g {} }",
        "SELECT * WHERE { GRAPH <urn:empty> {} }",
        "ASK { GRAPH <urn:absent> {} }",
        "ASK { GRAPH <urn:g> { ?s <urn:none> ?o } }",
        "SELECT * WHERE { ?s <urn:p> ?v }",
        "SELECT * WHERE { GRAPH ?g { ?s <urn:p> ?v } }",
        "SELECT * WHERE { ?s <urn:p> ?v OPTIONAL { GRAPH <urn:g> { ?s <urn:p> ?w } } }",
        "SELECT * WHERE { { GRAPH <urn:g7> {?s ?p ?o} } UNION {GRAPH <urn:g> {?s <urn:p> ?o}} }",
        "SELECT * WHERE { ?s <urn:p> ?v FILTER EXISTS {GRAPH <urn:g> {?s ?p ?o}} }",
        "CONSTRUCT { ?s <urn:q> ?o } WHERE {GRAPH <urn:g> {?s <urn:p> ?o}}",
    ] {
        for union in [false, true] {
            full.reader.policy.union = union;
            let before = full.query(q)?;
            let pin = db.prepare_query_at(ts, q, union)?;
            assert_eq!(sorted(pin.execute()?), sorted(before), "{q} union={union}");
        }
    }
    drop(full);
    db.clear_metadata_cache();
    let old = db.prepare_query(None, FIXED, false)?;
    assert_eq!(old.candidate_segments(), 1);
    db.take_io();
    let second = db.clone().prepare_query(None, FIXED, false)?;
    let io = db.take_io();
    assert_eq!(io.reads, 1);
    assert!(io.metadata_hits > 0);
    drop(second);
    Database::local(tmp.path())?.update("drop", "DROP GRAPH <urn:g7>")?;
    let next = db.prepare_query(None, FIXED, false)?;
    assert_eq!(next.version, 3);
    assert_eq!(next.candidate_segments(), 0);
    let Answer::Select { rows, .. } = old.execute()? else {
        panic!()
    };
    assert_eq!(rows.len(), 1);
    assert!(db.gc(1).is_err());
    drop(old);
    drop(next);
    db.gc(1)?;
    assert!(db.prepare_query_at(ts, FIXED, false).is_err());
    assert!(db.prepare_query(Some(2), FIXED, false).is_err());
    Ok(())
}

#[test]
fn mixed_routing_pages_remain_conservative_and_lookup_skips_unrelated_leaves() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let open = |lazy| {
        Database::local_with_options(
            tmp.path(),
            Options {
                lazy,
                cache_bytes: 0,
            },
        )
    };
    let old = open(false)?;
    seed(&old)?;
    let lazy = open(true)?;
    let q = "SELECT * WHERE {GRAPH ?g {?s <urn:noSuchPredicate> ?o}}";
    let expected = old.snapshot(None)?.query(FIXED)?;
    assert_eq!(lazy.prepare_query(None, FIXED, false)?.execute()?, expected);
    assert!(
        lazy.maintain(
            "repack",
            Maintenance {
                small_segments: 0,
                catalog_packs: 2
            }
        )?
        .is_some()
    );
    lazy.update(
        "mark",
        "INSERT DATA { GRAPH <urn:new> { <urn:x> <urn:p> 42 } }",
    )?;
    lazy.take_io();
    let rd = lazy.prepare_query(None, q, false)?;
    assert_eq!(rd.candidate_segments(), 0);
    let selective = lazy.take_io().reads;
    let before = old.prepare_query(None, q, false)?;
    assert_eq!(rd.execute()?, before.execute()?);
    lazy.snapshot(None)?;
    assert!(selective < lazy.take_io().reads);
    assert_eq!(lazy.prepare_query(None, FIXED, false)?.execute()?, expected);
    old.update("plain", "INSERT DATA {GRAPH <urn:g> {<urn:s> <urn:p> 4}}")?;
    assert_eq!(lazy.prepare_query(None, FIXED, false)?.execute()?, expected);
    Ok(())
}

#[test]
fn incremental_compaction_preserves_masks_duplicates_blanks_and_history() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    let data = || {
        fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|k| k.starts_with("tx-data-"))
            .collect::<BTreeSet<_>>()
    };
    db.update("one","INSERT DATA { <urn:s> <urn:p> 0 . GRAPH <urn:g> { _:a <urn:p> 1 . <urn:s> <urn:p> 3 } GRAPH <urn:stable> { _:a <urn:q> \"abc\"@en . <urn:a> <urn:b> 123 } }; CREATE GRAPH <urn:empty>")?;
    db.update(
        "two",
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 3, 4, 5 } }",
    )?;
    db.update("three","DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 3 } GRAPH <urn:stable> { <urn:a> <urn:b> 123 } }")?;
    let before = db.snapshot(None)?;
    let base = data();
    let rdf = Maintenance {
        small_segments: 2,
        catalog_packs: 0,
    };
    let mut stale = db.begin("stale")?;
    assert!(stale.maintain(rdf)?);
    db.update("new", "INSERT DATA {GRAPH <urn:g> {<urn:s> <urn:p> 6}}")?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    let old = data();
    let c = db.maintain("pass", rdf)?.unwrap();
    assert_eq!(c.version, 5);
    assert_eq!(data().difference(&old).count(), 1);
    assert!(db.maintain("pass", rdf)?.unwrap().replayed);
    assert!(db.maintain("noop", rdf)?.is_none());
    let diff = db.diff(4, 5)?;
    assert!(diff.added.is_empty() && diff.removed.is_empty() && diff.dropped_graphs.is_empty());
    let join =
        "ASK { GRAPH <urn:g> { ?s <urn:p> 1 } GRAPH <urn:stable> { ?s <urn:q> \"abc\"@en } }";
    assert_eq!(
        db.prepare_query(None, join, false)?.execute()?,
        Answer::Ask(true)
    );
    assert_eq!(before.query(join)?, Answer::Ask(true));
    let remaining = data();
    let policy = Maintenance {
        catalog_packs: 2,
        small_segments: 0,
    };
    db.take_io();
    assert!(db.maintain("meta", policy)?.is_some());
    let io = db.take_io();
    assert_eq!((io.data_reads, io.data_written_bytes), (0, 0));
    assert_eq!(remaining, data());
    assert!(db.maintain("again", policy)?.is_none());
    assert!(db.maintain("meta", rdf).is_err());
    drop(before);
    db.restore("back", 5)?;
    db.gc(1)?;
    // The original default and stable graph still share their object.
    assert_eq!(data().intersection(&base).count(), 1);
    assert_eq!(
        db.prepare_query(None, join, false)?.execute()?,
        Answer::Ask(true)
    );
    assert_eq!(db.snapshot(None)?.reader.catalog.segment_count(), 3);
    Ok(())
}

#[test]
fn racing_repack_and_append_cannot_overwrite_each_other() -> Result<()> {
    use std::sync::{Arc, Barrier};
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    seed(&db)?;
    let held = db.prepare_query(None, HOT, false)?;
    let published = held.execute()?;
    db.take_io();
    let ready = Arc::new(Barrier::new(2));
    let peer = std::thread::spawn({
        let db = db.clone();
        let ready = ready.clone();
        move || -> Result<_> {
            let mut tx = db.begin("repack")?;
            assert!(tx.maintain(Maintenance {
                small_segments: 0,
                catalog_packs: 2
            })?);
            ready.wait();
            Ok(tx.commit())
        }
    });
    let mut append = db.begin("append")?;
    append.apply("INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 123 } }")?;
    ready.wait();
    let committed = append.commit()?;
    match peer.join().unwrap()? {
        Ok(c) => {
            assert_eq!(c.version, 3);
            assert_eq!(committed.version, 4);
            assert_eq!(committed.conflicts, 1);
        }
        Err(e) => {
            assert!(e.is::<Conflict>());
            assert_eq!(committed.version, 3);
        }
    }
    assert_eq!(held.execute()?, published);
    let fresh = db.prepare_query(None, HOT, false)?;
    let Answer::Select { rows, .. } = fresh.execute()? else {
        panic!()
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(fresh.version, committed.version);
    // A winning repack may have replaced every page held by the first
    // reader. An append after both writers finish must reuse the directory.
    db.update(
        "more",
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 456 } }",
    )?;
    db.take_io();
    let later = db.prepare_query(None, HOT, false)?;
    let io = db.take_io();
    assert_eq!(later.version, committed.version + 1);
    assert_eq!(io.reads, 2);
    assert!(io.metadata_hits > 0);
    Ok(())
}

#[test]
fn cli_thresholds_and_default_graph_merge() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?.into_graph_store()?;
    db.update("d1", "INSERT DATA { <urn:a> <urn:p> 1 }")?;
    db.update("d2", "INSERT DATA { <urn:b> <urn:p> 2 }")?;
    let run = |id: &str| -> Result<serde_json::Value> {
        let cmd = std::process::Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("tx")
            .arg(tmp.path())
            .args([
                "maintain",
                "--id",
                id,
                "--small-segments",
                "2",
                "--catalog-packs",
                "0",
            ])
            .output()?;
        assert!(
            cmd.status.success(),
            "{}",
            String::from_utf8_lossy(&cmd.stderr)
        );
        Ok(serde_json::from_slice(&cmd.stdout)?)
    };
    assert_eq!(run("pass")?["version"], 3);
    assert_eq!(run("pass")?["replayed"], true);
    assert!(run("skip")?.is_null());
    assert_eq!(db.read(None)?.reader.catalog.segment_count(), 1);
    let diff = db.diff(2, Some(3))?;
    assert!(diff.added.is_empty() && diff.removed.is_empty());
    Ok(())
}

#[test]
fn pack_across_graphs_shares_ranges_and_tracks_surviving_slices() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    seed(&db)?;
    let before = db.snapshot(None)?;
    let expected = sorted(before.query(ALL)?);
    let fixed = before.query(FIXED)?;
    let all = before.reader.catalog.segment_count();
    assert_eq!(before.reader.catalog.object_count(), all);
    let bytes: u64 = (0..all)
        .map(|i| before.reader.catalog.segment_bytes(i))
        .sum();
    db.take_io();
    let published = db.pack("pack", 8 << 20)?.unwrap();
    let io = db.take_io();
    assert_eq!(io.data_written_bytes, bytes);
    assert_eq!(io.data_reads, all as u64 + 1);
    assert_eq!(
        db.pack("pack", 8 << 20)?.unwrap().version,
        published.version
    );
    assert!(db.pack("pack", 4 << 20).is_err());
    assert!(db.pack("again", 8 << 20)?.is_none());
    assert_eq!(sorted(before.query(ALL)?), expected);
    let mut packed = db.snapshot(None)?;
    let c = &packed.reader.catalog;
    assert_eq!(c.object_count(), 1);
    assert_eq!(c.segment_count(), all);
    let mut offset = 0;
    for i in 0..all {
        let len = c.segment_bytes(i);
        let r = c.range(i, 0, len)?;
        assert_eq!(
            (r.id, r.start, r.end, r.total),
            (0, offset, offset + len, bytes)
        );
        assert!(c.range(i, len, 1).is_err());
        offset += len;
    }
    assert!(!c.is_materialized());
    db.take_io();
    assert_eq!(sorted(packed.query(ALL)?), expected);
    assert_eq!(db.take_io().data_reads, 1);
    let stats = packed.reader.metrics();
    assert_eq!(stats.touched, 1);
    assert!(stats.segments_touched > 60);
    assert_eq!(stats.copied, 0);
    // Decoded dictionary frames and index pages can also be resident.
    assert!((stats.bytes..=stats.bytes + stats.decoded).contains(&(stats.cache_bytes as u64)));
    assert_eq!(db.prepare_query(None, FIXED, false)?.execute()?, fixed);
    assert_eq!(packed.reader.catalog.clone().objects, vec![bytes]);
    packed.reader.replay();
    assert_eq!(packed.query(FIXED)?, fixed);
    drop(before);
    db.update(
        "drop",
        "DROP GRAPH <urn:g0>; DROP GRAPH <urn:g8>; CLEAR DEFAULT",
    )?;
    assert_eq!(db.snapshot(None)?.reader.catalog.object_count(), 1);
    assert!(db.gc(1).is_err());
    assert_eq!(sorted(packed.query(ALL)?), expected);
    drop(packed);
    db.gc(1)?;
    assert_eq!(db.prepare_query(None, FIXED, false)?.execute()?, fixed);
    db.update("drop-rest", "DROP ALL")?;
    db.gc(1)?;
    assert!(fs::read_dir(tmp.path())?.all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("tx-data-")
    }));
    Ok(())
}

#[test]
fn packed_updates_keep_masks_blanks_and_history_across_graphs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update("insert", "INSERT DATA { <urn:d> <urn:k> 1 . GRAPH <urn:a> { _:x <urn:p> 2 . <urn:x> <urn:p> 3,4 } GRAPH <urn:b> { _:x <urn:q> 5 } }; CREATE GRAPH <urn:empty>")?;
    assert_eq!(db.snapshot(None)?.reader.catalog.object_count(), 1);
    let mut tx = db.begin("delete")?;
    tx.apply("DELETE DATA {GRAPH <urn:a> { <urn:x> <urn:p> 3 }}")?;
    let join = "ASK { GRAPH <urn:a> { ?s <urn:p> 2 } GRAPH <urn:b> { ?s <urn:q> 5 } }";
    let old = sorted(tx.query(ALL)?);
    assert!(!tx.pack(4096)?);
    assert_eq!(tx.query(join)?, Answer::Ask(true));
    assert_eq!(sorted(tx.query(ALL)?), old);
    let v = tx.commit()?.version;
    assert_eq!(sorted(db.snapshot(None)?.query(ALL)?), old);
    db.update("modify","DELETE DATA {GRAPH <urn:a> { <urn:x> <urn:p> 4 }}; INSERT DATA { GRAPH <urn:a> { <urn:x> <urn:p> 3 } }")?;
    assert_eq!(db.snapshot(None)?.reader.catalog.object_count(), 2);
    let diff = db.diff(v, v + 1)?;
    assert_eq!((diff.added.len(), diff.removed.len()), (1, 1));
    let after = sorted(db.snapshot(None)?.query(ALL)?);
    db.maintain(
        "merge",
        Maintenance {
            small_segments: 2,
            catalog_packs: 0,
        },
    )?
    .unwrap();
    assert_eq!(sorted(db.snapshot(None)?.query(ALL)?), after);
    assert_eq!(db.snapshot(None)?.query(join)?, Answer::Ask(true));
    db.restore("old", v)?;
    assert_eq!(sorted(db.snapshot(None)?.query(ALL)?), old);
    db.gc(1)?;
    let reopened = Database::local(tmp.path())?;
    assert_eq!(sorted(reopened.snapshot(None)?.query(ALL)?), old);
    assert_eq!(
        reopened.prepare_query(None, join, false)?.execute()?,
        Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn pack_conflict_and_corruption_leave_head_unchanged() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    seed(&db)?;
    assert!(db.pack("tiny", 1)?.is_none());
    assert!(db.pack("zero", 0).is_err());
    assert!(db.pack("huge", (16 << 20) + 1).is_err());
    let mut stale = db.begin("stale-pack")?;
    assert!(stale.pack(4096)?);
    db.update(
        "writer",
        "INSERT DATA {GRAPH <urn:extra> {<urn:x> <urn:p> 4}}",
    )?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    db.gc(1)?;
    let keys = || {
        fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("tx-data-")
            })
            .collect::<BTreeSet<_>>()
    };
    let old = keys();
    let mut tx = db.begin("new-pack")?;
    assert!(tx.pack(4096)?);
    let new = keys();
    assert!(new.difference(&old).count() > 1);
    let key = new.difference(&old).next().unwrap();
    let mut b = fs::read(key)?;
    b[0] ^= 1;
    fs::write(key, b)?;
    assert!(tx.commit().is_err());
    assert_eq!(db.snapshot(None)?.version, 3);
    db.pack("retry", 4096)?.unwrap();
    let rd = db.snapshot(None)?;
    assert!(rd.reader.catalog.object_count() > 1);
    assert_eq!(
        rd.query("ASK {GRAPH <urn:extra> {<urn:x> <urn:p> 4}}")?,
        Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn prefix_routing_only_restricts_the_whole_mandatory_graph() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    seed(&db)?;
    db.update(
        "unicode",
        "INSERT DATA {
        GRAPH <urn:ž> { <urn:g7> <urn:kind> <urn:T> }
        GRAPH <urn:živ> { <urn:g8> <urn:kind> <urn:T> }
        GRAPH <urn:Živ> { <urn:g9> <urn:kind> <urn:T> }
    }",
    )?;
    let snapshot = db.snapshot(None)?;
    for (q, expected) in [
        (
            r#"SELECT ?g ?s WHERE { GRAPH ?g { ?s <urn:kind> <urn:T> FILTER(STRSTARTS(STR(?s),"urn:s1")) } FILTER(STRSTARTS(STR(?g),"urn:g1")) }"#,
            Some(11),
        ),
        (
            r#"SELECT ?g WHERE { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?g),"urn:ž")) }"#,
            Some(2),
        ),
        (
            r#"SELECT ?g WHERE { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?g),"urn:missing")) }"#,
            Some(0),
        ),
        (
            r#"SELECT ?g WHERE { GRAPH ?g {} FILTER(STRSTARTS(STR(?g),"urn:empty")) }"#,
            Some(0),
        ),
        (
            r#"SELECT ?g WHERE { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?g),"")) }"#,
            Some(65),
        ),
        (
            r#"SELECT ?g WHERE { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?s),"urn:g")) }"#,
            None,
        ),
        (
            r#"SELECT ?g WHERE { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?g),"urn:g7") || ?g = <urn:g8>) }"#,
            None,
        ),
        (
            r#"SELECT ?g WHERE { GRAPH ?g { ?s ?p ?o FILTER EXISTS {GRAPH <urn:g7> { ?a ?b ?c }} } FILTER(STRSTARTS(STR(?g),"urn:ž")) }"#,
            None,
        ),
        (
            r#"SELECT ?g WHERE { { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?g),"urn:g7")) } UNION { GRAPH ?g { ?s ?p ?o } } }"#,
            None,
        ),
        (
            r#"SELECT ?g ?s WHERE { GRAPH ?g { ?s ?p ?o } OPTIONAL { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?g),"urn:g7")) } }"#,
            None,
        ),
        (
            r#"SELECT ?g FROM NAMED <urn:g7> WHERE { GRAPH ?g { ?s ?p ?o } FILTER(STRSTARTS(STR(?g),"urn:g")) }"#,
            Some(1),
        ),
    ] {
        let prepared = db.prepare_query(None, q, false)?;
        if let Some(count) = expected {
            assert_eq!(prepared.candidate_segments(), count, "{q}");
        }
        assert_eq!(
            sorted(prepared.execute()?),
            sorted(snapshot.query(q)?),
            "{q}"
        );
    }
    Ok(())
}

#[test]
fn prepared_catalog_reuses_only_immutable_routing_state() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    seed(&db)?;
    let old = db.prepare_query(None, FIXED, false)?;
    let bytes = db.catalog_cache_bytes();
    assert!((1..=32 << 20).contains(&bytes));
    db.take_io();
    let other = "ASK { GRAPH <urn:g7> { <urn:absent> <urn:kind> ?o } }";
    assert_eq!(
        db.clone().prepare_query(None, other, false)?.execute()?,
        Answer::Ask(false)
    );
    assert_eq!(db.take_io().catalog_hits, 1);
    let different = "ASK { GRAPH <urn:g7> { ?s <urn:missing> ?o } }";
    assert_eq!(
        db.prepare_query(None, different, false)?
            .candidate_segments(),
        0
    );
    assert_eq!(db.take_io().catalog_hits, 0);
    let cached = db.prepare_query(None, FIXED, false)?;
    let before = cached.execute()?;
    let writer = Database::local(tmp.path())?;
    writer.update(
        "mask",
        "DELETE DATA { GRAPH <urn:g7> { <urn:s7> <urn:kind> <urn:T> } }",
    )?;
    db.take_io();
    let fresh = db.prepare_query(None, FIXED, false)?;
    assert_ne!(old.version, fresh.version);
    assert_eq!(db.take_io().catalog_hits, 0);
    assert_ne!(fresh.execute()?, before);
    assert_eq!(old.execute()?, before);
    assert_eq!(
        db.prepare_query(Some(old.version), FIXED, false)?
            .execute()?,
        before
    );
    drop(old);
    drop(cached);
    drop(fresh);
    db.gc(1)?;
    assert!(db.prepare_query(Some(2), FIXED, false).is_err());
    db.clear_metadata_cache();
    assert_eq!(db.catalog_cache_bytes(), 0);
    for budget in [0, 1, bytes - 1] {
        let limited = Database::local(tmp.path())?.with_catalog_cache_bytes(budget)?;
        for _ in 0..2 {
            limited.prepare_query(None, ALL, false)?;
        }
        assert_eq!(limited.io().catalog_hits, 0);
        assert_eq!(limited.catalog_cache_bytes(), 0);
    }
    Ok(())
}

#[test]
fn concurrent_prepared_readers_keep_their_scope_and_pin() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    seed(&db)?;
    let barrier = std::sync::Barrier::new(5);
    std::thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        for n in 0..4 {
            let db = db.clone();
            let barrier = &barrier;
            let reader = move || -> Result<()> {
                let graph = if n % 2 == 0 { "urn:g7" } else { "urn:g8" };
                let query = format!(
                    r#"SELECT ?g WHERE {{
                        GRAPH ?g {{ ?s ?p ?o }}
                        FILTER(STRSTARTS(STR(?g),"{graph}"))
                    }}"#
                );
                let prepared = db.prepare_query(None, &query, false);
                barrier.wait();
                barrier.wait();
                let pinned = prepared?;
                let Answer::Select { rows, .. } = pinned.execute()? else {
                    panic!()
                };
                assert_eq!(rows, vec![vec![Some(format!("<{graph}>"))]]);
                drop(pinned);
                let current = db.prepare_query(None, &query, false)?;
                assert_eq!(current.candidate_segments(), 0);
                Ok(())
            };
            handles.push(scope.spawn(reader));
        }
        barrier.wait();
        let published = db.update("drop-both", "DROP GRAPH <urn:g7>; DROP GRAPH <urn:g8>");
        barrier.wait();
        published?;
        for h in handles {
            h.join().unwrap()?;
        }
        Ok(())
    })
}
