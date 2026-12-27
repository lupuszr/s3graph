//! Read gold answers only after the retrieval stage has written ranked facts.
//! No selection or ranking logic in this module consults reference SPARQL.
use super::*;
use oxrdf::Term;
use serde_json::{Value, json};
use shortlist::{Candidate, Question};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    str::FromStr,
};
type Fact = [String; 3];
const MODES: [&str; 4] = ["lexical", "all", "grounded", "masked"];

pub fn export() -> Result<()> {
    let tasks = qald::data()?
        .iter()
        .map(|q| {
            let text = q["question"]
                .as_array()
                .context("languages")?
                .iter()
                .find(|v| v["language"] == "en")
                .context("missing English")?;
            Ok(Question {
                id: q["id"].as_str().context("id")?.into(),
                text: text["string"].as_str().context("text")?.into(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    fs::write("english.json", serde_json::to_vec_pretty(&tasks)?)?;
    Ok(())
}

pub(super) fn key(v: &str) -> Result<String> {
    Ok(match Term::from_str(v)? {
        Term::Literal(l) => format!("literal:{}", l.value()),
        t => t.to_string(),
    })
}

// Guess a single answer from an anchor, without seeing its target type.
// A stronger mention of the object suggests an inverse question.
fn predict(question: &str, t: &Fact) -> Result<String> {
    let reverse = shortlist::overlap(question, &t[2]) > shortlist::overlap(question, &t[0]);
    key(if reverse { &t[0] } else { &t[2] })
}

fn metrics(q: &str, facts: &[Fact], gold: &BTreeSet<String>) -> Result<Value> {
    let guesses = facts
        .iter()
        .take(10)
        .map(|t| predict(q, t))
        .collect::<Result<Vec<_>>>()?;
    score_guesses(facts, &guesses, gold)
}
fn score_guesses(facts: &[Fact], guesses: &[String], gold: &BTreeSet<String>) -> Result<Value> {
    let mut endpoints = vec![];
    for t in facts.iter().take(10) {
        endpoints.push([key(&t[0])?, key(&t[2])?]);
    }
    let contains = |n| endpoints.iter().take(n).flatten().any(|e| gold.contains(e));
    let hit = |n| guesses.iter().take(n).any(|e| gold.contains(e));
    let full = |n| {
        gold.iter()
            .all(|e| endpoints.iter().take(n).flatten().any(|v| e == v))
    };
    Ok(json!({
    "first":guesses.first(),"top":facts.first(),
    "answer1":hit(1),"answer5":hit(5),"answer10":hit(10),
    "exact1":gold.len()==1&&hit(1),
    "endpoint1":contains(1),"endpoint5":contains(5),"endpoint10":contains(10),
    "complete_evidence10":full(10)
    }))
}
fn label(entry: &Value) -> Result<&'static str> {
    use spargebra::{Query, SparqlParser, algebra::GraphPattern as G};
    let raw = entry["query"]["sparql"]
        .as_str()
        .context("reference query")?;
    let query = SparqlParser::new()
        .parse_query(raw)
        .or_else(|_| -> Result<_> { Ok(SparqlParser::new().parse_query(&qald::repair(raw)?)?) })?;
    let Query::Select { pattern, .. } = query else {
        return Ok("ask");
    };
    let mut g = &pattern;
    while let G::Distinct { inner } | G::Project { inner, .. } | G::Reduced { inner } = g {
        g = inner;
    }
    Ok(if matches!(g,G::Bgp{patterns} if patterns.len()==1) {
        "single_pattern"
    } else {
        "other_select"
    })
}

fn summary(rows: &[&Value]) -> Value {
    let mut sum = json!({"n":rows.len()});
    for key in ["pool_any", "pool_all", "shortlist_any"] {
        sum[key] = json!(rows.iter().filter(|x| x[key] == true).count());
    }
    for mode in MODES {
        for name in [
            "endpoint1",
            "endpoint5",
            "endpoint10",
            "answer1",
            "answer5",
            "answer10",
            "exact1",
            "complete_evidence10",
        ] {
            sum[mode][name] = json!(rows.iter().filter(|x| x[mode][name] == true).count());
        }
        let mut times = rows
            .iter()
            .filter_map(|x| x[mode]["us"].as_u64())
            .collect::<Vec<_>>();
        if !times.is_empty() {
            times.sort_unstable();
            sum[mode]["median_us"] = json!(times[(times.len() - 1) / 2]);
            sum[mode]["p95_us"] = json!(times[(times.len() * 95).div_ceil(100) - 1]);
        }
    }
    sum
}
pub fn evaluate(path: &str) -> Result<()> {
    let tasks = shortlist::tasks()?;
    let ranked: BTreeMap<String, Vec<Candidate>> =
        serde_json::from_slice(&fs::read("lexical.json")?)?;
    let index: Value = serde_json::from_slice(&fs::read("index.json")?)?;
    let scopes: Option<BTreeMap<String, BTreeSet<Fact>>> = if index["graphs"] == 150 {
        Some(serde_json::from_slice(&fs::read("candidates.json")?)?)
    } else {
        None
    };
    let mut result = BTreeMap::new();
    for l in fs::read_to_string("retrieved.jsonl")?.lines() {
        let x: Value = serde_json::from_str(l)?;
        let pair = (
            x["id"].as_str().context("id")?.to_string(),
            x["mode"].as_str().context("mode")?.to_string(),
        );
        ensure!(result.insert(pair, x).is_none(), "duplicate retrieval row");
    }
    ensure!(result.len() == 450 && ranked.len() == 150);
    let mut pool = BTreeSet::new();
    let mut pairs = BTreeSet::new();
    scan("pool.nt", |s, p, o| {
        pool.insert(key(s)?);
        pool.insert(key(o)?);
        pairs.insert([s.to_owned(), p.to_owned(), o.to_owned()]);
        Ok(())
    })?;
    let source: Value = serde_json::from_slice(&fs::read(path)?)?;
    let raw = source["questions"].as_array().context("gold")?;
    ensure!(raw.len() == tasks.len());
    let mut records = vec![];
    let mut report = fs::File::create("search-scores.jsonl")?;
    for (task, entry) in tasks.iter().zip(raw) {
        let id = &task.id;
        ensure!(
            entry["id"] == *id
                && entry["question"]
                    .as_array()
                    .context("languages")?
                    .iter()
                    .any(|x| x["language"] == "en" && x["string"] == task.text)
        );
        let gold = qald::expected(&entry["answers"][0])?;
        ensure!(!gold.is_empty());
        let own: Vec<_> = ranked[id].iter().map(|x| x.triple.clone()).collect();
        let mut own_hit = false;
        for t in &own {
            own_hit |= gold.contains(&key(&t[0])?) || gold.contains(&key(&t[2])?)
        }
        let allowed = if let Some(scopes) = &scopes {
            let scope = scopes.get(id).context("no candidate set")?;
            ensure!(scope.is_subset(&pairs) && own.iter().all(|t| scope.contains(t)));
            scope
        } else {
            &pairs
        };
        let local;
        let terms = if scopes.is_some() {
            local = allowed
                .iter()
                .flat_map(|t| [key(&t[0]), key(&t[2])])
                .collect::<Result<BTreeSet<_>>>()?;
            &local
        } else {
            &pool
        };
        let mut rec = json!({
            "id":id,"question":task.text,"shape":label(entry)?,"type":entry["answertype"],
            "answers":gold.len(),"sample":gold.iter().take(2).collect::<Vec<_>>(),
            "candidates":allowed.len(),
            "pool_any":gold.iter().any(|e|terms.contains(e)),"pool_all":gold.is_subset(terms),
            "shortlist_any":own_hit,"lexical":metrics(&task.text,&own,&gold)?
        });
        for mode in &MODES[1..] {
            let row = result
                .get(&(id.clone(), mode.to_string()))
                .context("missing retrieval run")?;
            let facts = row["hits"]
                .as_array()
                .context("rows")?
                .iter()
                .map(|x| -> Result<Fact> {
                    let field =
                        |i: usize| x[i].as_str().map(str::to_owned).context("unbound result");
                    let t = [field(0)?, field(1)?, field(2)?];
                    ensure!(allowed.contains(&t), "returned an unasserted triple");
                    Ok(t)
                })
                .collect::<Result<Vec<_>>>()?;
            rec[*mode] = metrics(&task.text, &facts, &gold)?;
            for k in ["us", "cosines", "linked", "masked"] {
                rec[*mode][k] = row[k].clone();
            }
        }
        writeln!(report, "{}", rec)?;
        records.push(rec);
    }
    let rows = records.iter().collect::<Vec<_>>();
    let mut all = json!({"all":summary(&rows),"index":index});
    for shape in ["single_pattern", "other_select", "ask"] {
        let group = records
            .iter()
            .filter(|x| x["shape"] == shape)
            .collect::<Vec<_>>();
        all[shape] = summary(&group);
    }
    let subset = records
        .iter()
        .filter(|x| x["answers"] == 1)
        .collect::<Vec<_>>();
    all["single_answer"] = summary(&subset);
    println!("{}", all["all"]);
    fs::write("search-summary.json", serde_json::to_vec_pretty(&all)?)?;
    Ok(())
}

#[test]
fn reverse_and_forward() -> Result<()> {
    let fact = [
        "<urn:test/Anna>".into(),
        "<urn:worksAt>".into(),
        "<urn:test/Factory>".into(),
    ];
    assert_eq!(predict("Where does Anna work?", &fact)?, fact[2]);
    assert_eq!(predict("Who works at the Factory?", &fact)?, fact[0]);
    let gold = BTreeSet::from([fact[2].clone(), "<urn:Second>".into()]);
    let m = metrics("Where does Anna work?", &[fact], &gold)?;
    ensure!(m["answer1"] == true && m["exact1"] == false && m["complete_evidence10"] == false);
    Ok(())
}

/// Grade both the original endpoint heuristic and the direction carried by
/// vec:next. A path can change the chosen answer even when neither fact changes.
pub fn follow(reference: &str, trace: &str, dir: &Path) -> Result<()> {
    use sha2::{Digest, Sha256};
    const RUNS: [&str; 3] = ["base", "local", "expanded"];
    let tasks = shortlist::tasks()?;
    let input: Value = serde_json::from_slice(&fs::read(reference)?)?;
    let candidates: BTreeMap<String, BTreeSet<Fact>> =
        serde_json::from_slice(&fs::read("isolated/candidates.json")?)?;
    let mut traces = BTreeMap::new();
    for line in fs::read_to_string(trace)?.lines() {
        let r: Value = serde_json::from_str(line)?;
        let k = (
            r["id"].as_str().context("id")?.to_owned(),
            r["mode"].as_str().context("mode")?.to_owned(),
        );
        ensure!(traces.insert(k, r).is_none());
    }
    ensure!(traces.len() == tasks.len() * RUNS.len());
    let frozen: BTreeMap<_, _> = fs::read_to_string("isolated/retrieved.jsonl")?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|r| r["mode"] == "masked")
        .map(|r| {
            Ok((
                r["id"].as_str().context("id")?.to_owned(),
                r["hits"].clone(),
            ))
        })
        .collect::<Result<_>>()?;
    let mut records = vec![];
    for (i, task) in tasks.iter().enumerate() {
        let q = &input["questions"][i];
        let id = &task.id;
        ensure!(
            q["id"] == *id
                && q["question"]
                    .as_array()
                    .context("question")?
                    .iter()
                    .any(|v| v["language"] == "en" && v["string"] == task.text)
        );
        let gold = qald::expected(&q["answers"][0])?;
        let mut rec = json!({"id":id,"shape":label(q)?,"answers":gold.len()});
        let neighbors = format!("neighbors/{i:03}.nt");
        let hash = hex::encode(Sha256::digest(fs::read(&neighbors)?));
        let mut extra = BTreeSet::<Fact>::new();
        scan(&neighbors, |s, p, o| {
            extra.insert([s.into(), p.into(), o.into()]);
            Ok(())
        })?;
        let mut seeds = BTreeMap::<String, Fact>::new();
        for m in RUNS {
            let row = traces
                .get(&(id.clone(), m.into()))
                .context("missing trace")?;
            ensure!(row["sha256"] == hash);
            let mut facts = Vec::new();
            let mut guesses = Vec::new();
            let mut distinct = BTreeSet::new();
            let hits = row["hits"].as_array().context("hits")?;
            ensure!(hits.len() <= 10);
            if m == "base" {
                ensure!(hits.len() == frozen[id].as_array().context("baseline")?.len())
            }
            for (position, r) in hits.iter().enumerate() {
                let value = |n: usize| r[n].as_str().context("missing field");
                let fact: Fact = [value(0)?.into(), value(1)?.into(), value(2)?.into()];
                ensure!(distinct.insert(fact.clone()), "duplicate at {i}");
                let guess = if let Some(iri) = r[5].as_str() {
                    ensure!(m != "base");
                    let first = seeds.get(iri).context("unknown anchor")?;
                    let next = value(4)?;
                    let is_pivot = |t: &str| t == first[0] || t == first[2];
                    ensure!(
                        (next == fact[0] && is_pivot(&fact[2]))
                            || (next == fact[2] && is_pivot(&fact[0]))
                    );
                    if m == "expanded" {
                        ensure!(
                            value(6)? == "<urn:dbpedia:neighbors>" && extra.contains(&fact),
                            "unasserted neighbor {i} {fact:?}"
                        );
                    } else {
                        ensure!(
                            value(6)? == "<urn:dbpedia:facts>" && candidates[id].contains(&fact)
                        );
                    }
                    key(next)?
                } else {
                    ensure!(
                        r[4].is_null()
                            && value(6)? == "<urn:dbpedia:facts>"
                            && candidates[id].contains(&fact)
                    );
                    if m == "base" {
                        for n in 0..3 {
                            ensure!(r[n] == frozen[id][position][n], "changed baseline for {id}")
                        }
                        seeds.insert(value(7)?.into(), fact.clone());
                    } else {
                        ensure!(seeds.get(value(7)?) == Some(&fact));
                    }
                    predict(&task.text, &fact)?
                };
                guesses.push(guess);
                facts.push(fact);
            }
            rec[m] = score_guesses(&facts, &guesses, &gold)?;
            let legacy = metrics(&task.text, &facts, &gold)?;
            for f in ["answer1", "answer10", "exact1"] {
                rec[m][format!("legacy_{f}")] = legacy[f].clone();
            }
            rec[m]["us"] = row["us"].clone();
            rec[m]["unique_correct"] = json!(
                guesses
                    .iter()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .filter(|v| gold.contains(*v))
                    .count()
            );
            for k in [
                "follow_probes",
                "follow_rows",
                "follow_hits",
                "rdf_bytes",
                "rdf_reads",
                "cosines",
                "masked_questions",
            ] {
                rec[m][k] = row["metrics"][k].clone();
            }
        }
        records.push(rec);
    }
    let mut sums = json!({});
    for shape in [
        "all",
        "single_pattern",
        "other_select",
        "ask",
        "single_answer",
    ] {
        let group = records
            .iter()
            .filter(|r| {
                shape == "all"
                    || r["shape"] == shape
                    || (shape == "single_answer" && r["answers"] == 1)
            })
            .collect::<Vec<_>>();
        sums[shape]["n"] = json!(group.len());
        for mode in RUNS {
            let mut times = group
                .iter()
                .map(|r| r[mode]["us"].as_u64().context("us"))
                .collect::<Result<Vec<_>>>()?;
            times.sort_unstable();
            let s = &mut sums[shape][mode];
            s["median_us"] = json!(times[(times.len() - 1) / 2]);
            s["p95_us"] = json!(times[(times.len() * 95).div_ceil(100) - 1]);
            for key in [
                "answer1",
                "answer5",
                "answer10",
                "exact1",
                "endpoint1",
                "endpoint10",
                "complete_evidence10",
                "legacy_answer1",
                "legacy_answer10",
                "legacy_exact1",
            ] {
                let count = |v: bool| {
                    group
                        .iter()
                        .filter(|r| r[mode][key] == v && r["base"][key] != v)
                        .count()
                };
                s[key] = json!(group.iter().filter(|r| r[mode][key] == true).count());
                s["gains"][key] = json!(count(true));
                s["losses"][key] = json!(count(false));
            }
            for key in [
                "follow_probes",
                "follow_hits",
                "follow_rows",
                "rdf_reads",
                "rdf_bytes",
                "cosines",
                "masked_questions",
            ] {
                s[key] = json!(
                    group
                        .iter()
                        .map(|r| r[mode][key].as_u64().unwrap())
                        .sum::<u64>()
                );
            }
        }
    }
    fs::create_dir(dir)?;
    let mut out = fs::File::create(dir.join("scores.jsonl"))?;
    for r in records {
        writeln!(out, "{r}")?
    }
    fs::write(dir.join("summary.json"), serde_json::to_vec_pretty(&sums)?)?;
    println!("{}", sums["all"]);
    Ok(())
}

pub(super) fn answers_from_plan(v: &Value) -> Result<BTreeSet<String>> {
    let ask = v["query"].as_str().is_some_and(|q| q.starts_with("ASK "))
        || (v["fact_used"] == true && v["facts"]["operation"] == "ask");
    v["answers"]
        .as_array()
        .context("plan answers")?
        .iter()
        .map(|t| {
            let raw = t.as_str().context("RDF term")?;
            if ask {
                let Term::Literal(l) = Term::from_str(raw)? else {
                    anyhow::bail!("ASK result")
                };
                ensure!(l.datatype() == oxrdf::vocab::xsd::BOOLEAN);
                Ok(l.value().to_owned())
            } else {
                key(raw)
            }
        })
        .collect()
}

pub(super) fn grade_set(values: &BTreeSet<String>, gold: &BTreeSet<String>) -> Value {
    let hits = values.intersection(gold).count();
    let n = values.len();
    json!({"n":n,"hits":hits,"exact":values==gold,
        "p":hits as f64/n.max(1) as f64,"r":hits as f64/gold.len() as f64,
        "f1":2.*hits as f64/(n+gold.len()) as f64})
}

const ARMS: [&str; 5] = ["base", "expanded", "direct", "auto", "oracle5"];
fn summarize_plans(rows: &[&Value]) -> Value {
    let mut out = json!({"questions":rows.len()});
    for mode in ARMS {
        let sum = |name: &str| {
            rows.iter()
                .map(|r| r[mode][name].as_f64().unwrap())
                .sum::<f64>()
                * 100.
                / rows.len() as f64
        };
        let exact = rows.iter().filter(|r| r[mode]["exact"] == true).count();
        let any = rows.iter().filter(|r| r[mode]["hits"] != 0).count();
        let empty = rows.iter().filter(|r| r[mode]["n"] == 0).count();
        out[mode] = json!({"macro_f1":sum("f1"),"precision":sum("p"),"recall":sum("r"),"exact":exact,"any":any,"empty":empty});
        if mode != "oracle5" {
            let mut times = rows
                .iter()
                .map(|r| r[mode]["us"].as_u64().unwrap())
                .collect::<Vec<_>>();
            times.sort_unstable();
            for p in [50, 95] {
                out[mode][format!("p{p}_us")] = json!(times[(times.len() * p).div_ceil(100) - 1]);
            }
        }
    }
    out
}

pub fn plans(reference: &str, trace: &str, dir: &Path) -> Result<()> {
    let tasks = shortlist::tasks()?;
    let input: Value = serde_json::from_slice(&fs::read(reference)?)?;
    ensure!(input["questions"].as_array().context("questions")?.len() == tasks.len());
    let mut traces = BTreeMap::new();
    for line in fs::read_to_string(trace)?.lines() {
        let row: Value = serde_json::from_str(line)?;
        let k = (
            row["id"].as_str().context("id")?.to_owned(),
            row["mode"].as_str().context("mode")?.to_owned(),
        );
        ensure!(traces.insert(k, row).is_none());
    }
    let mut records = vec![];
    for (i, t) in tasks.iter().enumerate() {
        let q = &input["questions"][i];
        ensure!(
            q["id"] == t.id
                && q["question"]
                    .as_array()
                    .context("question")?
                    .iter()
                    .any(|v| v["language"] == "en" && v["string"] == t.text)
        );
        let gold = qald::expected(&q["answers"][0])?;
        ensure!(!gold.is_empty());
        let mut rec = json!({"id":t.id,"shape":label(q)?,"answers":gold.len()});
        for mode in ARMS {
            let arm = if mode == "oracle5" { "beam" } else { mode };
            let row = traces
                .remove(&(t.id.clone(), arm.into()))
                .context("missing trace")?;
            if mode == "oracle5" {
                let mut best = rec["auto"].clone();
                best.as_object_mut().unwrap().remove("us");
                for plan in row["plans"].as_array().context("beam")? {
                    let grade = grade_set(&answers_from_plan(plan)?, &gold);
                    if grade["f1"].as_f64() > best["f1"].as_f64() {
                        best = grade;
                    }
                }
                rec[mode] = best;
                continue;
            }
            let guesses = if matches!(mode, "base" | "expanded") {
                let mut set = BTreeSet::new();
                if let Some(r) = row["hits"].as_array().context("hits")?.first() {
                    let guess = if let Some(next) = r[4].as_str() {
                        key(next)?
                    } else {
                        let value = |n: usize| r[n].as_str().map(str::to_owned).context("anchor");
                        predict(&t.text, &[value(0)?, value(1)?, value(2)?])?
                    };
                    set.insert(guess);
                }
                set
            } else {
                answers_from_plan(&row)?
            };
            rec[mode] = grade_set(&guesses, &gold);
            rec[mode]["us"] = json!(row["us"].as_u64().context("runtime")?);
        }
        records.push(rec);
    }
    ensure!(traces.is_empty());
    let mut summary = json!({"all":summarize_plans(&records.iter().collect::<Vec<_>>())});
    for shape in ["single_pattern", "other_select", "ask", "multiple_answers"] {
        let group = records
            .iter()
            .filter(|r| {
                if shape == "multiple_answers" {
                    r["answers"] != 1
                } else {
                    r["shape"] == shape
                }
            })
            .collect::<Vec<_>>();
        if !group.is_empty() {
            summary[shape] = summarize_plans(&group);
        }
    }
    fs::create_dir(dir)?;
    let mut file = fs::File::create(dir.join("scores.jsonl"))?;
    for rec in records {
        writeln!(file, "{rec}")?;
    }
    fs::write(
        dir.join("summary.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    println!("{}", summary["all"]);
    Ok(())
}

fn answer_summary(rows: &[Value], mode: &str) -> Value {
    let count = rows.len();
    let avg = |m: &str| {
        rows.iter()
            .map(|r| r[mode][m].as_f64().unwrap())
            .sum::<f64>()
            * 100.
            / count as f64
    };
    json!({"questions":count,"macro_f1":avg("f1"),"precision":avg("p"),"recall":avg("r"),
        "exact":rows.iter().filter(|r|r[mode]["exact"]==true).count(),
        "any":rows.iter().filter(|r|r[mode]["hits"]!=0).count(),
        "empty":rows.iter().filter(|r|r[mode]["n"]==0).count()})
}

/// One result per English question. Endpoint failures count as zero and are
/// kept separate from legitimate empty results and planner abstentions.
pub fn live(reference: &str, trace: &str, dir: &Path) -> Result<()> {
    let tasks = shortlist::tasks()?;
    let source: Value = serde_json::from_slice(&fs::read(reference)?)?;
    let mut input = BTreeMap::new();
    for line in BufReader::new(fs::File::open(trace)?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        if row["mode"] == "auto" {
            ensure!(
                input
                    .insert(row["id"].as_str().context("id")?.to_owned(), row)
                    .is_none()
            );
        }
    }
    ensure!(
        tasks.len() == input.len()
            && source["questions"].as_array().context("questions")?.len() == tasks.len()
    );
    let mut records = Vec::new();
    let mut remote = 0;
    for (i, t) in tasks.iter().enumerate() {
        let q = &source["questions"][i];
        ensure!(
            q["id"] == t.id
                && q["question"]
                    .as_array()
                    .context("question")?
                    .iter()
                    .any(|v| v["language"] == "en" && v["string"] == t.text)
        );
        let gold = qald::expected(&q["answers"][0])?;
        ensure!(!gold.is_empty());
        let mut row = input.remove(&t.id).context("missing id")?;
        let returned = answers_from_plan(&row)?;
        let mut rec = json!({"id":t.id,"shape":label(q)?,"answers":gold.len(),"plan_us":row["us"],"planned":row["query"].is_string()});
        rec["local"] = grade_set(&returned, &gold);
        if row["local_answers"].is_array() {
            remote += 1;
            let status = row["status"].as_str().context("status")?.to_owned();
            ensure!(
                matches!(status.as_str(), "ok" | "error" | "abstain")
                    && (status == "ok" || returned.is_empty())
            );
            rec["status"] = json!(status);
            rec["endpoint_us"] = row["elapsed_us"].clone();
            rec["endpoint"] = rec["local"].clone();
            row["answers"] = row["local_answers"].take();
            let prior = answers_from_plan(&row)?;
            rec["local"] = grade_set(&prior, &gold);
            rec["same_set"] = json!(status == "ok" && prior == returned);
        }
        records.push(rec);
    }
    ensure!(remote == 0 || remote == tasks.len());
    let mut result = json!({"local":answer_summary(&records,"local"),"planned":records.iter().filter(|r|r["planned"]==true).count()});
    if remote > 0 {
        result["endpoint"] = answer_summary(&records, "endpoint");
        for k in ["ok", "error", "abstain"] {
            result[k] = json!(records.iter().filter(|r| r["status"] == k).count());
        }
        result["same_set"] = json!(records.iter().filter(|r| r["same_set"] == true).count());
        result["improved"] = json!(
            records
                .iter()
                .filter(|r| r["endpoint"]["f1"].as_f64() > r["local"]["f1"].as_f64())
                .count()
        );
        result["regressed"] = json!(
            records
                .iter()
                .filter(|r| r["endpoint"]["f1"].as_f64() < r["local"]["f1"].as_f64())
                .count()
        );
    }
    fs::create_dir(dir)?;
    let mut f = fs::File::create(dir.join("scores.jsonl"))?;
    for rec in records {
        writeln!(f, "{rec}")?;
    }
    fs::write(
        dir.join("summary.json"),
        serde_json::to_vec_pretty(&result)?,
    )?;
    println!("{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fact_ask_uses_the_same_boolean_keys_as_query_ask() -> Result<()> {
        let value = Term::Literal(oxrdf::Literal::from(true)).to_string();
        let rdf = json!({"answers":[value],"facts":{"operation":"select"},"fact_used":true});
        let direct = json!({"answers":[value],"facts":{"operation":"ask"},"fact_used":true});
        let ask = json!({"answers":[value],"query":"ASK WHERE {}"});
        assert_eq!(answers_from_plan(&direct)?, answers_from_plan(&ask)?);
        assert_eq!(
            answers_from_plan(&rdf)?,
            BTreeSet::from(["literal:true".into()])
        );
        Ok(())
    }
}
