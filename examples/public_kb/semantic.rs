//! Build a shared graph or isolated per-question graphs from frozen candidates.
//! Use the same local s3graph SERVICE call for every question.
use super::*;
use oxrdf::{Literal, Term};
use oxrdfio::{RdfFormat, RdfParser};
use s3graph::{
    query::Answer,
    tx::{
        Database,
        projection::{Embedder, LocalModel, ProjectionSpec, VectorEncoding},
    },
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, io::Write as _, time::Instant};
const FACTS: &str = "urn:dbpedia:facts";
const SCHEMA: &str = "urn:dbpedia:ontology";
const INDEX: &str = "urn:rank:english";
pub fn seed(adapter: &str) -> Result<()> {
    let now = Instant::now();
    let provider = LocalModel::open(adapter)?;
    let model = provider.model().to_owned();
    ensure!(
        !Path::new("search-db").exists(),
        "use a fresh directory for a new index"
    );
    let facts = fs::read("pool.nt")?;
    let graph_digest = hex::encode(Sha256::digest(&facts));
    let db = Database::local("search-db")?.with_embedder(provider)?;
    let schema = ontology()?;
    let quads = nquads(&facts, &schema)?;
    build(&db, &quads, &model)?;
    let p = db
        .snapshot(None)?
        .projections()?
        .pop()
        .context("no index")?;
    ensure!(p.grounded && p.model == model);
    let report = json!({
        "sha256": graph_digest, "triples": p.triples, "vectors": p.vectors,
        "concepts": p.concepts, "model": model, "encoding": p.encoding,
        "bytes": p.bytes, "seconds": now.elapsed().as_secs_f64()
    });
    eprintln!("{report}");
    fs::write("index.json", serde_json::to_vec_pretty(&report)?)?;
    Ok(())
}
fn query(text: &str, mode: &str, params: &str, fields: &str) -> String {
    let literal = Literal::new_simple_literal(text);
    format!(
        r#"PREFIX vec: <urn:s3graph:vector:>
SELECT ?s ?p ?o ?score {fields} WHERE {{
 SERVICE vec:search {{
 ?hit vec:projection <{INDEX}> ; vec:query {literal} ;
     vec:normalization vec:stripQuestionMark ; vec:candidates vec:{mode} ;
     vec:topK 10 ; vec:subject ?s ; vec:predicate ?p ; vec:object ?o ;
     vec:score ?score ; {params} vec:graph ?g .
 }}
 GRAPH ?g {{ ?s ?p ?o }}
}} ORDER BY DESC(?score) ?s ?p ?o"#
    )
}
pub fn search(adapter: &str) -> Result<()> {
    let tasks = shortlist::tasks()?;
    let db = Database::local("search-db")?.with_embedder(LocalModel::open(adapter)?)?;
    let mut snap = db.snapshot(None)?;
    let report: serde_json::Value = serde_json::from_slice(&fs::read("index.json")?)?;
    ensure!(report["sha256"] == hex::encode(Sha256::digest(fs::read("pool.nt")?)));
    let mut out = fs::File::create("retrieved.jsonl")?;
    for (i, q) in tasks.iter().enumerate() {
        run(&mut snap, i, q, &mut out)?;
    }
    Ok(())
}
fn run(
    snap: &mut s3graph::tx::Snapshot,
    i: usize,
    q: &shortlist::Question,
    out: &mut fs::File,
) -> Result<()> {
    for j in 0..3 {
        let mode = ["all", "grounded", "masked"][(j + i) % 3];
        let query = query(&q.text, mode, "", "");
        snap.reader.replay();
        let now = Instant::now();
        let Answer::Select { rows, .. } = snap
            .query(&query)
            .with_context(|| format!("{} {mode}", q.id))?
        else {
            anyhow::bail!("expected SELECT")
        };
        let us = now.elapsed().as_micros();
        let v = snap.reader.metrics().vector.context("missing search")?;
        ensure!(v.searches == 1 && rows.len() <= 10);
        writeln!(
            out,
            "{}",
            json!({
                "id": q.id, "mode": mode, "us": us, "cosines": v.cosines,
                "linked": v.linked_entities, "masked": v.masked_questions, "hits": rows
            })
        )?;
    }
    Ok(())
}

pub(super) fn ontology() -> Result<String> {
    let raw = fs::read("ontology.nt")?;
    ensure!(
        hex::encode(Sha256::digest(&raw))
            == "2f0dc5b3f9fc570716e11d3428fb2a5468b1aae73b2903c1067feb28e26672f3"
    );
    let mut schema = String::new();
    for r in RdfParser::from_format(RdfFormat::NTriples).for_slice(&raw) {
        let q = r?;
        if matches!(&q.object,Term::Literal(v) if v.language().is_some_and(|l|l!="en")) {
            continue;
        }
        writeln!(
            schema,
            "{} {} {} <{SCHEMA}> .",
            q.subject, q.predicate, q.object
        )?;
    }
    Ok(schema)
}
fn nquads(data: &[u8], schema: &str) -> Result<String> {
    nquads_in(data, schema, FACTS)
}
fn nquads_in(data: &[u8], schema: &str, graph: &str) -> Result<String> {
    let mut out = String::new();
    for r in RdfParser::from_format(RdfFormat::NTriples).for_slice(data) {
        let q = r?;
        writeln!(
            out,
            "{} {} {} <{graph}> .",
            q.subject, q.predicate, q.object
        )?;
    }
    out.push_str(schema);
    Ok(out)
}
fn build(db: &Database, quads: &str, model: &str) -> Result<()> {
    let mut tx = db.begin("seed")?;
    tx.insert_nquads(quads.as_bytes())?;
    ensure!(tx.commit()?.version == 1);

    db.put_projection_with_encoding(
        "vector",
        ProjectionSpec {
            name: INDEX,
            graph: FACTS,
            ontology: SCHEMA,
            ontology_version: 1,
            model,
        },
        VectorEncoding::Int8,
    )?;

    db.ground_projection("ground", INDEX)?;
    Ok(())
}

// A control with a fresh named graph per question. Only passage vectors keyed
// by exact text are reused. No RDF, links or answers cross graph boundaries.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex},
};
#[derive(Clone)]
pub(super) struct Cached {
    model: Arc<LocalModel>,
    cache: Arc<Mutex<HashMap<String, Vec<f32>>>>,
}
impl Cached {
    pub(super) fn open(path: &str) -> Result<Self> {
        Ok(Self {
            model: Arc::new(LocalModel::open(path)?),
            cache: Default::default(),
        })
    }
    pub(super) fn entries(&self) -> usize {
        self.cache.lock().unwrap().len()
    }
}
impl Embedder for Cached {
    fn model(&self) -> &str {
        self.model.model()
    }
    fn dimensions(&self) -> usize {
        self.model.dimensions()
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let mut cache = self.cache.lock().unwrap();
        let missing: Vec<_> = texts
            .iter()
            .copied()
            .filter(|&s| !cache.contains_key(s))
            .collect();
        if !missing.is_empty() {
            let vs = self.model.embed(&missing)?;
            ensure!(vs.len() == missing.len());
            cache.extend(missing.into_iter().map(String::from).zip(vs));
        }
        Ok(texts.iter().map(|s| cache[*s].clone()).collect())
    }
}

pub fn isolated(passage: &str, questions: &str, retain: bool) -> Result<()> {
    let started = Instant::now();
    let tasks = shortlist::tasks()?;
    let schema = ontology()?;
    let lexical: BTreeMap<String, Vec<shortlist::Candidate>> =
        serde_json::from_slice(&fs::read("lexical.json")?)?;
    let extra = if Path::new("selection.json").exists() {
        Some(serde_json::from_slice::<serde_json::Value>(&fs::read(
            "selection.json",
        )?)?)
    } else {
        None
    };
    let passages = Cached {
        model: Arc::new(LocalModel::open(passage)?),
        cache: Default::default(),
    };
    let root = Path::new("isolated");
    fs::create_dir(root)?;
    for f in ["lexical.json", "english.json", "pool.nt"] {
        fs::copy(f, root.join(f))?;
    }
    let mut out = fs::File::create(root.join("retrieved.jsonl"))?;
    let mut candidates = BTreeMap::new();
    for (i, q) in tasks.iter().enumerate() {
        let list: BTreeSet<[String; 3]> = if let Some(x) = &extra {
            serde_json::from_value(x[&q.id]["candidates"].clone())?
        } else {
            lexical[&q.id].iter().map(|c| c.triple.clone()).collect()
        };
        let mut facts = String::new();
        for t in &list {
            writeln!(facts, "{} .", t.join(" "))?;
        }
        let temp = tempfile::tempdir_in(root)?;
        let db = Database::local(temp.path())?.with_embedder(passages.clone())?;
        build(&db, &nquads(facts.as_bytes(), &schema)?, passages.model())?;
        drop(db);
        let db = Database::local(temp.path())?.with_embedder(LocalModel::open(questions)?)?;
        run(&mut db.snapshot(None)?, i, q, &mut out)?;
        drop(db);
        if retain {
            fs::rename(temp.path(), root.join(format!("db-{i:03}")))?;
        }
        candidates.insert(q.id.clone(), list);
        if (i + 1) % 25 == 0 {
            eprintln!("{} questions in {:?}", i + 1, started.elapsed());
        }
    }
    fs::write(
        root.join("candidates.json"),
        serde_json::to_vec(&candidates)?,
    )?;
    fs::write(
        root.join("index.json"),
        serde_json::to_vec(&json!({
            "graphs": tasks.len(), "model": passages.model(),
            "seconds": started.elapsed().as_secs_f64(),
            "passages": passages.cache.lock().unwrap().len()
        }))?,
    )?;
    Ok(())
}

const NEIGHBORS: &str = "urn:dbpedia:neighbors";

/// Reuse the indexed anchor graph unchanged. The neighboring facts have
/// their own graph and are never sent to the passage encoder.
pub fn follow(adapter: &str, output: &Path) -> Result<()> {
    use std::fs::OpenOptions;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    let root = Path::new("isolated");
    let counts: Vec<usize> = serde_json::from_slice(&fs::read("neighbors/counts.json")?)?;
    let tasks = shortlist::tasks()?;
    ensure!(counts.len() == tasks.len());
    for (i, q) in tasks.iter().enumerate() {
        let path = root.join(format!("db-{i:03}"));
        ensure!(path.is_dir());
        let db = Database::local(path)?.with_embedder(LocalModel::open(adapter)?)?;
        let facts = fs::read(format!("neighbors/{i:03}.nt"))?;
        let digest = hex::encode(Sha256::digest(&facts));
        let initial = db.snapshot(None)?;
        let projection = initial.projections()?;
        ensure!(projection.len() == 1);
        if counts[i] > 0 {
            let quads = nquads_in(&facts, "", NEIGHBORS)?;
            let mut tx = db.begin(&format!("neighbors-{digest}"))?;
            tx.insert_nquads(quads.as_bytes())?;
            ensure!(tx.commit()?.version == 4);
        }
        let mut snap = db.snapshot(None)?;
        ensure!(snap.projections()? == projection);
        for offset in 0..3 {
            let (mode, params) = [
                ("base", ""),
                (
                    "local",
                    "vec:follow vec:auto ; vec:via ?via ; vec:next ?next ;",
                ),
                (
                    "expanded",
                    "vec:follow vec:auto ; vec:followGraph <urn:dbpedia:neighbors> ; vec:via ?via ; vec:next ?next ;",
                ),
            ][(i + offset) % 3];
            let query = query(&q.text, "masked", params, "?next ?via ?g ?hit");
            snap.reader.replay();
            let now = Instant::now();
            let Answer::Select { rows, .. } = snap
                .query(&query)
                .with_context(|| format!("question {} {mode}", q.id))?
            else {
                anyhow::bail!("expected SELECT")
            };
            let us = now.elapsed().as_micros();
            let metrics = snap.reader.metrics();
            let v = metrics.vector.context("missing vector metrics")?;
            ensure!(v.searches == 1 && rows.len() <= 10);
            ensure!(
                v.follow_hits
                    == rows
                        .iter()
                        .filter(|r| r[4].is_some() && r[5].is_some())
                        .count() as u64
            );
            writeln!(
                out,
                "{}",
                json!({"id":q.id,"mode":mode,"us":us,"sha256":digest,"hits":rows,"metrics":v,"outer_reads":metrics.reads,"outer_bytes":metrics.bytes})
            )?;
        }
        if (i + 1) % 25 == 0 {
            eprintln!("{} questions", i + 1);
        }
    }
    Ok(())
}

// No answers or reference SPARQL are available to the retrieval pass.
pub fn plans(adapter: &str, output: &Path) -> Result<()> {
    use s3graph::planner::AnswerStrategy;
    use std::collections::BTreeSet;
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    let tasks = shortlist::tasks()?;
    for (i, q) in tasks.iter().enumerate() {
        let path = Path::new("isolated").join(format!("db-{i:03}"));
        ensure!(path.is_dir());
        let db = Database::local(path)?.with_embedder(LocalModel::open(adapter)?)?;
        let mut snap = db.snapshot(None)?;
        let mut chosen = None;
        let mut replay = Vec::new();
        for offset in 0..4 {
            let mode = ["base", "expanded", "direct", "auto"][(i + offset) % 4];
            let old = matches!(mode, "base" | "expanded");
            let sparql = if old {
                let follow = if mode == "expanded" {
                    "vec:follow vec:auto ; vec:followGraph <urn:dbpedia:neighbors> ; vec:via ?via ; vec:next ?next ;"
                } else {
                    ""
                };
                query(&q.text, "masked", follow, "?next ?via ?g ?hit")
            } else {
                format!(
                    r#"PREFIX vec: <urn:s3graph:vector:>
SELECT ?answer ?query ?score WHERE {{
 SERVICE vec:answer {{
  ?answer vec:projection <{INDEX}> ; vec:query {} ;
          vec:followGraph <{NEIGHBORS}> ; vec:strategy vec:{mode} ;
          vec:plan ?query ; vec:score ?score .
 }}
}}"#,
                    Literal::new_simple_literal(&q.text)
                )
            };
            snap.reader.replay();
            let now = Instant::now();
            let Answer::Select { rows, .. } = snap
                .query(&sparql)
                .with_context(|| format!("{} {mode}", q.id))?
            else {
                anyhow::bail!("expected SELECT")
            };
            let us = now.elapsed().as_micros();
            let v = snap
                .reader
                .metrics()
                .vector
                .context("missing vector metrics")?;
            ensure!(v.searches == 1);
            let mut trace = json!({"id":q.id,"mode":mode,"us":us,"metrics":v});
            if old {
                trace["hits"] = json!(rows);
            } else if let Some(first) = rows.first() {
                let Term::Literal(l) = first[1].as_deref().context("missing plan")?.parse()? else {
                    anyhow::bail!("plan literal")
                };
                let plan = l.value().to_owned();
                let mut values = BTreeSet::new();
                for row in &rows {
                    ensure!(
                        row[1..] == first[1..]
                            && values.insert(row[0].clone().context("unbound answer")?)
                    );
                }
                trace["query"] = json!(plan);
                trace["answers"] = json!(values);
                if mode == "auto" {
                    chosen = Some(plan.clone());
                }
                replay.push((plan, values));
            } else {
                trace["answers"] = json!([]);
            }
            writeln!(out, "{trace}")?;
        }
        // Verification and the diagnostic beam run are outside all four timers.
        for (plan, values) in replay {
            let actual = match snap.query(&plan)? {
                Answer::Select { rows, .. } => rows
                    .into_iter()
                    .map(|r| r[0].clone().context("missing answer"))
                    .collect::<Result<BTreeSet<_>>>()?,
                Answer::Ask(b) => BTreeSet::from([Literal::from(b).to_string()]),
                _ => anyhow::bail!("unexpected plan"),
            };
            ensure!(actual == values, "plan replay mismatch {} {plan}", q.id);
        }
        let plans = snap.answer_plans(INDEX, &q.text, Some(NEIGHBORS), AnswerStrategy::Auto, 5)?;
        ensure!(
            plans.first().map(|p| &p.sparql) == chosen.as_ref(),
            "different top plan {}",
            q.id
        );
        let alternatives=plans.iter().map(|p|json!({"query":p.sparql,"answers":p.answers.iter().map(ToString::to_string).collect::<Vec<_>>()})).collect::<Vec<_>>();
        writeln!(
            out,
            "{}",
            json!({"id":q.id,"mode":"beam","plans":alternatives})
        )?;
        if (i + 1) % 25 == 0 {
            eprintln!("{} questions", i + 1);
        }
    }
    Ok(())
}

/// Every question sees the same projection, neighbors, version and model.
pub fn shared(adapter: &str) -> Result<()> {
    use s3graph::planner::AnswerStrategy;
    let db = Database::local("search-db")?.with_embedder(LocalModel::open(adapter)?)?;
    let facts = fs::read("edges.nt")?;
    let digest = hex::encode(Sha256::digest(&facts));
    let mut tx = db.begin(&format!("edges-{digest}"))?;
    let mut batch = Vec::new();
    let mut n = 0;
    for line in facts.split_inclusive(|&c| c == b'\n') {
        batch.extend_from_slice(line);
        n += 1;
        if n == 80_000 {
            tx.insert_nquads(nquads_in(&batch, "", NEIGHBORS)?.as_bytes())?;
            batch.clear();
            n = 0;
        }
    }
    if !batch.is_empty() {
        tx.insert_nquads(nquads_in(&batch, "", NEIGHBORS)?.as_bytes())?;
    }
    drop(facts);
    ensure!(tx.commit()?.version == 4);
    let mut snap = db.snapshot(None)?;
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open("shared.jsonl")?;
    for t in shortlist::tasks()? {
        snap.reader.replay();
        let start = Instant::now();
        let plans = snap.answer_plans(INDEX, &t.text, Some(NEIGHBORS), AnswerStrategy::Auto, 1)?;
        let us = start.elapsed().as_micros();
        let mut row = json!({"id":t.id,"mode":"auto","us":us,"version":snap.version,"answers":[],"metrics":snap.reader.metrics().vector});
        if let Some(p) = plans.first() {
            row["query"] = json!(p.sparql);
            row["answers"] = json!(
                p.answers
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
        }
        writeln!(file, "{row}")?;
    }
    Ok(())
}
