//! The numbered cases follow evidence/compare50. Query validation runs outside timing.
use super::*;
pub struct Case {
    pub id: u32,
    pub jobs: Vec<Vec<Job>>,
    pub check: Option<Job>,
}
fn read(id: u32, query: impl Into<Bytes>, n: usize) -> Case {
    Case {
        id,
        jobs: vec![vec![Job::select(query); n]],
        check: None,
    }
}
fn write(id: u32, jobs: Vec<Job>, check: &str) -> Case {
    Case {
        id,
        jobs: vec![jobs],
        check: Some(Job::select(check.to_owned())),
    }
}
pub fn agents(waves: Vec<Vec<Job>>) -> Vec<Case> {
    let mut cases = vec![
        Case {
            id: 1,
            jobs: waves,
            check: Some(Job::select(COUNT)),
        },
        read(2, COUNT, 8),
        read(3, COUNT.replace("COUNT(*)", "COUNT(?s)"), 8),
        read(4, BY_P, 1),
        read(5, TYPES, 1),
        read(6, ALL, 1),
    ];
    for (id, select, pattern, suffix) in [
        (7, "(COUNT(DISTINCT ?s) AS ?n)", "?s ?p ?o", ""),
        (
            8,
            "?s (COUNT(*) AS ?n)",
            "?s ?p ?o",
            "GROUP BY ?s ORDER BY DESC(?n) ?s LIMIT 100",
        ),
        (9, "(COUNT(*) AS ?n)", "?s ?p ?o FILTER(isLiteral(?o))", ""),
        (10, "DISTINCT ?p", "?s ?p ?o FILTER(isIRI(?o))", ""),
    ] {
        cases.push(read(id,format!("SELECT {select} WHERE {{ GRAPH <did:dkg:context-graph:agents> {{ {pattern} }} }} {suffix}"),1));
    }
    cases
}
pub fn updates() -> Vec<Case> {
    use std::fmt::Write;
    let main = "SELECT ?s ?p ?o WHERE { GRAPH <urn:main> { ?s ?p ?o } }";
    let side = "SELECT ?s ?p ?o WHERE { GRAPH <urn:side> { ?s ?p ?o } }";
    let mut input = String::new();
    for x in 0..6000 {
        for (p, o) in [
            ("next", format!("<urn:s{}>", (x + 1) % 6000)),
            ("team", format!("<urn:t{}>", x % 60)),
            (
                "value",
                format!("\"{x}\"^^<http://www.w3.org/2001/XMLSchema#integer>"),
            ),
        ] {
            writeln!(input, "<urn:s{x}> <urn:{p}> {o} <urn:main> .").unwrap();
        }
        if x % 3 == 0 {
            writeln!(input, "<urn:s{x}> <urn:label> \"item {x}\"@en <urn:main> .").unwrap();
        }
    }
    let inserts = |overlap: bool| {
        (0..8)
            .map(|i| {
                let mut text = "INSERT DATA {GRAPH <urn:main> {".to_owned();
                for x in 500 * i..500 * i + 500 {
                    write!(text, "<urn:s{x}> <urn:next> <urn:s{}> .", (x + 1) % 6000).unwrap();
                }
                if overlap {
                    for x in 500 * i..500 * i + 500 {
                        write!(text, "<urn:s{x}> <urn:rank> {x} .").unwrap();
                    }
                }
                Job::update(text + "}}")
            })
            .collect()
    };
    let mut mixed = vec![
        Job::select(
            "SELECT ?s ?v WHERE { GRAPH <urn:main> { ?s <urn:value> ?v FILTER(?v < 50) } }"
        );
        4
    ];
    for i in 0..4 {
        let mut text = "INSERT DATA {GRAPH <urn:side> {".to_owned();
        for x in 250 * i..250 * i + 250 {
            write!(text, "<urn:s{x}> <urn:flag> true .").unwrap();
        }
        mixed.push(Job::update(text + "}}"));
    }
    let mut delete = "DELETE DATA {GRAPH <urn:main> {".to_owned();
    for x in 0..500 {
        write!(delete, "<urn:s{x}> <urn:rank> {x} .").unwrap();
    }
    vec![
        write(36, vec![Job::nq(input)], main),
        write(37, inserts(false), main),
        write(38, inserts(true), main),
        write(39, mixed, side),
        write(40, vec![Job::update(delete + "}}")], main),
        write(
            41,
            vec![Job::update(
                "DELETE { GRAPH <urn:main> { ?s <urn:value> ?v } }
                  INSERT { GRAPH <urn:main> { ?s <urn:value> ?n } }
                  WHERE { GRAPH <urn:main> { ?s <urn:value> ?v FILTER(?v < 500) }
                          BIND(?v + 10000 AS ?n) }",
            )],
            main,
        ),
        read(
            42,
            "SELECT ?s ?z WHERE {GRAPH <urn:main> {?s <urn:next>/<urn:next> ?z}}",
            1,
        ),
        read(
            43,
            "SELECT ?s ?label WHERE {GRAPH <urn:main> {VALUES ?team {<urn:t2> <urn:t3>} ?s <urn:team> ?team OPTIONAL {?s <urn:label> ?label}}}",
            1,
        ),
        read(
            44,
            "SELECT ?s WHERE {GRAPH <urn:main> {{?s <urn:team> <urn:t6>} UNION {?s <urn:team> <urn:t7>}}}",
            1,
        ),
        read(
            45,
            "SELECT ?s WHERE {GRAPH <urn:main> {?s <urn:value> ?v MINUS {?s <urn:rank> ?r}}}",
            1,
        ),
        read(
            46,
            "SELECT ?s ?v WHERE {GRAPH <urn:main> {?s <urn:value> ?v} GRAPH <urn:side> {?s <urn:flag> true}}",
            1,
        ),
        read(
            47,
            "SELECT ?t (SUM(?v) AS ?total) (MIN(?v) AS ?min) WHERE {GRAPH <urn:main> {?s <urn:team> ?t . ?s <urn:value> ?v}} GROUP BY ?t",
            1,
        ),
        write(48, vec![Job::update("CLEAR GRAPH <urn:side>")], side),
        write(
            49,
            vec![Job::update(
                "DELETE WHERE {GRAPH <urn:main> {?s <urn:label> ?label}}",
            )],
            main,
        ),
        read(50, "SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } }", 1),
    ]
}
pub fn pins(case: &str) -> Result<BTreeMap<u32, Value>> {
    let mut rows = BTreeMap::new();
    for engine in ["rustfs", "oxigraph"] {
        let path = repo().join(format!("evidence/compare50/1-{case}-{engine}.jsonl.gz"));
        for line in BufReader::new(flate2::read::GzDecoder::new(File::open(path)?)).lines() {
            let data: Value = serde_json::from_str(&line?)?;
            if let Some(i) = data["id"].as_u64()
                && let Some(old) = rows.insert(i as u32, data.clone())
            {
                ensure!(
                    old["answers"] == data["answers"],
                    "references disagree in case {i}"
                );
            }
        }
    }
    Ok(rows)
}
pub fn run_cases(
    server: &Server,
    cases: Vec<Case>,
    pins: &BTreeMap<u32, Value>,
    records: &mut Vec<Value>,
) -> Result<()> {
    for case in cases {
        let pin = &pins[&case.id];
        let (mut data, mut row) = timed(server, &case.jobs, true)?;
        if let Some(check) = case.check {
            data.push(server.one(&check)?);
        }
        let answers = data
            .iter()
            .map(|raw| binding(raw, matches!(case.id, 6 | 106)))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            pin["answers"] == json!(answers),
            "case {} mismatch: {answers:?}",
            case.id
        );
        row["id"] = case.id.into();
        row["name"] = pin["label"].clone();
        row["answers"] = answers.into();
        records.push(row);
    }
    Ok(())
}
