use super::*;
use oxrdf::Term;
use regex::Regex;
use s3graph::{query::Answer, reader::Reader, store::Local};
use serde_json::{Value, json};
use spargebra::SparqlParser;
use std::str::FromStr;
use std::{collections::BTreeSet, io::Write, time::Instant};

// Expand the undeclared DBpedia/Virtuoso prefixes and translate non-standard
// projection syntax. Keep the reference text whenever it parses as shipped.
pub(super) fn repair(input: &str) -> Result<String> {
    let mut s = String::new();
    for (key, uri) in [
        ("dbo", "http://dbpedia.org/ontology/"),
        ("dbp", "http://dbpedia.org/property/"),
        ("res", "http://dbpedia.org/resource/"),
        ("dbr", "http://dbpedia.org/resource/"),
        ("dct", "http://purl.org/dc/terms/"),
        ("dbc", "http://dbpedia.org/resource/Category:"),
        ("xsd", "http://www.w3.org/2001/XMLSchema#"),
        ("yago", "http://dbpedia.org/class/yago/"),
        ("foaf", "http://xmlns.com/foaf/0.1/"),
    ] {
        s.push_str(&format!("PREFIX {key}: <{uri}>\n"));
    }
    let q = Regex::new(r"(?i)Count\((\?\w+)\) as (\?\w+)")?.replace_all(input, "(COUNT($1) AS $2)");
    let q = Regex::new(r"COUNT\(DISTINCT (\?\w+) AS \?\w+\)")?
        .replace_all(&q, "(COUNT(DISTINCT $1) AS ?answer)");
    let q =
        Regex::new(r"DISTINCT (xsd:date\(\?\w+\))")?.replace_all(&q, "DISTINCT ($1 AS ?answer)");
    s.push_str(&q.replace(
        "ORDER BY DESC(COUNT(?x))",
        "GROUP BY ?uri ORDER BY DESC(COUNT(?x))",
    ));
    Ok(s)
}
pub(super) fn data() -> Result<Vec<Value>> {
    let mut source: Value = serde_json::from_slice(&fs::read("qald-test.json")?)?;
    let questions = source["questions"].as_array_mut().context("questions")?;
    ensure!(questions.len() == 150);
    Ok(std::mem::take(questions))
}
pub fn prepare() -> Result<()> {
    let mut output = fs::File::create("questions.jsonl")?;
    for entry in data()? {
        let input = entry["query"]["sparql"].as_str().context("query")?;
        let raw = SparqlParser::new().parse_query(input).is_ok();
        let sparql = if raw {
            input.to_owned()
        } else {
            repair(input)?
        };
        SparqlParser::new()
            .parse_query(&sparql)
            .with_context(|| sparql.clone())?;
        writeln!(
            output,
            "{}",
            json!({"id":entry["id"],"raw":raw,"sparql":sparql})
        )?;
    }
    Ok(())
}
pub fn validate() -> Result<()> {
    let mut clean = std::io::BufWriter::new(fs::File::create("valid.nt")?);
    let mut rejected = 0;
    let nt = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples);
    for line in BufReader::new(fs::File::open("slice.nt")?).lines() {
        let line = line?;
        if line.ends_with("^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString> .")
            && nt
                .clone()
                .for_slice(line.as_bytes())
                .next()
                .is_some_and(|r| r.is_err())
        {
            rejected += 1;
        } else {
            writeln!(clean, "{line}")?;
        }
    }
    clean.flush()?;
    eprintln!("{rejected} invalid langString literals excluded");
    Ok(())
}
pub(super) fn expected(a: &Value) -> Result<BTreeSet<String>> {
    if let Some(v) = a["boolean"].as_bool() {
        return Ok(BTreeSet::from([v.to_string()]));
    }
    let mut values = BTreeSet::new();
    for row in a["results"]["bindings"].as_array().context("bindings")? {
        let row = row.as_object().context("binding")?;
        ensure!(row.len() == 1);
        let term = row.values().next().unwrap();
        let v = term["value"].as_str().context("value")?;
        values.insert(match term["type"].as_str() {
            Some("uri") => format!("<{v}>"),
            Some("literal") => format!("literal:{v}"),
            _ => anyhow::bail!("unknown result term"),
        });
    }
    Ok(values)
}
fn actual(a: Answer) -> Result<BTreeSet<String>> {
    match a {
        Answer::Ask(v) => Ok(BTreeSet::from([v.to_string()])),
        Answer::Select { rows, .. } => {
            let mut values = BTreeSet::new();
            for row in rows {
                let mut bound = row.into_iter().flatten();
                let Some(v) = bound.next() else { continue };
                ensure!(
                    bound.next().is_none(),
                    "expected at most one bound answer per row"
                );
                values.insert(match Term::from_str(&v)? {
                    Term::Literal(l) => format!("literal:{}", l.value()),
                    _ => v,
                });
            }
            Ok(values)
        }
        _ => anyhow::bail!("unexpected answer"),
    }
}
pub fn evaluate() -> Result<()> {
    let anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let mut rd = Reader::open(Box::new(Local("data".into())), &anchor, Default::default())?;
    let mut report = fs::File::create("qald.jsonl")?;
    let mut detail = fs::File::create("qald-answers.jsonl")?;
    let questions = fs::read_to_string("questions.jsonl")?;
    ensure!(questions.lines().count() == 150);
    for (entry, line) in data()?.iter().zip(questions.lines()) {
        let q: Value = serde_json::from_str(line)?;
        ensure!(q["id"] == entry["id"]);
        let gold = expected(&entry["answers"][0])?;
        rd.replay();
        let now = Instant::now();
        let result = rd.query(q["sparql"].as_str().context("sparql")?);
        let us = now.elapsed().as_micros();
        let stats = rd.metrics();
        let (answer, error) = match result.and_then(actual) {
            Ok(rows) => (rows, None),
            Err(e) => (BTreeSet::new(), Some(format!("{e:#}"))),
        };
        writeln!(
            detail,
            "{}",
            json!({"id":entry["id"],"values":answer,"error":error})
        )?;
        let equal = answer == gold && error.is_none();
        let common = gold.intersection(&answer).count();
        let f1 = if equal {
            1.
        } else if common == 0 {
            0.
        } else {
            2. * common as f64 / (gold.len() + answer.len()) as f64
        };
        let diff = |a: &BTreeSet<String>, b: &BTreeSet<String>| {
            a.difference(b).take(2).cloned().collect::<Vec<_>>()
        };
        writeln!(
            report,
            "{}",
            json!({
                "id": entry["id"], "raw": q["raw"], "us": us, "expected": gold.len(),
                "actual": answer.len(), "tp": common, "exact": equal, "f1": f1,
                "error": error, "missing": diff(&gold, &answer), "extra": diff(&answer, &gold),
                "reads": stats.reads, "bytes": stats.bytes
            })
        )?;
    }
    Ok(())
}

#[test]
fn unbound_columns_do_not_hide_answers() -> Result<()> {
    let answer = Answer::Select {
        vars: vec!["uri".into(), "unused".into()],
        rows: vec![vec![Some("<urn:answer>".into()), None]],
    };
    assert_eq!(
        actual(answer)?,
        BTreeSet::from(["<urn:answer>".to_string()])
    );
    Ok(())
}
