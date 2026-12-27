//! Offline audit. The answer key and reference queries never enter retrieval.
use super::*;
use oxrdf::{Dataset, GraphName, NamedOrBlankNode, Quad};
use s3graph::spareval::{QueryEvaluator, QueryResults};
use serde_json::Value;
use spargebra::{Query, SparqlParser};
use std::collections::{BTreeMap, BTreeSet};

type Answers = BTreeSet<String>;

// Run the reference query without allowing the planner to fetch more facts.
fn evaluate<'a>(query: &Query, facts: impl Iterator<Item = &'a Fact>) -> Result<Answers> {
    let mut db = Dataset::new();
    for [s, p, o] in facts {
        let quad = Quad::new(
            NamedOrBlankNode::try_from(s.parse::<oxrdf::Term>()?)?,
            p.parse::<oxrdf::NamedNode>()?,
            o.parse::<oxrdf::Term>()?,
            GraphName::DefaultGraph,
        );
        db.insert(quad.as_ref());
    }
    let mut found = Answers::new();
    match QueryEvaluator::new().prepare(query).execute(&db)? {
        QueryResults::Boolean(v) => {
            found.insert(v.to_string());
        }
        QueryResults::Solutions(rows) => {
            for row in rows {
                let row = row?;
                let mut bound = row.values().iter().flatten();
                if let Some(value) = bound.next() {
                    ensure!(bound.next().is_none(), "more than one answer per binding");
                    found.insert(qa_metrics::key(&value.to_string())?);
                }
            }
        }
        _ => anyhow::bail!("expected SELECT or ASK"),
    }
    Ok(found)
}

fn read_rows(path: &Path) -> Result<BTreeMap<String, Value>> {
    let mut by_id = BTreeMap::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        ensure!(
            by_id
                .insert(row["id"].as_str().context("id")?.to_owned(), row)
                .is_none()
        );
    }
    Ok(by_id)
}

fn reference(entry: &Value) -> Result<(Query, bool)> {
    let raw = entry["query"]["sparql"].as_str().context("reference")?;
    let parser = SparqlParser::new();
    if let Ok(q) = parser.clone().parse_query(raw) {
        Ok((q, false))
    } else {
        Ok((parser.parse_query(&qald::repair(raw)?)?, true))
    }
}

pub(crate) fn audit(trace_dir: &Path, output: &Path) -> Result<()> {
    let anchor: Anchor = serde_json::from_slice(&fs::read(trace_dir.join("data/pin.json"))?)?;
    let hash = digest(Path::new(INPUT))?;
    let reference_data = qald::data()?;
    let mut trace = read_rows(&trace_dir.join("full.jsonl"))?;
    let mut graded = read_rows(&trace_dir.join("grade/scores.jsonl"))?;
    let mut out = tempfile::NamedTempFile::new_in(".")?;
    for_rank(&anchor, &hash, |index, task, ranks, row, _| {
        let entry = &reference_data[index];
        ensure!(
            entry["id"] == task.id
                && entry["question"]
                    .as_array()
                    .context("question")?
                    .iter()
                    .any(|v| v["language"] == "en" && v["string"] == task.text)
        );
        let plan = trace.remove(&task.id).context("missing trace")?;
        ensure!(
            plan["mode"] == "auto"
                && plan["pin"] == row.catalog
                && plan["candidates"] == row.facts.len()
                && plan["anchors"] == ranks.hits.len()
        );
        let expected = qald::expected(&entry["answers"][0])?;
        ensure!(!expected.is_empty() && row.facts.windows(2).all(|p| p[0] < p[1]));
        let returned = qa_metrics::answers_from_plan(&plan)?;
        let final_grade = qa_metrics::grade_set(&returned, &expected);
        let grade = graded.remove(&task.id).context("missing grade")?;
        for field in ["n", "hits", "exact"] {
            ensure!(
                final_grade[field] == grade["local"][field],
                "grade mismatch {}",
                task.id
            );
        }
        let lexical = shortlist::lexical_winners(task, &row.facts);
        ensure!(lexical.len() == shortlist::WIDTH && row.facts.len() - lexical.len() <= 128);
        let mut mentions = Vec::new();
        for (i, fact) in row.facts.iter().enumerate() {
            for (column, value) in fact.iter().enumerate() {
                let key = qa_metrics::key(value)?;
                if expected.contains(&key) {
                    mentions.push((i, column, key));
                }
            }
        }
        let (query, repaired) = reference(entry)?;
        let run = || -> Result<_> {
            let filtered = evaluate(&query, row.facts.iter())?;
            let top = evaluate(&query, ranks.hits.iter().map(|h| &row.facts[h.position]))?;
            Ok((filtered, top))
        };
        let (filtered, top, reference_error) = match run() {
            Ok((filtered, top)) => (Some(filtered), Some(top), None),
            Err(e) => (None, None, Some(format!("{e:#}"))),
        };
        let record = json!({
            "id":task.id,"text":task.text,"catalog":row.catalog,"frontier":hash,
            "model":ranks.model,"candidates":row.facts.len(),"lexical":lexical,
            "mentions":mentions, "anchors":ranks.hits,"expected":expected,
            "reference":entry["query"]["sparql"],"repaired":repaired,"reference_error":reference_error,
            "reference_on_candidates":filtered, "reference_on_anchors":top,
            "plan":plan["query"],"error":plan["error"],"returned":returned,"grade":final_grade
        });
        writeln!(out, "{record}")?;
        Ok(())
    })?;
    ensure!(trace.is_empty() && graded.is_empty());
    out.persist_noclobber(output)?;
    Ok(())
}

#[test]
fn answer_term_can_appear_in_an_unrelated_fact() -> Result<()> {
    let q = SparqlParser::new().parse_query("SELECT ?x WHERE { <urn:a> <urn:p> ?x }")?;
    let a = ["<urn:a>".into(), "<urn:other>".into(), "<urn:x>".into()];
    let b = ["<urn:a>".into(), "<urn:p>".into(), "<urn:x>".into()];
    assert!(evaluate(&q, [&a].into_iter())?.is_empty());
    assert_eq!(
        evaluate(&q, [&a, &b].into_iter())?,
        Answers::from(["<urn:x>".into()])
    );
    Ok(())
}

// The walker starts from named endpoints. A literal-bound query has no
// corresponding named focus even when the literal occurs in a top hit.
fn direct_focus(query: &Query) -> Option<(String, String, usize)> {
    use spargebra::algebra::GraphPattern as G;
    use spargebra::term::{NamedNodePattern, TermPattern};
    let Query::Select { pattern, .. } = query else {
        return None;
    };
    let mut g = pattern;
    while let G::Distinct { inner } | G::Project { inner, .. } | G::Reduced { inner } = g {
        g = inner;
    }
    let G::Bgp { patterns } = g else { return None };
    let [t] = patterns.as_slice() else {
        return None;
    };
    let NamedNodePattern::NamedNode(predicate) = &t.predicate else {
        return None;
    };
    let (node, column) = match (&t.subject, &t.object) {
        (TermPattern::NamedNode(n), TermPattern::Variable(_)) => (n, 0),
        (TermPattern::Variable(_), TermPattern::NamedNode(n)) => (n, 2),
        _ => return None,
    };
    Some((node.to_string(), predicate.to_string(), column))
}

pub(crate) fn question_coverage(gold: &Path, output: &Path) -> Result<()> {
    let pin: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let hash = digest(Path::new(INPUT))?;
    let data: Value = serde_json::from_slice(&fs::read(gold)?)?;
    let questions = data["questions"].as_array().context("questions")?;
    let mut rows = vec![];
    for_rank(&pin, &hash, |idx, task, rank, row, _| {
        let entry = questions.get(idx).context("missing question")?;
        ensure!(
            entry["id"] == task.id
                && entry["question"]
                    .as_array()
                    .is_some_and(|qs| qs.iter().any(|q| q["language"] == "en"
                        && q["string"]
                            .as_str()
                            .is_some_and(|text| text.trim() == task.text.trim())))
        );
        let expected = qald::expected(&entry["answers"][0])?;
        let iris = !expected.is_empty() && expected.iter().all(|v| v.starts_with('<'));
        let (reference, repaired) = reference(entry)?;
        let focus = direct_focus(&reference);
        let measure = |facts: Vec<&Fact>| {
            let endpoints: BTreeSet<_> = facts.iter().flat_map(|f| [&f[0], &f[2]]).collect();
            let root = focus.as_ref().map(|(node, _, _)| endpoints.contains(node));
            let directed = focus
                .as_ref()
                .map(|(node, pred, col)| facts.iter().any(|f| &f[*col] == node && &f[1] == pred));
            let answers = iris.then(|| expected.iter().filter(|v| endpoints.contains(*v)).count());
            json!({"focus":root,"directed":directed,"answers":answers})
        };
        rows.push(json!({"id": task.id, "repaired":repaired, "expected_iris":iris.then_some(expected.len()),
            "candidates":measure(row.facts.iter().collect()),
            "anchors":measure(rank.hits.iter().map(|h| &row.facts[h.position]).collect())}));
        Ok(())
    })?;
    ensure!(rows.len() == questions.len() && rows.len() == 150);
    let report = json!({"catalog":pin.sha256, "frontier":hash, "seeds":digest(Path::new(OUTPUT))?,
        "gold":digest(gold)?, "rows":rows});
    let mut file = tempfile::NamedTempFile::new_in(output.parent().unwrap_or(Path::new(".")))?;
    serde_json::to_writer_pretty(&mut file, &report)?;
    file.persist_noclobber(output)?;
    Ok(())
}

#[test]
fn only_single_iri_queries_have_a_direct_focus() -> Result<()> {
    for (body, col) in [
        ("<urn:a> <urn:b> ?x", Some(0)),
        ("?x <urn:b> <urn:a>", Some(2)),
        ("?x <urn:b> 'a'", None),
        ("<urn:a> ?x <urn:b>", None),
        ("<urn:a> <urn:b> ?x . ?x <urn:c> ?y", None),
    ] {
        let q =
            SparqlParser::new().parse_query(&format!("SELECT DISTINCT ?x WHERE {{ {body} }}"))?;
        assert_eq!(direct_focus(&q).map(|t| t.2), col);
    }
    Ok(())
}
