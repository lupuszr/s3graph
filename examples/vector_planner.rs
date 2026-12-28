//! Physical plan comparison on an existing DBpedia E5 fixture.
//! See examples/projection/dbpedia/README.md for the workload definitions.
use anyhow::{Context, Result, ensure};
use oxrdf::{Literal, Term, vocab::rdfs};
use oxrdfio::{RdfFormat, RdfParser};
use s3graph::{
    planner::VectorPlanning,
    query::Answer,
    tx::{
        Database, Snapshot,
        projection::{Candidates, Embedder, LocalModel, VectorEncoding, Vectors},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};

#[cfg(unix)]
#[path = "../benches/support/rss.rs"]
mod rss;

const INDEX: &str = "urn:rank:english";
const PLANS: [&str; 4] = ["reference", "prefilter", "probe", "both"];
const PLACE: &str = "http://dbpedia.org/ontology/birthPlace";
const K: usize = 10;

#[derive(Deserialize)]
struct Question {
    question: String,
    subject: String,
    predicate: String,
    object: String,
}
struct Fixture {
    questions: Vec<Question>,
    labels: BTreeMap<String, BTreeSet<String>>,
    cohort: BTreeSet<String>,
    model: Vectors,
}
impl Fixture {
    fn open(dir: &Path, provider: &Path, reference: &Value) -> Result<Self> {
        let facts = fs::read(dir.join("facts.nq"))?;
        ensure!(reference["facts_sha256"] == hex::encode(Sha256::digest(&facts)));
        let mut labels = BTreeMap::<String, BTreeSet<String>>::new();
        let mut cohort = BTreeSet::new();
        for q in RdfParser::from_format(RdfFormat::NQuads).for_slice(&facts) {
            let q = q?;
            if q.predicate.as_str() == PLACE {
                cohort.insert(q.subject.to_string());
            }
            if q.predicate == rdfs::LABEL
                && let Term::Literal(l) = q.object
            {
                labels
                    .entry(l.value().into())
                    .or_default()
                    .insert(q.subject.to_string());
            }
        }
        let mut questions: Vec<Question> = serde_json::from_value(reference["relations"].clone())?;
        questions.extend(serde_json::from_value::<Vec<Question>>(
            reference["labels"].clone(),
        )?);
        ensure!(questions.len() == 200);
        let m = LocalModel::open(provider)?;
        ensure!(reference["model"] == m.model() && reference["dimensions"] == m.dimensions());
        let mut vectors = BTreeMap::new();
        for batch in questions.chunks(64) {
            let input: Vec<_> = batch.iter().map(|x| x.question.as_str()).collect();
            let vs = m.embed(&input)?;
            ensure!(vs.len() == input.len());
            vectors.extend(input.into_iter().map(str::to_owned).zip(vs));
        }
        Ok(Self {
            labels,
            cohort,
            questions,
            model: Vectors {
                model: m.model().to_owned(),
                dimensions: m.dimensions(),
                vectors,
            },
        })
    }
    // Select only by visible question text. Never consult target SPO fields.
    fn scope(&self, kind: &str, text: &str) -> Result<(String, Option<&BTreeSet<String>>)> {
        let (body, keys) = match kind {
            "entity" | "entity_only" | "fixed" => {
                let (label, subjects) = self
                    .labels
                    .iter()
                    .filter(|(l, _)| text.contains(l.as_str()))
                    .max_by_key(|(l, _)| l.len())
                    .context("no label in query")?;
                let literal = Literal::new_language_tagged_literal(label, "en")?;
                (format!("?s {} {literal}", rdfs::LABEL), subjects)
            }
            "cohort" => (format!("?s <{PLACE}> ?place"), &self.cohort),
            _ => return Ok((String::new(), None)),
        };
        Ok((
            format!("FILTER EXISTS {{ GRAPH ?g {{ {body} }} }}"),
            Some(keys),
        ))
    }
}

fn query(text: &str, condition: &str, verify: bool) -> String {
    let post = if verify { "GRAPH ?g { ?s ?p ?o }" } else { "" };
    let question = Literal::new_simple_literal(text);
    format!(
        r#"PREFIX vec: <urn:s3graph:vector:>
SELECT ?hit ?s ?p ?o ?score WHERE {{
 SERVICE vec:search {{
  ?hit vec:projection <{INDEX}>; vec:query {question}; vec:candidates vec:auto; vec:topK {K};
       vec:subject ?s; vec:predicate ?p; vec:object ?o; vec:graph ?g; vec:score ?score .
  {condition}
 }}
 {post}
}} ORDER BY DESC(?score) ?hit"#
    )
}

#[derive(Serialize, Default)]
struct Run {
    us: Vec<u64>,
    cosines: Vec<u64>,
    eligible: Vec<u64>,
    rdf_keys: Vec<u64>,
    rdf_rows: Vec<u64>,
    yielded: Vec<u64>,
    reads: Vec<u64>,
    bytes: Vec<u64>,
    probes: u64,
    prefilters: u64,
}
fn execute(
    db: &Database,
    s: &mut Snapshot,
    id: usize,
    text: &str,
    run: &mut Run,
) -> Result<Answer> {
    s.reader.replay();
    s.reader.set_vector_planning(VectorPlanning {
        prefilter: id & 1 != 0,
        probe: id & 2 != 0,
    });
    db.take_io();
    let t = Instant::now();
    let answer = s.query(text)?;
    run.us.push(t.elapsed().as_micros() as u64);
    let io = db.take_io();
    let m = s.reader.metrics();
    let v = m.vector.context("vector plan did not execute")?;
    ensure!(v.searches == 1);
    run.cosines.push(v.cosines);
    run.eligible.push(v.eligible);
    run.yielded.push(m.yielded);
    run.rdf_rows.push(v.rdf_rows);
    run.rdf_keys.push(v.rdf_keys);
    run.probes += v.probes;
    run.prefilters += v.prefilters;
    run.reads.push(io.data_reads);
    run.bytes.push(io.data_read_bytes);
    Ok(answer)
}
fn pct(times: &[u64], p: usize) -> u64 {
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    sorted[(sorted.len() * p).div_ceil(100) - 1]
}

fn cold(dir: &Path, id: usize) -> Result<()> {
    let (q, model): (String, Vectors) = serde_json::from_reader(io::stdin())?;
    let db = Database::local(dir)?.with_embedder(model)?;
    let mut snapshot = db.snapshot(None)?;
    let mut run = Run::default();
    let a = execute(&db, &mut snapshot, id, &q, &mut run)?;
    #[cfg(unix)]
    let peak = Some(rss::rss());
    #[cfg(not(unix))]
    let peak = None::<u64>;
    println!(
        "{}",
        json!({"us":run.us[0],"peak_rss":peak,"reads":run.reads[0],"bytes":run.bytes[0],"digest":hex::encode(Sha256::digest(serde_json::to_vec(&a)?))})
    );
    Ok(())
}
fn probes(dir: &Path, f: &Fixture) -> Result<Value> {
    let text = &f.questions[0].question;
    let q = query(text, &f.scope("entity", text)?.0, true);
    let m = Vectors {
        model: f.model.model.clone(),
        dimensions: f.model.dimensions,
        vectors: BTreeMap::from([(text.clone(), f.model.vectors[text].clone())]),
    };
    let mut cold = json!({});
    let mut digest = None;
    for round in 0..5 {
        for slot in 0..4 {
            let id = (round + slot) % 4;
            let mut child = Command::new(env::current_exe()?)
                .arg(dir)
                .arg("--cold")
                .arg(id.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            serde_json::to_writer(child.stdin.take().unwrap(), &(&q, &m))?;
            let output = child.wait_with_output()?;
            ensure!(output.status.success());
            let value: Value = serde_json::from_slice(&output.stdout)?;
            ensure!(*digest.get_or_insert_with(|| value["digest"].clone()) == value["digest"]);
            if round == 0 {
                cold[PLANS[id]] = json!([]);
            }
            cold[PLANS[id]].as_array_mut().unwrap().push(value);
        }
    }
    Ok(cold)
}

fn work(dir: &Path, f: &Fixture, kind: &str, reference: &Value, rounds: usize) -> Result<Value> {
    let plans: &[usize] = match kind {
        "global" | "labels" => &[0, 3],
        "entity_only" => &[0, 1],
        _ => &[0, 1, 2, 3],
    };
    let questions = if kind == "labels" {
        &f.questions[100..]
    } else {
        &f.questions[..100]
    };
    let db = Database::local(dir)?.with_embedder(Vectors {
        model: f.model.model.clone(),
        dimensions: f.model.dimensions,
        vectors: f.model.vectors.clone(),
    })?;
    let mut s = db.snapshot(None)?;
    let p = s
        .projections()?
        .into_iter()
        .find(|x| x.name == INDEX)
        .context("missing primary projection")?;
    ensure!(
        p.encoding == VectorEncoding::Int8
            && p.triples == 1341
            && p.bytes == reference["runs"]["english"]["int8_bytes"]
    );
    let mut expected = vec![];
    let mut texts = vec![];
    let mut ranks = vec![];
    // Independent reference: score all, filter with raw file membership,
    // take K, then compare all output rows including typed scores.
    for (j, q) in questions.iter().enumerate() {
        let text = &q.question;
        let (scope, keys) = f.scope(kind, text)?;
        let hits = s.search_vector_with_candidates(
            INDEX,
            &f.model.model,
            text,
            &f.model.vectors[text],
            p.triples,
            Candidates::Auto,
        )?;
        let mut hits: Vec<_> = hits
            .into_iter()
            .filter(|h| {
                keys.is_none_or(|ids| ids.contains(&h.context.statement.subject.to_string()))
            })
            .take(K)
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.iri.cmp(&b.iri)));
        let rank = hits
            .iter()
            .position(|h| {
                let t = &h.context.statement;
                t.subject.to_string() == q.subject
                    && t.predicate.to_string() == q.predicate
                    && t.object.to_string() == q.object
            })
            .map(|i| i + 1);
        if keys.is_none() {
            let group = if kind == "labels" {
                "labels"
            } else {
                "relations"
            };
            ensure!(
                json!(rank) == reference["runs"]["english"]["both"][group]["ranks"][j],
                "ranking drift"
            );
        }
        ranks.push(rank);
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
        expected.push(Answer::Select {
            vars: ["hit", "s", "p", "o", "score"].map(str::to_owned).to_vec(),
            rows,
        });
        let mut request = query(text, &scope, kind != "entity_only");
        if kind == "fixed" {
            request = request.replace(
                "GRAPH ?g { ?s ?p ?o }",
                "GRAPH <urn:dbpedia:facts> { ?s ?p ?o }",
            );
        }
        texts.push(request);
    }
    let mut runs: [Run; 4] = Default::default();
    db.take_io();
    // Load the projection and RDF pages once before timing each plan.
    for &id in plans {
        ensure!(
            execute(&db, &mut s, id, &texts[0], &mut Run::default())? == expected[0],
            "warmup mismatch {kind} {id}"
        );
    }
    let mut checks = 0;
    for round in 0..rounds {
        for (j, text) in texts.iter().enumerate() {
            for slot in 0..plans.len() {
                let id = plans[(round + slot + j) % plans.len()];
                let a = execute(&db, &mut s, id, text, &mut runs[id])?;
                ensure!(
                    a == expected[j],
                    "mismatch {kind} round={round} plan={id} j={j}"
                );
                checks += 1;
            }
        }
        eprintln!("{kind} round {} OK", round + 1);
    }
    let mut out = json!({"ranks":ranks,"checks":checks,"questions":texts.len(),"sample":texts[0],"digest":hex::encode(Sha256::digest(serde_json::to_vec(&expected)?))});
    for &i in plans {
        let m = &runs[i];
        let n = (texts.len() * rounds) as u64;
        ensure!(
            m.probes
                == if i & 2 != 0 && kind != "entity_only" {
                    n
                } else {
                    0
                }
        );
        ensure!(
            m.prefilters
                == if i & 1 != 0 && !matches!(kind, "global" | "labels") {
                    n
                } else {
                    0
                }
        );
        let median = pct(&m.us, 50);
        let p95 = pct(&m.us, 95);
        eprintln!("{kind} {} {median} us, p95 {p95} us", PLANS[i]);
        out[PLANS[i]] = json!({"p50_us":median,"p95_us":p95,"samples":m});
    }
    Ok(out)
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    ensure!(
        args.len() == 3,
        "expected directory with db, E5 query provider and reference JSON"
    );
    let dir = Path::new(&args[0]);
    if args[1] == "--cold" {
        return cold(dir, args[2].to_str().unwrap().parse()?);
    }
    ensure!(cfg!(feature = "lateral"), "requires lateral");
    let reference: Value = serde_json::from_slice(&fs::read(&args[2])?)?;
    let f = Fixture::open(dir, Path::new(&args[1]), &reference)?;
    let tmp = tempfile::tempdir_in(dir)?;
    for file in fs::read_dir(dir.join("db"))? {
        let file = file?;
        let name = file.file_name();
        let key = name.to_string_lossy();
        if key == "HEAD" || key.starts_with("tx-data-") || key.starts_with("tx-version-") {
            fs::copy(file.path(), tmp.path().join(name))?;
        }
    }
    let path = tmp.path();
    let r = Database::local(path)?.quantize_projection("planner-int8", INDEX)?;
    ensure!(r.embedded == Some(0));
    let rounds = 3;
    let mut results = json!({"projection":INDEX,"model":f.model.model,"facts_sha256":reference["facts_sha256"],"k":K,"rounds":rounds,"cold":probes(path,&f)?});
    for kind in [
        "entity_only",
        "fixed",
        "entity",
        "global",
        "labels",
        "cohort",
    ] {
        results[kind] = work(path, &f, kind, &reference, rounds)?;
    }
    println!("{results}");
    Ok(())
}
