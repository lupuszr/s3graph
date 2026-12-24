//! Independent logical controls for activity's metadata-only path.
use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{ActivityCache, Database, Maintenance, WindowEnd},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

type Graphs = BTreeMap<String, BTreeSet<Vec<Option<String>>>>;

fn visible(db: &Database) -> Result<Graphs> {
    let snap = db.snapshot(None)?;
    let mut result = Graphs::new();
    for name in std::iter::once("").chain(snap.reader.catalog.graph_names()) {
        let pattern = if name.is_empty() {
            "?s ?p ?o".to_owned()
        } else {
            format!("GRAPH <{name}> {{ ?s ?p ?o }}")
        };
        let Answer::Select { rows, .. } =
            snap.query(&format!("SELECT ?s ?p ?o WHERE {{ {pattern} }}"))?
        else {
            unreachable!()
        };
        let Answer::Select { rows: count, .. } =
            snap.query(&format!("SELECT (COUNT(*) AS ?n) WHERE {{ {pattern} }}"))?
        else {
            unreachable!()
        };
        let set: BTreeSet<_> = rows.into_iter().collect();
        assert!(
            count[0][0]
                .as_ref()
                .unwrap()
                .starts_with(&format!("\"{}\"", set.len()))
        );
        result.insert(name.to_owned(), set);
    }
    Ok(result)
}

fn verify(db: &Database, base: &Graphs) -> Result<()> {
    let after = visible(db)?;
    db.clear_metadata_cache();
    db.take_io();
    let report =
        db.activity_with_cache(10, WindowEnd::LastCommit, &mut ActivityCache::default())?;
    assert_eq!(db.take_io().data_reads, 0);
    assert!(
        report.indexed && !report.changes.partial && report.bins.iter().all(|b| !b.changes.partial)
    );
    let empty = BTreeSet::new();
    let mut total = (0, 0);
    for key in base
        .keys()
        .chain(after.keys())
        .chain(report.graphs.keys())
        .collect::<BTreeSet<_>>()
    {
        let a = base.get(key).unwrap_or(&empty);
        let b = after.get(key).unwrap_or(&empty);
        let expected = (
            b.difference(a).count() as u64,
            a.difference(b).count() as u64,
            Some(b.len() as u64),
        );
        let actual = report.graphs.get(key).map_or((0, 0, Some(0)), |g| {
            assert!(!g.changes.partial);
            (g.changes.added, g.changes.removed, g.quads)
        });
        assert_eq!(actual, expected, "v{} {key}", report.version);
        total.0 += expected.0;
        total.1 += expected.1;
    }
    assert_eq!((report.changes.added, report.changes.removed), total);
    Ok(())
}

#[test]
fn endpoint_sets_across_updates_maintenance_restarts_and_retention() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "base",
        r#"CREATE GRAPH <urn:empty>; INSERT DATA {
        _:b <urn:p> "x" . <urn:d> <urn:p> 3 .
        GRAPH <urn:g> { _:b <urn:p> "v"@EN . <urn:z> <urn:p> 1, 2 }
        GRAPH <urn:h> { <urn:z> <urn:p> 2 }
    }"#,
    )?;
    db.update(
        "overlap",
        "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 3 . <urn:z> <urn:p> 2 } }",
    )?;
    db.gc(1)?;
    let base = visible(&db)?;
    verify(&db, &base)?;
    let ops = [
        "DELETE DATA { GRAPH <urn:g> { <urn:z> <urn:p> 2, 404 } }",
        "INSERT DATA { GRAPH <urn:g> { <urn:z> <urn:p> 2,2 } }",
        "DELETE { GRAPH <urn:g> { ?s <urn:p> ?v } } INSERT { GRAPH <urn:h> { ?s <urn:p> ?v } GRAPH <urn:g> { ?s <urn:p> ?v } } WHERE { GRAPH <urn:g> { ?s <urn:p> ?v } }",
        "CLEAR GRAPH <urn:g>; INSERT DATA { GRAPH <urn:g> { <urn:z> <urn:p> 1, 7 } }",
        "DROP GRAPH <urn:g>; DROP GRAPH <urn:empty>; CLEAR DEFAULT",
        "INSERT DATA { <urn:a> <urn:p> 1 }; DELETE DATA { <urn:a> <urn:p> 1 }; INSERT DATA { GRAPH <urn:g> { <urn:z> <urn:p> 1 } }",
        "CLEAR NAMED; INSERT DATA { GRAPH <urn:g> { <urn:z> <urn:p> 1, 2 } }",
        "DROP ALL",
    ];
    for (i, op) in ops.iter().enumerate() {
        db.update(&format!("op{i}"), op)?;
        verify(&db, &base)?;
    }
    db.restore("restore", 2)?;
    verify(&db, &base)?;
    let mut tx = db.begin("documents")?;
    for _ in 0..2 {
        tx.insert_nquads(b"_:b <urn:p> \"x\" .\n_:b <urn:p> \"x\" <urn:g> .\n")?;
    }
    tx.commit()?;
    verify(&db, &base)?;
    db.pack("pack", 1 << 20)?;
    db.maintain(
        "maintain",
        Maintenance {
            small_segments: 2,
            catalog_packs: 2,
        },
    )?;
    verify(&db, &base)?;
    db.compact("compact")?;
    let db = Database::local(dir.path())?;
    verify(&db, &base)?;
    db.gc(2)?;
    let compacted = visible(&db)?;
    verify(&db, &compacted)?;
    db.update("post-gc", "CLEAR ALL")?;
    verify(&db, &compacted)?;
    Ok(())
}

#[test]
fn cas_rebase_rechecks_membership_and_replay_is_invisible() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("base", "INSERT DATA { <urn:s> <urn:p> 0 }")?;
    db.gc(1)?;
    let base = visible(&db)?;
    let mut a = db.begin("a")?;
    let mut b = db.begin("b")?;
    a.apply("INSERT DATA { <urn:s> <urn:p> 1,2 }")?;
    let op = "INSERT DATA { <urn:s> <urn:p> 2,3 }";
    b.apply(op)?;
    a.commit()?;
    assert_eq!(b.commit()?.conflicts, 1);
    assert!(db.update("b", op)?.replayed);
    verify(&db, &base)?;
    db.gc(3)?;
    verify(&Database::local(dir.path())?, &base)
}

#[test]
#[ignore = "release stress regression with over two million physical SPO rows"]
fn fragmented_over_scan_budget_with_frequent_edits() -> Result<()> {
    const N: usize = 204_429;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    for skip in 0..11 {
        let mut input = String::from("INSERT DATA { GRAPH <urn:fragment> {");
        for i in 0..N {
            if i % 11 != skip {
                write!(input, "<urn:s{i:06}> <urn:p> <urn:o> .")?;
            }
        }
        input.push_str("} }");
        // Force physical overlap to stress the fallback scan budget.
        s3graph::tx::InsertFilter::new(0).update(&db, &format!("fragment{skip}"), &input)?;
    }
    let count = || -> Result<_> {
        let Answer::Select { rows, .. } = db
            .snapshot(None)?
            .query("SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:fragment> { ?s ?p ?o } }")?
        else {
            unreachable!()
        };
        Ok(rows[0][0]
            .as_ref()
            .unwrap()
            .split('"')
            .nth(1)
            .unwrap()
            .parse::<u64>()?)
    };
    assert_eq!(count()?, N as u64);
    db.gc(1)?;
    for i in 0..8 {
        let op = format!(
            "INSERT DATA {{ GRAPH <urn:fragment> {{ <urn:new{i}> <urn:p> <urn:o> . <urn:s000042> <urn:p> <urn:o> }} }}"
        );
        db.take_io();
        db.update(&format!("add{i}"), &op)?;
        assert_eq!(db.take_io().data_reads, 1); // only the staged object verification
        db.update(&format!("repeat{i}"), &op)?;
        assert_eq!(db.take_io().data_reads, 0);
        if i % 2 == 0 {
            db.update(
                &format!("cancel{i}"),
                &format!(
                    "DELETE DATA {{ GRAPH <urn:fragment> {{ <urn:new{i}> <urn:p> <urn:o> }} }}"
                ),
            )?;
        }
    }
    db.update(
        "mask",
        "DELETE DATA { GRAPH <urn:fragment> { <urn:s000042> <urn:p> <urn:o> } }",
    )?;
    let n = count()?;
    assert_eq!(n, N as u64 + 3);
    let db = Database::local(dir.path())?;
    let r = db.activity(10)?;
    assert_eq!(r.from_version, 11);
    let g = &r.graphs["urn:fragment"];
    assert!(!r.changes.partial && !g.changes.partial);
    assert_eq!(
        (g.changes.added, g.changes.removed, g.quads),
        (4, 1, Some(n))
    );
    assert_eq!(db.take_io().data_reads, 0);
    Ok(())
}

#[test]
#[ignore = "release regression for spill, long keys and cross-pack references"]
fn spilled_changes_remain_exact_after_gc() -> Result<()> {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut tx = db.begin("bulk")?;
    for i in 0..6 {
        let mut input = String::from("INSERT DATA { GRAPH <urn:bulk> {");
        for j in 0..16_000 {
            let hash = hex::encode(Sha256::digest(format!("{i}-{j}")));
            write!(
                input,
                "<urn:s{i}:{j}> <urn:p> \"{hash}{}\" .",
                "a".repeat(240)
            )?;
        }
        input.push_str("} }");
        tx.apply(&input)?;
    }
    // The oldest key now lives in scratch and the latest is still in RAM.
    let mut duplicate = String::from("INSERT DATA { GRAPH <urn:bulk> {");
    for (i, j) in [(0, 0), (5, 15_999)] {
        let hash = hex::encode(Sha256::digest(format!("{i}-{j}")));
        write!(
            duplicate,
            "<urn:s{i}:{j}> <urn:p> \"{hash}{}\" .",
            "a".repeat(240)
        )?;
    }
    duplicate.push_str("} }");
    tx.apply(&duplicate)?;
    tx.apply("INSERT DATA { GRAPH <urn:small> { <urn:s> <urn:p> 1 } }")?;
    tx.commit()?;
    assert_eq!(db.take_io().deduplicated_triples, 2);
    db.gc(1)?;
    db.update(
        "tiny",
        "INSERT DATA { GRAPH <urn:bulk> { <urn:extra> <urn:p> 1 } }",
    )?;
    db.update(
        "remove",
        "DELETE DATA { GRAPH <urn:small> { <urn:s> <urn:p> 1 } }",
    )?;
    db.gc(3)?;
    let db = Database::local(dir.path())?;
    let r = db.activity(10)?;
    assert_eq!(
        (
            r.changes.added,
            r.changes.removed,
            r.graphs["urn:bulk"].quads
        ),
        (1, 1, Some(96_001))
    );
    assert_eq!(db.take_io().data_reads, 0);
    db.gc(1)?;
    db.update("clear", "DROP ALL")?;
    assert_eq!(db.activity(10)?.changes.removed, 96_001);
    Ok(())
}

#[test]
fn membership_page_splits_and_equal_count_replacements_match_sets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let update = |verb: &str, start: usize, n: usize, step: usize| -> String {
        let mut text = format!("{verb} DATA {{ GRAPH <urn:m> {{");
        for i in (start..).step_by(step).take(n) {
            write!(text, "<urn:key{i:05}> <urn:p> \"v {i}\" .").unwrap();
        }
        text.push_str("} }");
        text
    };
    db.update("base", &update("INSERT", 0, 512, 2))?;
    db.gc(1)?;
    let base = visible(&db)?;
    for (i, op) in [
        update("INSERT", 1, 1600, 2),
        update("DELETE", 0, 400, 2),
        update("INSERT", 0, 110, 6),
        format!("CLEAR GRAPH <urn:m>; {}", update("INSERT", 1, 512, 2)),
        update("INSERT", 5000, 1024, 1),
        update("DELETE", 5000, 1024, 1),
    ]
    .into_iter()
    .enumerate()
    {
        db.update(&format!("v{i}"), &op)?;
        verify(&db, &base)?;
    }
    let r = db.activity(10)?;
    assert_eq!(
        (r.changes.added, r.changes.removed, r.graphs["urn:m"].quads),
        (512, 512, Some(512))
    );
    Ok(())
}

#[test]
fn private_sections_and_spilled_rows_respect_operation_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed", "INSERT DATA { <urn:a> <urn:p> 1 }")?;
    // WindowEnd::LastCommit starts at the oldest retained version here.
    db.gc(1)?;
    let base = visible(&db)?;
    let mut tx = db.begin("many")?;
    // The section-local IDs are identical for different RDF triples. This
    // also exercises the merge fan-in spill without a large test fixture.
    for i in 0..128 {
        tx.apply(&format!(
            "INSERT DATA {{ GRAPH <urn:g> {{ <urn:s{i}> <urn:p> 1 }} }}"
        ))?;
    }
    let extra = r#"INSERT DATA { GRAPH <urn:g> {
        <urn:aa> <urn:p> "x"@fr . <urn:s0> <urn:p> 1
    } }"#;
    tx.apply(extra)?;
    tx.apply("DELETE DATA { GRAPH <urn:g> { <urn:s0> <urn:p> 1 } }")?;
    tx.apply(extra)?;
    tx.apply(extra)?;
    tx.commit()?;
    assert_eq!(db.take_io().deduplicated_triples, 4);
    assert_eq!(visible(&db)?["urn:g"].len(), 129);
    verify(&db, &base)?;
    let mut tx = db.begin("again")?;
    tx.apply("INSERT DATA { GRAPH <urn:g> { <urn:xx> <urn:p> 1 } }")?;
    tx.apply("CLEAR GRAPH <urn:g>")?;
    tx.apply(extra)?;
    tx.apply(extra)?;
    tx.commit()?;
    assert_eq!(db.take_io().deduplicated_triples, 2);
    assert_eq!(visible(&db)?["urn:g"].len(), 2);
    verify(&db, &base)
}

#[test]
fn long_separators_cross_parent_boundaries_and_survive_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    // Each key is larger than half a leaf. Grow an existing internal node
    // past two full groups and leave one last child on the right edge.
    let value = "x".repeat(33_000);
    let request = |range: std::ops::Range<usize>, verb: &str| {
        let mut text = format!("{verb} DATA {{");
        for i in range {
            write!(text, "<urn:s{i:03}> <urn:p> \"{value}\" .").unwrap();
        }
        text.push('}');
        text
    };
    db.update("first", &request(0..65, "INSERT"))?;
    db.update("more", &request(65..257, "INSERT"))?;
    db.update("remove", &request(63..129, "DELETE"))?;
    db.take_io();
    db.update("duplicate", &request(129..257, "INSERT"))?;
    assert_eq!(db.take_io().deduplicated_triples, 128);
    db.gc(1)?;
    drop(db);
    let reopened = Database::local(dir.path())?;
    let report = reopened.activity(5)?;
    assert_eq!(report.graphs[""].quads, Some(191));
    assert_eq!(visible(&reopened)?[""].len(), 191);
    Ok(())
}
