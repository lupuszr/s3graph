#![cfg(feature = "lateral")]

use anyhow::Result;
use s3graph::{
    planner::Planner,
    query::{Answer, QueryStream},
    reader::Reader,
    tx::{Database, MemoryOptions},
};

fn compare(reader: &mut Reader, query: &str, count: usize, batched: bool) -> Result<()> {
    let mut evaluate = |mode| -> Result<_> {
        reader.set_planner(mode)?;
        reader.replay();
        let Answer::Select { vars, mut rows } = reader.query(query)? else {
            panic!()
        };
        rows.sort();
        Ok((vars, rows))
    };
    let expected = evaluate(Planner::Stock)?;
    assert_eq!(expected.1.len(), count, "{query}");
    assert_eq!(expected, evaluate(Planner::Hypergraph)?, "{query}");
    let metrics = reader.metrics().planning;
    assert_eq!(
        metrics.executor_used == "batch-path",
        batched,
        "{query} {metrics:?}"
    );
    Ok(())
}

fn fixture(db: &Database) -> Result<()> {
    let mut first = String::from("INSERT DATA { GRAPH <urn:g> {");
    let mut second = String::from("INSERT DATA { GRAPH <urn:g> {");
    for i in 0..96 {
        first.push_str(&format!(
            "<urn:a> <urn:p> <urn:b{i}> . <urn:b{i}> <urn:p> <urn:c> . "
        ));
        second.push_str(&format!(
            "<urn:b{i}> <urn:p> <urn:c> . <urn:d> <urn:q> <urn:b{i}> . "
        ));
    }
    db.update("first", &(first + "} }"))?;
    second.push_str(
        r#"<urn:c> <urn:r> "one"@en, "one"@fr, 1 . }
        GRAPH <urn:h> { <urn:a> <urn:p> <urn:b0> } }"#,
    );
    db.update("second", &second)?;
    Ok(())
}

const CHAIN: &str = "SELECT ?end WHERE { GRAPH <urn:g> { <urn:a> <urn:p>/<urn:p>/<urn:r> ?end } }";

#[test]
fn one_probe_per_relation_preserves_the_multiset_across_snapshots() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    fixture(&db)?;
    let mut old = db.snapshot(None)?.reader;
    db.update(
        "remove",
        "DELETE DATA { GRAPH <urn:g> { <urn:b0> <urn:p> <urn:c> } }",
    )?;
    let mut current = db.snapshot(None)?.reader;
    compare(&mut old, CHAIN, 288, true)?;
    compare(&mut current, CHAIN, 285, true)?;
    assert!(current.metrics().planning.translated_ids);
    compare(
        &mut current,
        "SELECT ?end WHERE { GRAPH <urn:g> { ?c <urn:r> ?end . <urn:a> <urn:p> ?b . ?b <urn:p> ?c } }",
        285,
        true,
    )?;
    compare(
        &mut current,
        "SELECT ?end WHERE { GRAPH <urn:g> { <urn:a> <urn:p>/^<urn:q>/<urn:q> ?end } }",
        96 * 96,
        true,
    )?;
    compare(
        &mut current,
        "SELECT ?end WHERE { GRAPH <urn:g> { <urn:a> <urn:p>/<urn:p> ?end } }",
        95,
        true,
    )?;
    compare(
        &mut current,
        "SELECT ?end WHERE { GRAPH <urn:g> { <urn:a> <urn:p>/<urn:p>/<urn:none> ?end } }",
        0,
        true,
    )?;
    compare(
        &mut current,
        "SELECT ?end WHERE { GRAPH <urn:g> { <urn:a> <urn:p> ?b . ?b <urn:p> ?end . ?b <urn:p> ?b } }",
        0,
        false,
    )?;
    compare(
        &mut current,
        "SELECT DISTINCT ?end WHERE { GRAPH <urn:g> { <urn:a> <urn:p>/<urn:p> ?end } }",
        1,
        false,
    )?;
    compare(
        &mut current,
        "SELECT ?end WHERE { GRAPH ?g { <urn:a> <urn:p>/<urn:p> ?end } }",
        95,
        false,
    )?;
    current.policy.max_select_rows = 2;
    assert!(current.query(CHAIN).is_err());
    let mut prep = db.prepare_query(None, CHAIN, false)?;
    let token = s3graph::spareval::CancellationToken::new();
    prep.set_cancellation_token(token.clone());
    let QueryStream::Select { mut rows, .. } = prep.execute_stream()? else {
        panic!()
    };
    assert!(rows.next().transpose()?.is_some());
    token.cancel();
    assert!(rows.next().unwrap().is_err());
    Ok(())
}

#[test]
fn single_dictionary_default_and_low_workspace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut data = String::from("INSERT DATA {");
    for i in 0..80 {
        data.push_str(&format!(
            "<urn:a> <urn:p> <urn:b{i}> . <urn:b{i}> <urn:p> <urn:c> . "
        ));
    }
    db.update("one", &(data + "}"))?;
    let q = "SELECT ?end WHERE { <urn:a> <urn:p>/<urn:p> ?end }";
    let mut r = db.snapshot(None)?.reader;
    compare(&mut r, q, 80, true)?;
    assert!(r.metrics().planning.local_ids);
    let db = Database::local(dir.path())?.with_memory_options(MemoryOptions {
        workspace_bytes: 24 * 1024,
        ..Default::default()
    })?;
    compare(&mut db.snapshot(None)?.reader, q, 80, false)?;
    Ok(())
}

#[test]
fn hidden_names_never_escape_a_bgp() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "x",
        "INSERT DATA { <urn:a> <urn:p> <urn:b>, <urn:c> . <urn:b> <urn:q> 2 . <urn:c> <urn:q> 2 }",
    )?;
    let mut r = db.snapshot(None)?.reader;
    compare(
        &mut r,
        "SELECT * WHERE { <urn:a> <urn:p> _:v . _:v <urn:q> ?__sg_path_1 }",
        2,
        false,
    )?;
    assert_eq!(r.metrics().planning.planner_used, "hypergraph");
    compare(
        &mut r,
        "SELECT * WHERE { <urn:a> <urn:p>/<urn:q> ?__sg_path_1 }",
        2,
        false,
    )?;
    compare(
        &mut r,
        "SELECT * WHERE { <urn:a> <urn:p>/<urn:q> ?o OPTIONAL { ?o <urn:missing> ?x } }",
        2,
        false,
    )?;
    Ok(())
}

#[test]
fn anonymous_plan_can_use_small_postings_and_survives_missing_statistics() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    for part in 0..4 {
        let mut triples = String::from("INSERT DATA {");
        for i in 0..500 {
            triples.push_str(&format!(
                "<urn:a{part}-{i}> <urn:p> <urn:b{part}-{i}> . <urn:b{part}-{i}> <urn:q> 42 . "
            ));
        }
        db.update(&format!("part-{part}"), &(triples + "}"))?;
    }
    let mut r = db.snapshot(None)?.reader;
    let q = "SELECT ?a ?answer WHERE { ?a <urn:p>/<urn:q> ?answer }";
    compare(&mut r, q, 2000, false)?;
    let plan = r.metrics().planning;
    assert_eq!(plan.planner_used, "hypergraph", "{plan:?}");
    let with_stats = cfg!(any(feature = "compact-path-stats", feature = "bench-paths"));
    assert_eq!(plan.unprofiled_leaves, if with_stats { 0 } else { 2 });
    Ok(())
}
