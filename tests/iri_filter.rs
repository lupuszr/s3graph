use anyhow::Result;
use s3graph::{
    prepare,
    query::Answer,
    reader::{Policy, ReadLimits, Reader},
    store::Local,
    tx::Database,
    writer,
};
use std::{fs, io::Write};

#[test]
fn iri_filter_uses_the_same_read_budget_as_a_constant() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path();
    let data = path.join("data.nt");
    let mut file = std::io::BufWriter::new(fs::File::create(&data)?);
    for i in 0..8192 {
        writeln!(file, "<urn:person{i}> <urn:born> <urn:city{i}> .")?;
        writeln!(file, "<urn:city{i}> <urn:in> <urn:country> .")?;
    }
    file.flush()?;
    let input = path.join("input");
    let private = path.join("private");
    let nav = path.join("private.nt");
    fs::write(&nav, "<urn:private> <urn:born> <urn:hidden> .\n")?;
    prepare::prepare(&data, &input, "d0")?;
    prepare::prepare(&nav, &private, "d1")?;
    let out = path.join("snapshot");
    writer::from_prepared(
        [(input.as_path(), ""), (private.as_path(), "urn:private")],
        &out,
        Default::default(),
    )?;
    let pin = serde_json::from_slice(&fs::read(out.join("pin.json"))?)?;
    for public_view in [true, false] {
        let open = || -> Result<Reader> {
            let mut reader = Reader::open(
                Box::new(Local(out.clone())),
                &pin,
                Policy {
                    graph_index: !public_view,
                    ..Default::default()
                },
            )?;
            if public_view {
                reader.catalog.graphs.pop();
                reader.catalog.segments.pop();
                reader.catalog.predicate_index = None;
            }
            Ok(reader)
        };
        let direct = open()?;
        let expected = direct.query(
            "SELECT DISTINCT ?city ?country WHERE {
            <urn:person42> <urn:born> ?city . ?city <urn:in> ?country
        } ORDER BY ?city ?country",
        )?;
        assert_eq!(
            expected,
            Answer::Select {
                vars: vec!["city".into(), "country".into()],
                rows: vec![vec![
                    Some("<urn:city42>".into()),
                    Some("<urn:country>".into())
                ]],
            }
        );
        // Start with an empty cache and allow exactly the direct query's I/O.
        let budget = direct.metrics();
        let mut reader = open()?;
        reader.set_read_limits(ReadLimits {
            reads: budget.reads,
            bytes: budget.bytes,
            decoded: budget.decoded,
            ..Default::default()
        });
        let actual = reader
            .query_stream(
                "SELECT DISTINCT ?city ?country WHERE {
            ?person <urn:born> ?city . ?city <urn:in> ?country
            FILTER (?person = <urn:person42>)
        } ORDER BY ?city ?country",
            )?
            .collect()?;
        assert_eq!(actual, expected);
    }
    Ok(())
}

fn fixture(dir: &tempfile::TempDir) -> Result<Database> {
    let db = Database::local(dir.path())?;
    db.update(
        "data",
        r#"INSERT DATA {
        <urn:a> <urn:p> <urn:x>, <urn:y> ; <urn:loop> <urn:a> .
        <urn:b> <urn:p> <urn:x> ; <urn:loop> <urn:a> .
        <urn:a> <urn:n> "01"^^<http://www.w3.org/2001/XMLSchema#integer> .
        <urn:b> <urn:n> 1 .
        GRAPH <urn:a> { <urn:a> <urn:p> <urn:x> }
        GRAPH <urn:b> { <urn:a> <urn:p> <urn:y> }
    }"#,
    )?;
    Ok(db)
}

fn expect(reader: &Reader, query: &str, expected: &[&[&str]]) -> Result<()> {
    let Answer::Select { mut rows, .. } = reader.query(query)? else {
        panic!("expected SELECT");
    };
    let mut want: Vec<Vec<Option<String>>> = expected
        .iter()
        .map(|r| {
            r.iter()
                .map(|s| (!s.is_empty()).then(|| format!("<urn:{s}>")))
                .collect()
        })
        .collect();
    rows.sort();
    want.sort();
    assert_eq!(rows, want, "{query}");
    Ok(())
}

#[test]
fn restored_iris_preserve_projection_repeated_variables_and_bags() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = fixture(&dir)?.snapshot(None)?.reader;
    expect(
        &reader,
        "SELECT ?s WHERE { ?s <urn:p> ?o FILTER (<urn:a> = ?s) }",
        &[&["a"], &["a"]],
    )?;
    expect(
        &reader,
        "SELECT ?s ?p ?o WHERE { ?s ?p ?o FILTER (?s = <urn:a> && sameTerm(?p, <urn:p>) && ?o = <urn:y>) }",
        &[&["a", "p", "y"]],
    )?;
    expect(
        &reader,
        "SELECT * WHERE { ?s <urn:loop> ?s FILTER (?s = <urn:a>) }",
        &[&["a"]],
    )?;
    expect(
        &reader,
        "SELECT ?s WHERE { VALUES ?s { <urn:a> <urn:a> <urn:b> }
            { ?s <urn:p> <urn:x> FILTER (?s = <urn:a>) } }",
        &[&["a"], &["a"]],
    )?;
    expect(
        &reader,
        "SELECT ?s WHERE { ?s <urn:p> ?o FILTER (?s = <urn:a> && ?s = <urn:b>) }",
        &[],
    )?;
    expect(
        &reader,
        "SELECT ?s ?o WHERE { ?s <urn:p> ?o . ?s <urn:loop> ?s
            FILTER (?s = <urn:a> && ?o != <urn:x>) }",
        &[&["a", "y"]],
    )?;
    assert_eq!(
        reader.query("ASK { ?s <urn:p> <urn:y> FILTER (?s = <urn:b>) }")?,
        Answer::Ask(false)
    );
    assert_eq!(
        reader.query(
            "CONSTRUCT { ?s <urn:copy> ?o } WHERE {
            ?s <urn:p> ?o FILTER (?s = <urn:b>)
        }"
        )?,
        reader.query("CONSTRUCT { <urn:b> <urn:copy> ?o } WHERE { <urn:b> <urn:p> ?o }")?
    );
    Ok(())
}

#[test]
fn filters_stay_in_their_graph_and_solution_scope() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = fixture(&dir)?.snapshot(None)?.reader;
    expect(
        &reader,
        "SELECT ?s ?o WHERE {
            { ?s <urn:p> ?o FILTER (?s = <urn:b>) }
            UNION { ?s <urn:p> <urn:y> }
        }",
        &[&["b", "x"], &["a", ""]],
    )?;
    expect(
        &reader,
        "SELECT ?s ?o WHERE { VALUES ?s { <urn:a> <urn:b> }
            OPTIONAL { ?s <urn:p> ?o FILTER (?s = <urn:b>) }
        }",
        &[&["a", ""], &["b", "x"]],
    )?;
    expect(
        &reader,
        "SELECT ?s WHERE { ?s <urn:p> <urn:x>
            OPTIONAL { ?s <urn:p> ?o } FILTER (?o = <urn:y>)
        }",
        &[&["a"]],
    )?;
    expect(
        &reader,
        "SELECT ?g ?o WHERE { GRAPH ?g { ?g <urn:p> ?o FILTER (?g = <urn:a>) } }",
        &[&["a", "x"]],
    )?;
    expect(
        &reader,
        "SELECT ?s WHERE { { SELECT ?s WHERE { ?s <urn:p> <urn:x> } ORDER BY ?s LIMIT 1 }
            FILTER (?s = <urn:b>) }",
        &[],
    )?;
    expect(
        &reader,
        "SELECT ?s WHERE { ?s <urn:p> <urn:x> FILTER (?unbound = <urn:a>) }",
        &[],
    )?;
    Ok(())
}

#[test]
fn value_equality_and_disjunction_do_not_imply_one_rdf_term() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = fixture(&dir)?.snapshot(None)?.reader;
    expect(
        &reader,
        "SELECT ?s WHERE { ?s <urn:n> ?n FILTER (?n = 1) }",
        &[&["a"], &["b"]],
    )?;
    expect(
        &reader,
        "SELECT ?s WHERE { ?s <urn:n> ?n FILTER (sameTerm(?n, 1)) }",
        &[&["b"]],
    )?;
    expect(
        &reader,
        "SELECT ?s WHERE { ?s <urn:p> <urn:x> FILTER (?s = <urn:a> || ?s = <urn:b>) }",
        &[&["a"], &["b"]],
    )?;
    Ok(())
}
