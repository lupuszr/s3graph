use anyhow::Result;
use s3graph::{query::Answer, tx::Database};

const SIMPLE: &str = "SELECT * WHERE {
    ?first <urn:price> ?low .
    ?second <urn:price> ?high .
    FILTER NOT EXISTS {
        ?candidate <urn:price> ?middle .
        FILTER(?high > ?middle && ?middle > ?low)
    }
    FILTER(?high > ?low)
}";

fn compare(db: &Database, query: &str, joins: u64, fallbacks: u64) -> Result<Answer> {
    let prepared = db.prepare_query(None, query, false)?;
    let mut baseline = db.snapshot(Some(prepared.version))?;
    baseline.reader.policy.adaptive_joins = false;
    // Compare multisets for unordered SELECTs. The two spellings of integer
    // one compare equal numerically but must both survive projection.
    let normalize = |mut answer: Answer| {
        if !query.contains("ORDER BY")
            && let Answer::Select { rows, .. } = &mut answer
        {
            rows.sort();
        }
        answer
    };
    let result = normalize(prepared.execute()?);
    assert_eq!(result, normalize(baseline.query(query)?), "{query}");
    let metrics = prepared.metrics();
    let enabled = u64::from(cfg!(feature = "lateral"));
    assert_eq!(metrics.successor_joins, joins * enabled, "{query}");
    assert_eq!(metrics.successor_fallbacks, fallbacks * enabled, "{query}");
    Ok(result)
}

#[test]
fn consecutive_values_keep_ties_and_scope_on_a_pinned_graph() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("initial", r#"PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
        INSERT DATA {
            GRAPH <urn:g> {
                <urn:line> <urn:on> true .
                <urn:a> <urn:time> "2025-01-01T00:00:00Z"^^xsd:dateTime ; <urn:line> <urn:line> .
                <urn:b> <urn:time> "2025-01-01T01:00:00+01:00"^^xsd:dateTime ; <urn:line> <urn:line> .
                <urn:c> <urn:time> "2025-01-01T00:00:01.290Z"^^xsd:dateTime ; <urn:line> <urn:line> .
                <urn:d> <urn:time> "2025-01-01T01:00:01.29+01:00"^^xsd:dateTime ; <urn:line> <urn:line> .
                <urn:e> <urn:time> "2025-01-01T00:00:02Z"^^xsd:dateTime ; <urn:line> <urn:line> .
                <urn:skip> <urn:time> "2025-01-01T00:00:01Z"^^xsd:dateTime .
                <urn:other> <urn:on> true .
                <urn:f> <urn:time> 3.2, 3.4 ; <urn:line> <urn:other> .
            }
            GRAPH <urn:h> {
                <urn:line> <urn:on> true .
                <urn:x> <urn:time> "1" ; <urn:line> <urn:line> .
                <urn:y> <urn:time> "2" ; <urn:line> <urn:line> .
            }
        }"#)?;
    let body = r#" WHERE {
        GRAPH ?g {
            ?line <urn:on> true .
            ?x <urn:line> ?line ; <urn:time> ?t .
            ?y <urn:time> ?u ; <urn:line> ?line .
        }
        FILTER(?t < ?u)
        FILTER NOT EXISTS {
            GRAPH ?g { ?z <urn:time> ?v ; <urn:line> ?line }
            FILTER(?t < ?v && ?v < ?u)
        }
    }"#;
    let select = format!("SELECT ?g ?line ?x ?y ?u ?z {body} ORDER BY ?g ?line ?x ?y");
    let Answer::Select { rows, .. } = compare(&db, &select, 1, 0)? else {
        panic!()
    };
    assert_eq!(rows.len(), 8);
    assert!(rows.iter().all(|row| row[5].is_none()));
    assert!(
        rows.iter()
            .any(|row| row[4].as_ref().unwrap().contains(".290Z"))
    );
    let construct = format!("CONSTRUCT {{ ?x <urn:next> ?y . ?z <urn:hidden> ?v }} {body}");
    let pinned = db.prepare_query(None, &construct, false)?;
    db.update(
        "mask",
        "DELETE DATA { GRAPH <urn:g> { <urn:c> <urn:line> <urn:line> } }",
    )?;
    let Answer::Graph(old) = pinned.execute()? else {
        panic!()
    };
    assert_eq!(old.len(), 8);
    let Answer::Graph(new) = compare(&db, &construct, 1, 0)? else {
        panic!()
    };
    assert_eq!(new.len(), 5);
    assert!(!new.iter().any(|s| s.contains("<urn:c>")));
    let fixed = select.replace("GRAPH ?g", "GRAPH <urn:g>");
    compare(&db, &fixed, 1, 0)?;
    Ok(())
}

#[test]
fn strict_order_survives_reversed_comparisons_and_preserves_bag_semantics() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "ints",
        r#"INSERT DATA {
        <urn:a> <urn:price> "01"^^<http://www.w3.org/2001/XMLSchema#integer>, 1 .
        <urn:b> <urn:price> 2, 7 .
        <urn:c> <urn:price> 2 .
    }"#,
    )?;
    let Answer::Select { vars, rows } = compare(&db, SIMPLE, 1, 0)? else {
        panic!()
    };
    assert_eq!(vars.len(), 4);
    assert_eq!(rows.len(), 6);
    let projected = SIMPLE.replace("SELECT *", "SELECT ?first ?second");
    let Answer::Select { rows, .. } = compare(&db, &projected, 1, 0)? else {
        panic!()
    };
    assert_eq!(rows[0], rows[1]);
    for different in [
        SIMPLE.replace("?high > ?low", "?high >= ?low"),
        SIMPLE.replace("?middle > ?low", "?middle >= ?low"),
        SIMPLE.replace("?candidate <urn:price>", "?candidate <urn:other>"),
        SIMPLE.replace(
            "?candidate <urn:price> ?middle",
            "GRAPH <urn:g> { ?candidate <urn:price> ?middle }",
        ),
        SIMPLE.replace("?candidate", "?first"),
        SIMPLE.replace("?second <urn:price>", "?first <urn:price>"),
        SIMPLE.replace("WHERE", "FROM <urn:g> WHERE"),
        SIMPLE.replace(
            "?first <urn:price>",
            "?first <urn:tag> ?tag . ?first <urn:price>",
        ),
        SIMPLE.replace("FILTER(?high > ?low)", "FILTER(?high > ?low && ?low != 1)"),
    ] {
        compare(&db, &different, 0, 0)?;
    }
    Ok(())
}

#[test]
fn unsupported_terms_fall_back_before_emitting_any_bindings() -> Result<()> {
    for extra in [
        r#"<urn:c> <urn:price> "unknown""#,
        "_:a <urn:price> 3",
        r#"<urn:c> <urn:price> "NaN"^^<http://www.w3.org/2001/XMLSchema#double>"#,
    ] {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        db.update(
            "mixed",
            &format!("INSERT DATA {{ <urn:a> <urn:price> 1 . <urn:b> <urn:price> 2 . {extra} }}"),
        )?;
        compare(&db, SIMPLE, 0, 1)?;
    }
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "zones",
        r#"PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
        INSERT DATA {
            <urn:a> <urn:price> "2025-01-01T00:00:00Z"^^xsd:dateTime .
            <urn:b> <urn:price> "2025-01-01T00:01:00"^^xsd:dateTime .
        }"#,
    )?;
    compare(&db, SIMPLE, 0, 1)?;
    Ok(())
}

#[test]
fn wide_keys_exhaust_the_staging_budget_without_truncating_results() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    // Two prices times 48 independent keys charge more than 32 MiB
    // while keeping the actual fixture and projected answer small.
    let keys = (0..48)
        .map(|i| format!("<urn:key{i}> <urn:flag> true . "))
        .collect::<String>();
    let payload = "x".repeat(48 * 1024);
    db.update(
        "wide",
        &format!(
            r#"INSERT DATA {{
        <urn:a> <urn:price> 1 . <urn:b> <urn:price> 2 .
        <urn:fixed> <urn:label> "{payload}" . {keys}
    }}"#
        ),
    )?;
    let query = SIMPLE.replace(
        "SELECT * WHERE {",
        "SELECT ?first ?second WHERE {
        <urn:fixed> <urn:label> ?label . ?key <urn:flag> true .",
    );
    let Answer::Select { rows, .. } = compare(&db, &query, 0, 1)? else {
        panic!()
    };
    assert_eq!(rows.len(), 48);
    Ok(())
}
