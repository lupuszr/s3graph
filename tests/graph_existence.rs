use anyhow::Result;
use s3graph::{query::Answer, tx::GraphDatabase};

const NAMES: &str = "SELECT ?ctx WHERE {
    GRAPH ?ctx {}
    FILTER EXISTS { SELECT ?ctx WHERE { GRAPH ?ctx { ?x ?relation ?value } } LIMIT 1 }
}";

#[test]
fn nonempty_graphs_follow_the_selected_snapshot_without_scanning_triples() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    db.update("a", "INSERT DATA { <urn:s> <urn:p> 0 . GRAPH <urn:a> { <urn:s> <urn:p> 1 } GRAPH <urn:b> { <urn:s> <urn:p> 2 } }; CREATE GRAPH <urn:c>")?;
    db.update("b", "INSERT DATA { GRAPH <urn:b> { <urn:s> <urn:p> 3 } }")?;
    db.update(
        "c",
        "DELETE DATA { GRAPH <urn:a> { <urn:s> <urn:p> 1 } GRAPH <urn:b> { <urn:s> <urn:p> 2 } }",
    )?;
    db.update(
        "d",
        "INSERT DATA { GRAPH <urn:a> { <urn:s> <urn:p> 1 } }; CLEAR GRAPH <urn:b>",
    )?;
    db.update("e", "DROP GRAPH <urn:a>")?;
    for (v, expected) in [
        (None, vec![]),
        (Some(4), vec!["<urn:a>"]),
        (Some(3), vec!["<urn:b>"]),
        (Some(2), vec!["<urn:a>", "<urn:b>"]),
    ] {
        for query in [
            NAMES,
            "SELECT ?ctx WHERE { GRAPH ?ctx {} FILTER EXISTS { GRAPH ?ctx { ?a ?b ?c } } }",
        ] {
            let snap = db.read(v)?;
            let Answer::Select { vars, rows } = snap.query(query)? else {
                panic!("expected SELECT")
            };
            assert_eq!(vars, ["ctx"]);
            let mut graphs: Vec<_> = rows.into_iter().map(|mut r| r.remove(0).unwrap()).collect();
            graphs.sort();
            assert_eq!(graphs, expected);
            let m = snap.reader.metrics();
            assert_eq!((m.indexed_aggregates, m.calls, m.reads), (1, 0, 0));
        }
    }
    Ok(())
}

#[test]
fn constrained_patterns_need_real_bindings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = GraphDatabase::local(dir.path())?;
    db.update(
        "load",
        "INSERT DATA { GRAPH <urn:a> { <urn:s> <urn:p> 1 } }",
    )?;
    for q in [
        NAMES.replace("?x ?relation ?value", "?x ?relation ?x"),
        NAMES.replace("?x ?relation ?value", "?ctx ?relation ?value"),
        NAMES.replace("?x ?relation ?value", "?x <urn:missing> ?value"),
        NAMES.replace("LIMIT 1", "LIMIT 0"),
        NAMES.replace("LIMIT 1", "LIMIT 1 OFFSET 1"),
        NAMES.replacen("?ctx WHERE", "?ctx FROM NAMED <urn:missing> WHERE", 1),
    ] {
        let snap = db.read(None)?;
        assert!(matches!(snap.query(&q)?,Answer::Select{rows,..} if rows.is_empty()));
        assert_eq!(snap.reader.metrics().indexed_aggregates, 0);
    }
    Ok(())
}
