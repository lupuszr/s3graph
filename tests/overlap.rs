use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{Conflict, Database, InsertFilter},
};

fn count(db: &Database, graph: &str) -> Result<(usize, u64)> {
    let s = db.snapshot(None)?;
    let c = &s.reader.catalog;
    let n = (0..c.segment_count())
        .filter(|&i| c.segment_graph(i).map_or("", |g| c.graph_name(g as usize)) == graph)
        .flat_map(|i| c.sections(i))
        .map(|x| x.triples)
        .sum();
    let query = if graph.is_empty() {
        "SELECT * WHERE {?s ?p ?o}".to_owned()
    } else {
        format!("SELECT * WHERE {{GRAPH <{graph}> {{?s ?p ?o}}}}")
    };
    let Answer::Select { rows, .. } = s.query(&query)? else {
        panic!("expected SELECT")
    };
    Ok((rows.len(), n))
}
const PAIR: &str = "INSERT DATA {GRAPH <urn:g> {<urn:s> <urn:p> 1, 2}}";
const MIX: &str = "INSERT DATA {GRAPH <urn:g> {<urn:s> <urn:p> 1, 3}}";
const DEL: &str = "DELETE DATA {GRAPH <urn:g> {<urn:s> <urn:p> 1}}";

#[test]
fn filter_respects_graph_and_rdf_identity_across_local_dictionaries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Database::local(root.path())?;
    let mut f = InsertFilter::new(1 << 20);
    f.update(&db, "seed", PAIR)?;
    db.take_io();
    let mut tx = db.begin("dup")?;
    assert_eq!(f.apply(&mut tx, PAIR)?, 2);
    tx.commit()?;
    let io = db.take_io();
    assert_eq!((io.data_reads, io.data_written_bytes), (0, 0));
    assert!(f.update(&db, "dup", PAIR)?.replayed);
    assert!(f.update(&db, "dup", MIX).is_err());
    f.update(&db, "mix", MIX)?;
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    let mut tx = db.begin("packed")?;
    let batch = r#"INSERT DATA {
      <urn:s> <urn:p> 1 .
      GRAPH <urn:h>{<urn:s> <urn:p> 1}
      GRAPH <urn:g>{<urn:a> <urn:p> "x"@en, "x"@sr, "x"^^<urn:d> . <urn:s> <urn:p> 2, 3 }
    }"#;
    assert_eq!(f.apply(&mut tx, batch)?, 2);
    assert_eq!(f.apply(&mut tx, batch)?, 7);
    assert_eq!(
        f.apply(
            &mut tx,
            r#"INSERT DATA {GRAPH <urn:g>{ <urn:a> <urn:p> "x"@EN, "x"^^<urn:d>, "x"@fr }}"#
        )?,
        2
    );
    tx.commit()?;
    assert_eq!(count(&db, "urn:g")?, (7, 7));
    assert_eq!(count(&db, "urn:h")?, (1, 1));
    assert_eq!(count(&db, "")?, (1, 1));
    Ok(())
}

#[test]
fn masks_conflicts_aborts_and_restore_invalidate_cached_membership() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Database::local(root.path())?;
    let mut f = InsertFilter::new(1 << 20);
    db.update("seed", PAIR)?;
    let mut stale = db.begin("stale")?;
    assert_eq!(f.apply(&mut stale, MIX)?, 1);
    db.update("delete", DEL)?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    f.update(&db, "stale", MIX)?;
    assert_eq!(count(&db, "urn:g")?, (3, 4));
    db.restore("restore", 1)?;
    f.update(&db, "restored", MIX)?;
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    let mut tx = db.begin("work")?;
    tx.apply(DEL)?;
    assert_eq!(f.apply(&mut tx, PAIR)?, 1);
    tx.apply("CLEAR GRAPH <urn:g>")?;
    assert_eq!(f.apply(&mut tx, MIX)?, 0);
    tx.commit()?;
    assert_eq!(count(&db, "urn:g")?, (2, 2));
    let mut abandoned = db.begin("abandon")?;
    assert_eq!(f.apply(&mut abandoned, PAIR)?, 1);
    drop(abandoned);
    f.update(&db, "retry", PAIR)?;
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    let mut failure = db.begin("failed")?;
    assert!(f.apply(&mut failure, "INSERT DATA { <urn:a> }").is_err());
    assert!(failure.commit().is_err());
    Ok(())
}

#[test]
fn compaction_keeps_history_and_other_graphs_with_overlapping_segments() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "start",
        "INSERT DATA { GRAPH <urn:g>{<urn:s> <urn:p> 1, 2} GRAPH <urn:h>{<urn:s> <urn:p> 42} }",
    )?;
    // Build a physically overlapping fixture even on indexed databases.
    let mut segments = InsertFilter::new(0);
    segments.update(&db, "overlap", MIX)?;
    db.update("erase", DEL)?;
    segments.update(&db, "again", PAIR)?;
    let old = db.snapshot(None)?;
    assert_eq!(count(&db, "urn:g")?, (3, 6));
    db.take_io();
    let c = db.compact_graph("compact", "urn:g")?;
    let write = db.take_io();
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    assert_eq!(count(&db, "urn:h")?, (1, 1));
    let diff = db.diff(old.version, c.version)?;
    assert!(diff.added.is_empty() && diff.removed.is_empty());
    assert_eq!(old.reader.catalog.segment_count(), 4);
    assert_eq!(db.snapshot(None)?.reader.catalog.segment_count(), 2);
    assert!(db.compact_graph("compact", "urn:g")?.replayed);
    assert!(db.compact_graph("compact", "urn:h").is_err());
    assert!(db.compact_graph("bad", "urn:missing").is_err());
    assert!(write.data_written_bytes > 0);
    drop(old);
    db.gc(1)?;
    assert_eq!(count(&db, "urn:h")?, (1, 1));
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    Ok(())
}

#[test]
fn tiny_cache_and_non_insert_updates_preserve_answers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut cache = InsertFilter::new(1);
    cache.update(&db, "a", PAIR)?;
    cache.update(&db, "same", PAIR)?;
    cache.update(&db, "b", MIX)?;
    assert_eq!(count(&db, "urn:g")?, (3, 4));
    cache.update(&db,"move","DELETE { GRAPH <urn:g> { ?s ?p ?o } } INSERT { ?s ?p ?o } WHERE { GRAPH <urn:g> { ?s ?p ?o } }")?;
    db.compact_graph("empty", "urn:g")?;
    db.compact_graph("default", "")?;
    assert_eq!(count(&db, "urn:g")?, (0, 0));
    assert_eq!(count(&db, "")?, (3, 3));
    assert!(
        db.snapshot(None)?
            .reader
            .catalog
            .graph_names()
            .any(|g| g == "urn:g")
    );
    Ok(())
}

#[test]
fn nquads_blank_identity_uses_document_scope_even_after_compaction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Database::local(root.path())?;
    let mut f = InsertFilter::new(1 << 20);
    let doc =
        b"_:x <urn:p> <urn:v> <urn:g> .\n_:x <urn:p> <urn:v> .\n<urn:s> <urn:p> <urn:v> <urn:g> .";
    for (id, n) in [("one", 0), ("two", 1)] {
        let mut tx = db.begin(id)?;
        assert_eq!(f.insert_nquads(&mut tx, doc)?, n);
        tx.commit()?;
    }
    db.compact_graph("pack", "urn:g")?;
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    let Answer::Select { rows, .. } = db
        .snapshot(None)?
        .query("SELECT ?s WHERE { ?s <urn:p> <urn:v> . GRAPH <urn:g>{?s <urn:p> <urn:v>} }")?
    else {
        panic!("expected rows")
    };
    assert_eq!(rows.len(), 2);
    Ok(())
}

#[test]
fn race_between_new_overlapping_batches_rechecks_the_winner() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Database::local(root.path())?;
    let mut cache = InsertFilter::new(2 << 20);
    let mut a = db.begin("a")?;
    let mut b = db.begin("b")?;
    cache.apply(&mut a, PAIR)?;
    cache.apply(&mut b, MIX)?;
    a.commit()?;
    assert!(b.commit().unwrap_err().is::<Conflict>());
    cache.update(&db, "b", MIX)?;
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    Ok(())
}

#[test]
fn changed_source_after_cache_warming_cannot_remove_a_live_overlap() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Database::local(root.path())?;
    db.update("seed", PAIR)?;
    InsertFilter::new(0).update(&db, "mix", MIX)?;
    let mut cache = InsertFilter::new(1 << 20);
    cache.update(&db, "warm", MIX)?;
    db.update("del", "DELETE DATA {GRAPH <urn:g>{<urn:s> <urn:p> 2}}")?;
    let mut tx = db.begin("reuse")?;
    assert_eq!(cache.apply(&mut tx, PAIR)?, 1);
    tx.commit()?;
    assert_eq!(count(&db, "urn:g")?, (3, 5));
    db.compact_graph("merge", "urn:g")?;
    cache.update(&db, "repeat", MIX)?;
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    Ok(())
}

#[test]
fn filtered_nquads_retry_restores_join_after_concurrent_delete() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "seed",
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> <urn:v> ; <urn:q> <urn:z> } }",
    )?;
    let mut filter = InsertFilter::new(1 << 20);
    let doc = b"<urn:s> <urn:p> <urn:v> <urn:g> .";
    let mut stale = db.begin("restore-edge")?;
    assert_eq!(filter.insert_nquads(&mut stale, doc)?, 1);
    db.update(
        "delete",
        "DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> <urn:v> } }",
    )?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());

    let q = "SELECT ?v ?z WHERE { GRAPH <urn:g> { ?s <urn:p> ?v ; <urn:q> ?z } }";
    let masked = db.prepare_query(None, q, false)?;
    let mut retry = db.begin("restore-edge")?;
    assert_eq!(filter.insert_nquads(&mut retry, doc)?, 0);
    retry.commit()?;
    let split = db.prepare_query(None, q, false)?;
    db.compact_graph("compact", "urn:g")?;
    let compacted = db.prepare_query(None, q, false)?;

    // Execute after compaction to exercise both pinned views and the new graph.
    for (view, visible) in [(masked, false), (split, true), (compacted, true)] {
        let Answer::Select { rows, .. } = view.execute()? else {
            panic!("expected SELECT")
        };
        if visible {
            assert_eq!(
                rows,
                [[Some("<urn:v>".to_owned()), Some("<urn:z>".to_owned())]]
            );
            #[cfg(feature = "lateral")]
            assert_eq!(view.metrics().planning.planner_used, "hypergraph");
        } else {
            assert!(rows.is_empty());
        }
    }
    Ok(())
}

#[test]
fn indexed_mixed_batches_follow_private_masks_clear_restore_and_gc() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed", PAIR)?;
    db.take_io();
    db.update("mixed", MIX)?;
    let io = db.take_io();
    assert_eq!((io.data_reads, io.deduplicated_triples), (1, 1));
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    let mut tx = db.begin("private")?;
    tx.apply(DEL)?;
    tx.apply(MIX)?;
    tx.apply("CLEAR GRAPH <urn:g>")?;
    tx.apply(PAIR)?;
    tx.insert_nquads(b"<urn:s> <urn:p> \"2\"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g> .\n<urn:s> <urn:p> <urn:z> <urn:g> .")?;
    tx.commit()?;
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    assert_eq!(db.activity(10)?.graphs["urn:g"].quads, Some(3));
    db.restore("restore", 1)?;
    db.gc(1)?;
    let db = Database::local(dir.path())?;
    db.update("again", MIX)?;
    assert_eq!(db.take_io().deduplicated_triples, 1);
    assert_eq!(count(&db, "urn:g")?, (3, 3));
    Ok(())
}

#[test]
fn indexed_rechecks_after_delete_without_double_counting_aborts_or_replays() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed", PAIR)?;
    let mut stale = db.begin("race")?;
    stale.apply(MIX)?;
    assert!(!stale.is_append_only());
    let pinned = db.snapshot(None)?;
    db.update("delete", DEL)?;
    assert!(stale.commit().unwrap_err().is::<Conflict>());
    db.update("race", MIX)?;
    assert!(db.update("race", MIX)?.replayed);
    assert_eq!(db.take_io().deduplicated_triples, 0);
    assert_eq!(count(&db, "urn:g")?, (3, 4));
    assert_eq!(
        pinned.query("ASK { GRAPH <urn:g> {<urn:s> <urn:p> 3} }")?,
        Answer::Ask(false)
    );
    db.take_io();
    db.update("repeat", PAIR)?;
    assert!(db.update("repeat", PAIR)?.replayed);
    let io = db.take_io();
    assert_eq!(
        (
            io.data_reads,
            io.data_written_bytes,
            io.deduplicated_triples
        ),
        (0, 0, 2)
    );
    Ok(())
}

#[test]
fn indexed_keys_preserve_rdf_identity_and_graph_scope_without_a_shared_cache() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local_with_options(
        dir.path(),
        s3graph::tx::Options {
            cache_bytes: 0,
            ..Default::default()
        },
    )?;
    db.update(
        "base",
        r#"INSERT DATA {
        <urn:s> <urn:p> "a b"@en, "01"^^<http://www.w3.org/2001/XMLSchema#integer> .
        GRAPH <urn:g> { <urn:s> <urn:p> "a b"@fr . _:b <urn:p> "a b"@en }
    }"#,
    )?;
    let next = r#"INSERT DATA {
        <urn:s> <urn:p> "a b"@EN, "a b"@fr, 1 .
        GRAPH <urn:g> { <urn:s> <urn:p> "a b"@en, "a b"@fr . _:b <urn:p> "a b"@en }
        GRAPH <urn:h> { <urn:s> <urn:p> "a b"@en }
    }"#;
    db.update("more", next)?;
    assert_eq!(db.take_io().deduplicated_triples, 2);
    assert_eq!(count(&db, "")?, (4, 4));
    assert_eq!(count(&db, "urn:g")?, (4, 4));
    assert_eq!(count(&db, "urn:h")?, (1, 1));
    Ok(())
}

#[test]
fn indexed_sparse_probes_skip_unrelated_leaves_and_prune_dictionary_terms() -> Result<()> {
    use std::fmt::Write;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut text = String::from("INSERT DATA {");
    for i in 0..35_000 {
        write!(text, "<urn:s{i:05}> <urn:p> \"a b {i}\" .")?;
    }
    text.push('}');
    db.update("base", &text)?;
    db.clear_metadata_cache();
    db.take_io();
    db.update(
        "sparse",
        r#"INSERT DATA {
        <urn:s34999> <urn:p> "a b 34999" . <urn:s00000> <urn:p> "a b 0" .
        <urn:s00512> <urn:p> "a b 512" . <urn:s32768> <urn:p> "a b 32768"
    }"#,
    )?;
    let io = db.take_io();
    assert_eq!(
        (
            io.deduplicated_triples,
            io.data_reads,
            io.data_written_bytes
        ),
        (4, 0, 0)
    );
    assert!(io.reads < 25, "expected sparse tree reads, got {io:?}");
    db.update(
        "ends",
        r#"INSERT DATA {
        <urn:a> <urn:q> "begin" . <urn:s01024> <urn:p> "a b 1024" .
        <urn:z> <urn:q> "end"
    }"#,
    )?;
    assert_eq!(db.take_io().deduplicated_triples, 1);
    let other = tempfile::tempdir()?;
    let control = Database::local(other.path())?;
    control.update(
        "ends",
        r#"INSERT DATA { <urn:a> <urn:q> "begin" . <urn:z> <urn:q> "end" }"#,
    )?;
    let s = db.snapshot(None)?;
    assert_eq!(
        s.reader.catalog.segment_bytes(1),
        control.io().data_written_bytes
    );
    assert_eq!(
        s.query(r#"ASK { <urn:a> <urn:q> "begin" . <urn:z> <urn:q> "end" }"#)?,
        Answer::Ask(true)
    );
    Ok(())
}
