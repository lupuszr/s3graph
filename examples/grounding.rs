//! Retrieval comparison on the E5 DBpedia snapshot and the trips graph.
//! Use separate passage and query adapters with the same immutable model ID.
use anyhow::{Context, Result, ensure};
use oxrdf::Literal;
use s3graph::{
    query::Answer,
    tx::{
        Database, Snapshot,
        projection::{
            Candidates, Embedder, LocalModel, ProjectionSpec, QueryNormalization, QuestionVectors,
            VectorEncoding, Vectors,
        },
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};
#[cfg(unix)]
#[path = "../benches/support/rss.rs"]
mod rss;

#[path = "grounding/normalization.rs"]
mod normalization;

const PLANS: [(&str, Candidates); 4] = [
    ("auto", Candidates::Auto),
    ("entities", Candidates::Entities),
    ("ontology", Candidates::Ontology),
    ("grounded", Candidates::Configured),
];
const MASK_PLANS: [(&str, Candidates); 4] = [
    ("grounded", Candidates::Configured),
    ("maskOnly", Candidates::MaskOnly),
    ("matching", Candidates::Matching),
    ("masked", Candidates::Masked),
];
#[derive(Clone, Copy)]
struct Trial {
    versions: [u64; 4],
    plans: [(&'static str, Candidates); 4],
    masking: bool,
    normalizing: bool,
}
impl Trial {
    fn norm(&self, i: usize) -> QueryNormalization {
        if self.normalizing {
            normalization::MODES[i].1
        } else {
            QueryNormalization::None
        }
    }
    fn query(&self, i: usize, name: &str, text: &str, k: usize) -> String {
        let mode = self.plans[i].0;
        let choice = if self.normalizing {
            format!("vec:candidates vec:masked ; vec:normalization vec:{mode} ;")
        } else if mode == "grounded" {
            String::new()
        } else {
            format!("vec:candidates vec:{mode} ;")
        };
        query(name, text, &choice, k)
    }
    fn new(versions: [u64; 4], masking: bool) -> Self {
        if masking {
            Self {
                versions: [versions[3]; 4],
                plans: MASK_PLANS,
                masking,
                normalizing: false,
            }
        } else {
            Self {
                versions,
                plans: PLANS,
                masking,
                normalizing: false,
            }
        }
    }
}
const N: usize = 3;
const K: usize = 10;
const MAIN: &str = "urn:rank:english";
const TRIPS: &str = "urn:trips";
#[derive(Deserialize, Serialize)]
struct Question {
    question: String,
    subject: String,
    predicate: String,
    object: String,
}
fn travels(tsv: &str) -> Vec<Question> {
    tsv.lines()
        .map(|l| {
            let [_, s, p, text]: [&str; 4] = l.split('\t').collect::<Vec<_>>().try_into().unwrap();
            Question {
                question: text.into(),
                subject: format!("<urn:{s}>"),
                predicate: if p == "label" {
                    oxrdf::vocab::rdfs::LABEL.to_string()
                } else if p == "type" {
                    oxrdf::vocab::rdf::TYPE.to_string()
                } else {
                    format!("<urn:{p}>")
                },
                object: String::new(),
            }
        })
        .collect()
}
fn inputs<'a>(provider: &LocalModel, texts: impl Iterator<Item = &'a str>) -> Result<Vectors> {
    let mut v = Vectors {
        model: provider.model().into(),
        dimensions: provider.dimensions(),
        vectors: BTreeMap::new(),
    };
    for batch in texts.collect::<Vec<_>>().chunks(64) {
        let rows = provider.embed(batch)?;
        ensure!(rows.len() == batch.len());
        v.vectors
            .extend(batch.iter().map(|&t| t.to_owned()).zip(rows));
    }
    Ok(v)
}
fn query(name: &str, text: &str, choice: &str, k: usize) -> String {
    let question = Literal::new_simple_literal(text);
    format!(
        r#"PREFIX vec: <urn:s3graph:vector:>
SELECT ?hit ?s ?p ?o ?score WHERE {{
 SERVICE vec:search {{
  ?hit vec:projection <{name}>; vec:query {question}; {choice} vec:topK {k};
       vec:subject ?s; vec:predicate ?p; vec:object ?o; vec:graph ?g; vec:score ?score .
 }}
 GRAPH ?g {{ ?s ?p ?o }}
}} ORDER BY DESC(?score) ?hit"#
    )
}

#[derive(Default, Serialize)]
struct Run {
    us: Vec<u64>,
    cosines: Vec<u64>,
    ontology: Vec<u64>,
    linked: Vec<u64>,
    paths: Vec<u64>,
    masked: u64,
    predicate_matches: u64,
    fallbacks: u64,
    reads: u64,
    bytes: u64,
    returned: Vec<usize>,
}
fn execute(db: &Database, s: &mut Snapshot, text: &str, samples: &mut Run) -> Result<Answer> {
    s.reader.replay();
    db.take_io();
    let start = Instant::now();
    let answer = s.query(text)?;
    samples.us.push(start.elapsed().as_micros() as u64);
    let io = db.take_io();
    let m = s.reader.metrics().vector.context("no ranking")?;
    ensure!(m.searches == 1 && m.probes == 1);
    samples.cosines.push(m.cosines);
    samples.ontology.push(m.ontology_cosines);
    samples.linked.push(m.linked_entities);
    samples.paths.push(m.verified_paths);
    samples.masked += m.masked_questions;
    samples.predicate_matches += m.predicate_matches;
    samples.fallbacks += m.entity_fallbacks;
    samples.reads += io.data_reads;
    samples.bytes += io.data_read_bytes;
    let Answer::Select { rows, .. } = &answer else {
        anyhow::bail!("expected rows")
    };
    samples.returned.push(rows.len());
    Ok(answer)
}
fn cold(dir: &Path) -> Result<()> {
    let (q, model, version): (String, Vectors, u64) = serde_json::from_reader(io::stdin())?;
    let db = Database::local(dir)?.with_embedder(model)?;
    let mut snapshot = db.snapshot(Some(version))?;
    let mut run = Run::default();
    let _ = execute(&db, &mut snapshot, &q, &mut run)?;
    #[cfg(unix)]
    let peak = Some(rss::rss());
    #[cfg(not(unix))]
    let peak = None::<u64>;
    println!(
        "{}",
        json!({"us":run.us[0],"peak_rss":peak,"reads":run.reads,"bytes":run.bytes})
    );
    Ok(())
}
fn probes(
    dir: &Path,
    name: &str,
    text: &str,
    model: &Vectors,
    trial: Trial,
    mask: Option<&str>,
) -> Result<Value> {
    let mut m = Vectors {
        model: model.model.clone(),
        dimensions: model.dimensions,
        vectors: BTreeMap::new(),
    };
    // Give all children exactly the same small input table, even across policies.
    for i in 0..4 {
        let key = trial.norm(i).prepare(text)?;
        m.vectors
            .insert(key.to_string(), model.vectors[key.as_ref()].clone());
    }
    if let Some(t) = mask {
        m.vectors.insert(t.to_owned(), model.vectors[t].clone());
    }
    let mut out = json!({});
    for round in 0..5 {
        for slot in 0..4 {
            let i = (round + slot) % 4;
            let mode = trial.plans[i].0;
            let mut child = Command::new(env::current_exe()?)
                .arg(dir)
                .arg("--cold")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            serde_json::to_writer(
                child.stdin.take().unwrap(),
                &(trial.query(i, name, text, K), &m, trial.versions[i]),
            )?;
            let result = child.wait_with_output()?;
            ensure!(result.status.success());
            if round == 0 {
                out[mode] = json!([]);
            }
            out[mode]
                .as_array_mut()
                .unwrap()
                .push(serde_json::from_slice(&result.stdout)?);
        }
    }
    Ok(out)
}
fn pct(times: &[u64], p: usize) -> u64 {
    let mut a = times.to_vec();
    a.sort_unstable();
    a[(a.len() * p).div_ceil(100) - 1]
}
fn compare(
    dir: &Path,
    name: &str,
    questions: &[Question],
    provider: &LocalModel,
    trial: Trial,
    prior: Option<&Value>,
    k: usize,
) -> Result<Value> {
    let masks = if trial.masking {
        let s = Database::local(dir)?.snapshot(Some(trial.versions[0]))?;
        questions
            .iter()
            .map(|q| s.masked_question(name, &q.question))
            .collect::<Result<Vec<_>>>()?
    } else {
        vec![None; questions.len()]
    };
    let mut texts = std::collections::BTreeSet::new();
    for q in questions {
        for i in 0..4 {
            texts.insert(trial.norm(i).prepare(&q.question)?);
        }
    }
    texts.extend(
        masks
            .iter()
            .filter_map(Option::as_deref)
            .map(std::borrow::Cow::Borrowed),
    );
    let model = inputs(provider, texts.iter().map(|s| s.as_ref()))?;
    let mut results = json!({"queries":questions.len(),"k":k});
    if trial.masking {
        results["masks"] = json!(masks);
    }
    if k == K {
        results["cold"] = probes(
            dir,
            name,
            &questions[0].question,
            &model,
            trial,
            masks[0].as_deref(),
        )?;
    }
    let vectors = model.vectors.clone();
    let db = Database::local(dir)?.with_embedder(model)?;
    let mut snaps = trial
        .versions
        .into_iter()
        .map(|v| db.snapshot(Some(v)))
        .collect::<Result<Vec<_>>>()?;
    let mut expected = vec![];
    let mut requests = vec![];
    let mut eligible = vec![];
    for (i, (mode, policy)) in trial.plans.iter().enumerate() {
        let s = &snaps[i];
        let mut ranks = vec![];
        let mut first = vec![];
        let mut queries = vec![];
        let mut answers = vec![];
        for (j, q) in questions.iter().enumerate() {
            queries.push(trial.query(i, name, &q.question, k));
            let full = trial.norm(i).prepare(&q.question)?;
            let masked = match policy {
                Candidates::MaskOnly | Candidates::Masked => {
                    masks[j].as_deref().map(|t| (t, vectors[t].as_slice()))
                }
                _ => None,
            };
            let input = QuestionVectors {
                original: &vectors[full.as_ref()],
                masked,
            };
            let rank = |limit| {
                s.search_vectors_with_candidates(
                    name,
                    provider.model(),
                    &q.question,
                    input,
                    limit,
                    *policy,
                )
            };
            if trial.masking && k == K {
                // Compare every eligible anchor including the ones outside top K.
                let pool = rank(usize::MAX)?
                    .into_iter()
                    // Normalization changes the full cosine. In that comparison
                    // verify all anchor identities, retaining bitwise checks elsewhere.
                    .map(|h| {
                        (
                            h.iri,
                            if trial.normalizing {
                                0
                            } else {
                                h.cosine.to_bits()
                            },
                        )
                    })
                    .collect::<BTreeMap<_, _>>();
                if i == 0 {
                    eligible.push(pool);
                } else {
                    ensure!(eligible[j] == pool, "candidate drift {mode} {j}");
                }
            }
            let mut hits = rank(k)?;
            hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.iri.cmp(&b.iri)));
            let rank = hits
                .iter()
                .position(|h| {
                    let t = &h.context.statement;
                    t.subject.to_string() == q.subject
                        && t.predicate.to_string() == q.predicate
                        && (q.object.is_empty() || t.object.to_string() == q.object)
                })
                .map(|r| r + 1);
            ranks.push(rank);
            first.push(hits.first().map(|h| h.iri.clone()));
            let rows = hits
                .iter()
                .map(|h| {
                    let t = &h.context.statement;
                    [
                        format!("<{}>", h.iri),
                        t.subject.to_string(),
                        t.predicate.to_string(),
                        t.object.to_string(),
                        Literal::from(h.score).to_string(),
                    ]
                    .into_iter()
                    .map(Some)
                    .collect()
                })
                .collect();
            answers.push(Answer::Select {
                vars: ["hit", "s", "p", "o", "score"].map(str::to_owned).to_vec(),
                rows,
            });
        }
        if i == 0
            && let Some(old) = prior
        {
            ensure!(json!(ranks) == *old, "baseline drift")
        }
        results[*mode] = json!({"ranks":ranks,"first":first,"example":queries[0],
            "sha256":hex::encode(Sha256::digest(serde_json::to_vec(&answers)?))});
        expected.push(answers);
        requests.push(queries);
    }
    if !eligible.is_empty() {
        results["eligible_sha256"] =
            json!(hex::encode(Sha256::digest(serde_json::to_vec(&eligible)?)));
        results["eligible"] = json!(eligible.iter().map(BTreeMap::len).sum::<usize>());
    }
    let mut runs: [Run; 4] = Default::default();
    // Warm each independently. Rotate execution order per question and round.
    for i in 0..4 {
        ensure!(
            execute(&db, &mut snaps[i], &requests[i][0], &mut Run::default())? == expected[i][0]
        );
    }
    for round in 0..N {
        for j in 0..questions.len() {
            for slot in 0..4 {
                let i = (slot + round + j) % 4;
                let answer = execute(&db, &mut snaps[i], &requests[i][j], &mut runs[i])?;
                ensure!(
                    answer == expected[i][j],
                    "SPARQL mismatch {} {j}",
                    trial.plans[i].0
                );
            }
        }
    }
    for (i, run) in runs.iter().enumerate() {
        let out = &mut results[trial.plans[i].0];
        out["p50_us"] = json!(pct(&run.us, 50));
        out["p95_us"] = json!(pct(&run.us, 95));
        out["samples"] = json!(run);
        eprintln!("{name} {} {} us", trial.plans[i].0, out["p50_us"]);
    }
    Ok(results)
}
fn prepare(dir: &Path, name: &str, passages: &LocalModel) -> Result<([u64; 4], Value)> {
    if name == TRIPS {
        let db = Database::local(dir)?;
        db.update("seed", include_str!("projection/people.ru"))?;
        let s = db.snapshot(None)?;
        let contexts = s.triple_contexts("urn:people", &s, "urn:movement")?;
        let vectors = inputs(passages, contexts.iter().map(|x| x.text.as_str()))?;
        drop(s);
        let db = Database::local(dir)?.with_embedder(vectors)?;
        db.put_projection_with_encoding(
            "create",
            ProjectionSpec {
                name,
                graph: "urn:people",
                ontology: "urn:movement",
                ontology_version: 1,
                model: passages.model(),
            },
            VectorEncoding::Int8,
        )?;
    } else {
        Database::local(dir)?.quantize_projection("int8", name)?;
    }
    let db = Database::local(dir)?;
    let s = db.snapshot(None)?;
    let before = s
        .projections()?
        .into_iter()
        .find(|x| x.name == name)
        .unwrap();
    let texts = s.projection_concepts(name)?;
    let v = inputs(passages, texts.values().map(String::as_str))?;
    drop(s);
    let db = Database::local(dir)?.with_embedder(v)?;
    let start = Instant::now();
    let report = db.ground_projection("ground", name)?;
    let build_us = start.elapsed().as_micros();
    let io = db.take_io();
    let after = db
        .snapshot(None)?
        .projections()?
        .into_iter()
        .find(|x| x.name == name)
        .unwrap();
    ensure!(
        before.vectors == after.vectors
            && before.triples == after.triples
            && report.reused == Some(before.vectors)
    );
    let v = report.commit.version;
    Ok((
        [v - 1, v - 1, v, v],
        json!({"old_bytes":before.bytes,"new_bytes":after.bytes,"triples":after.triples,
        "concepts":after.concepts,"reused":report.reused,"build_us":build_us,"written":io.data_written_bytes,
        "input_sha256":hex::encode(Sha256::digest(serde_json::to_vec(&texts)?))}),
    ))
}
fn main() -> Result<()> {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    if args.first().is_some_and(|s| s == "--normalize") {
        return normalization::run(&args[1..]);
    }
    if args.len() == 3 && args[0] == "--transfer" {
        let dir = Path::new(&args[1]);
        let provider = LocalModel::open(&args[2])?;
        let snapshot = Database::local(dir)?.snapshot(None)?;
        let projection = snapshot
            .projections()?
            .into_iter()
            .find(|p| p.name == TRIPS)
            .context("no trips projection")?;
        ensure!(projection.grounded && projection.model == provider.model());
        let trial = Trial::new([snapshot.version; 4], true);
        let tsv = include_str!("projection/benchmark/transfer.tsv");
        let data = compare(dir, TRIPS, &travels(tsv), &provider, trial, None, K)?;
        println!(
            "{}",
            json!({"transfer":data,"model":provider.model(),"questions_sha256":hex::encode(Sha256::digest(tsv.as_bytes())),"projection":projection.sha256,"rounds":N})
        );
        return Ok(());
    }
    let masking = args.first().is_some_and(|s| s == "--mask");
    if masking {
        args.remove(0);
    }
    if args.len() == 2 && args[1] == "--cold" {
        return cold(Path::new(&args[0]));
    }
    ensure!(
        (4..=5).contains(&args.len()) && cfg!(feature = "lateral"),
        "expected DBpedia directory, passage provider, query provider, reference JSON and lateral build"
    );
    let dir = Path::new(&args[0]);
    ensure!(
        !masking || args.len() == 5,
        "--mask requires the archived grounding JSON"
    );
    let passages = LocalModel::open(&args[1])?;
    let provider = LocalModel::open(&args[2])?;
    let reference: Value = serde_json::from_slice(&fs::read(&args[3])?)?;
    ensure!(
        reference["model"] == provider.model()
            && provider.model() == passages.model()
            && provider.dimensions() == passages.dimensions()
    );
    let digest = hex::encode(Sha256::digest(fs::read(dir.join("facts.nq"))?));
    ensure!(reference["facts_sha256"] == digest);
    let mut out = json!({"model":provider.model(),"dimensions":provider.dimensions(),"facts_sha256":digest,"k":K,"rounds":N});
    let tmp = tempfile::tempdir_in(dir)?;
    for file in fs::read_dir(dir.join("db"))? {
        let file = file?;
        let fname = file.file_name();
        let key = fname.to_string_lossy();
        if key == "HEAD" || key.starts_with("tx-data-") || key.starts_with("tx-version-") {
            fs::copy(file.path(), tmp.path().join(fname))?;
        }
    }
    let (versions, build) = prepare(tmp.path(), MAIN, &passages)?;
    ensure!(build["old_bytes"] == reference["runs"]["english"]["int8_bytes"]);
    let trial = Trial::new(versions, masking);
    out["dbpedia"] = build;
    for group in ["relations", "labels"] {
        let questions: Vec<Question> = serde_json::from_value(reference[group].clone())?;
        ensure!(questions.len() == 100);
        out[group] = compare(
            tmp.path(),
            MAIN,
            &questions,
            &provider,
            trial,
            (!masking).then_some(&reference["runs"]["english"]["both"][group]["ranks"]),
            K,
        )?;
        if group == "relations" {
            let single = compare(tmp.path(), MAIN, &questions, &provider, trial, None, 1)?;
            for &(key, _) in &trial.plans {
                ensure!(
                    single[key]["samples"]["returned"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|c| *c == 1)
                );
            }
            out["single"] = single;
        }
    }
    let tmp = tempfile::tempdir_in(dir)?;
    let (versions, build) = prepare(tmp.path(), TRIPS, &passages)?;
    out["people"] = build;
    out["trips"] = compare(
        tmp.path(),
        TRIPS,
        &travels(include_str!("projection/benchmark/queries.tsv")),
        &provider,
        Trial::new(versions, masking),
        None,
        K,
    )?;
    if masking {
        let old: Value = serde_json::from_slice(&fs::read(&args[4])?)?;
        for group in ["relations", "labels", "single", "trips"] {
            for field in ["sha256", "ranks", "first"] {
                ensure!(
                    out[group]["grounded"][field] == old[group]["grounded"][field],
                    "archived grounding drift {group} {field}"
                );
            }
        }
        out["grounded_digest_match"] = json!(true);
    } else if let Some(path) = args.get(4) {
        let plans: Value = serde_json::from_slice(&fs::read(path)?)?;
        for (run, group, mode) in [
            ("global", "relations", "auto"),
            ("entity", "relations", "entities"),
            ("labels", "labels", "auto"),
        ] {
            ensure!(
                out[group][mode]["sha256"] == plans[run]["digest"],
                "prior result drift for {run}"
            );
        }
        out["manual_digest_match"] =
            json!(out["relations"]["grounded"]["sha256"] == plans["entity"]["digest"]);
    }
    println!("{out}");
    Ok(())
}
