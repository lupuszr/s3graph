//! Paired retrieval benchmark. See examples/projection/dbpedia/README.md.
use anyhow::{Context, Result, ensure};
use s3graph::tx::{
    Database, Snapshot,
    projection::{Candidates, Embedder, Hit, LocalModel, VectorEncoding},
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

const PRIMARY: &str = "urn:rank:english";
const CASES: [(&str, Candidates); 4] = [
    ("baseline", Candidates::All),
    ("filter", Candidates::Auto),
    ("int8", Candidates::All),
    ("both", Candidates::Auto),
];

#[derive(Deserialize, Serialize)]
struct Question {
    question: String,
    language: String,
    subject: String,
    predicate: String,
    object: String,
}
impl Question {
    fn target(&self) -> String {
        format!(
            "{} {} {} <urn:dbpedia:facts> .",
            self.subject, self.predicate, self.object
        )
    }
}

fn key(h: &Hit) -> String {
    let t = &h.context.statement;
    format!("{} {} {} <{}> .", t.subject, t.predicate, t.object, h.graph)
}

#[derive(Deserialize, Serialize)]
struct Probe {
    version: u64,
    case: usize,
    model: String,
    text: String,
    vector: Vec<f32>,
}
fn cold(dir: &Path) -> Result<()> {
    let p: Probe = serde_json::from_reader(io::stdin())?;
    let db = Database::local(dir)?;
    let snapshot = db.snapshot(Some(p.version))?;
    db.take_io();
    let t = Instant::now();
    let hits = snapshot.search_vector_with_candidates(
        PRIMARY,
        &p.model,
        &p.text,
        &p.vector,
        10,
        CASES[p.case].1,
    )?;
    let us = t.elapsed().as_micros();
    let io = db.take_io();
    #[cfg(unix)]
    let peak = Some(rss::rss());
    #[cfg(not(unix))]
    let peak = None::<u64>;
    println!(
        "{}",
        json!({"us":us,"peak_rss_bytes":peak,"data_reads":io.data_reads,"data_bytes":io.data_read_bytes,"reads":io.reads,"bytes":io.read_bytes,"first":hits[0].iri})
    );
    Ok(())
}

fn probe(dir: &Path, p: Probe) -> Result<Value> {
    let mut child = Command::new(env::current_exe()?)
        .arg(dir)
        .arg("--probe")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    serde_json::to_writer(child.stdin.take().unwrap(), &p)?;
    let result = child.wait_with_output()?;
    ensure!(result.status.success(), "probe failed");
    Ok(serde_json::from_slice(&result.stdout)?)
}
fn quantile(mut times: Vec<u64>, pct: usize) -> u64 {
    times.sort_unstable();
    times[(times.len() * pct).div_ceil(100) - 1]
}
fn timed(
    dir: &Path,
    versions: [u64; 2],
    model: &str,
    qs: &[Question],
    vs: &[Vec<f32>],
) -> Result<Value> {
    let mut cold = vec![Vec::new(); 4];
    for round in 0..8 {
        for slot in 0..4 {
            let i = (round + slot) % 4;
            cold[i].push(probe(
                dir,
                Probe {
                    version: versions[i / 2],
                    case: i,
                    model: model.to_owned(),
                    text: qs[0].question.clone(),
                    vector: vs[0].clone(),
                },
            )?);
        }
    }
    let db = Database::local(dir)?;
    let snaps = [
        db.snapshot(Some(versions[0]))?,
        db.snapshot(Some(versions[1]))?,
    ];
    let mut samples = vec![Vec::new(); 4];
    for round in 0..=5 {
        db.take_io();
        for (j, (q, v)) in qs.iter().zip(vs).enumerate() {
            for slot in 0..4 {
                let i = (slot + round + j) % 4;
                let t = Instant::now();
                let hits = snaps[i / 2].search_vector_with_candidates(
                    PRIMARY,
                    model,
                    &q.question,
                    v,
                    10,
                    CASES[i].1,
                )?;
                let us = t.elapsed().as_micros() as u64;
                ensure!(hits.len() == 10);
                if j == 0 {
                    ensure!(cold[i].iter().all(|c| c["first"] == hits[0].iri));
                }
                if round != 0 {
                    samples[i].push(us);
                }
            }
        }
        if round != 0 {
            ensure!(db.take_io().data_reads == 0, "warm read missed");
        }
    }
    let mut out = json!({});
    for (i, (name, _)) in CASES.iter().enumerate() {
        let median = |key: &str| {
            cold[i]
                .iter()
                .map(|v| v[key].as_u64())
                .collect::<Option<Vec<_>>>()
                .map(|v| quantile(v, 50))
        };
        out[name] = json!({"cold_us":median("us"),"peak_rss_bytes":median("peak_rss_bytes"),"cold":cold[i],
            "warm_us":quantile(samples[i].clone(),50),"p95_us":quantile(samples[i].clone(),95),"samples_us":samples[i]});
    }
    Ok(out)
}

fn quality(
    snapshot: &Snapshot,
    name: &str,
    model: &str,
    qs: &[Question],
    vs: &[Vec<f32>],
    ids: &BTreeMap<&str, usize>,
    mode: Candidates,
) -> Result<Value> {
    let mut index = BTreeMap::new();
    let mut ranks = Vec::new();
    let mut winners = Vec::new();
    let mut counts = Vec::new();
    for (q, v) in qs.iter().zip(vs) {
        let hits =
            snapshot.search_vector_with_candidates(name, model, &q.question, v, ids.len(), mode)?;
        if mode == Candidates::All {
            ensure!(hits.len() == ids.len());
        }
        let target = ids[q.target().as_str()];
        let mut rank = None;
        for (i, h) in hits.iter().enumerate() {
            let id = *index
                .entry(h.iri.clone())
                .or_insert_with(|| ids[key(h).as_str()]);
            if id == target {
                rank = Some(i + 1);
            }
        }
        ranks.push(rank);
        counts.push(hits.len());
        winners.push(hits.first().map(|h| index[&h.iri]));
    }
    let summary = |lang: Option<&str>| {
        let selected: Vec<_> = ranks
            .iter()
            .zip(qs)
            .filter(|(_, q)| lang.is_none_or(|l| l == q.language))
            .map(|(r, _)| *r)
            .collect();
        let hits = |k| selected.iter().flatten().filter(|&&r| r <= k).count();
        json!({"n":selected.len(),"hit1":hits(1),"hit3":hits(3),"hit10":hits(10),
            "missing":selected.iter().filter(|r|r.is_none()).count(),
            "mrr":selected.iter().flatten().map(|r|1. / *r as f64).sum::<f64>()/selected.len() as f64})
    };
    Ok(
        json!({"all":summary(None),"en":summary(Some("en")),"sr":summary(Some("sr")),
      "ranks":ranks,"best":winners,"candidates":counts}),
    )
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    ensure!(
        args.len() >= 2,
        "expected run directory, query provider and E5 reference JSON"
    );
    let dir = Path::new(&args[0]);
    if args[1] == "--probe" {
        return cold(dir);
    }
    let reference: Value =
        serde_json::from_slice(&fs::read(args.get(2).context("missing reference")?)?)?;
    let facts = fs::read_to_string(dir.join("facts.nq"))?;
    let digest = hex::encode(Sha256::digest(facts.as_bytes()));
    ensure!(reference["facts_sha256"] == digest);
    let ids: BTreeMap<_, _> = facts.lines().enumerate().map(|(i, t)| (t, i)).collect();
    ensure!(ids.len() == 1341);
    let raw = fs::read(dir.join("questions.json"))?;
    ensure!(
        hex::encode(Sha256::digest(&raw))
            == "0bb6556316325513042b6fe69d20aea14147e48c6dbdedb344cdbd219a304023"
    );
    let mut qs: Vec<Question> = serde_json::from_slice(&raw)?;
    ensure!(serde_json::to_value(&qs)? == reference["questions"]);
    let n = qs.len();
    let label = "<http://www.w3.org/2000/01/rdf-schema#label>";
    for i in (0..n).step_by(2) {
        let s = qs[i].subject.clone();
        let local = s
            .strip_prefix("<http://dbpedia.org/resource/")
            .unwrap()
            .trim_end_matches('>');
        let prefix = format!("{s} {label} ");
        let object = facts
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .context("no label")?
            .strip_suffix(" <urn:dbpedia:facts> .")
            .unwrap();
        for (lang, question) in [
            ("en", format!("What is the label for {local}?")),
            ("sr", format!("Kako se zove entitet {local}?")),
        ] {
            qs.push(Question {
                question,
                language: lang.into(),
                subject: s.clone(),
                predicate: label.into(),
                object: object.into(),
            });
        }
    }
    let provider = LocalModel::open(&args[1])?;
    let model = provider.model();
    ensure!(reference["model"] == model && reference["dimensions"] == provider.dimensions());
    let mut vs = vec![];
    for batch in qs.chunks(64) {
        vs.extend(
            provider.embed(
                &batch
                    .iter()
                    .map(|q| q.question.as_str())
                    .collect::<Vec<_>>(),
            )?,
        );
    }
    ensure!(vs.len() == qs.len());
    // A static benchmark fixture only. Never write to the source database.
    let tmp = tempfile::tempdir_in(dir)?;
    for file in fs::read_dir(dir.join("db"))? {
        let f = file?;
        let name = f.file_name();
        let key = name.to_string_lossy();
        if key == "HEAD" || key.starts_with("tx-data-") || key.starts_with("tx-version-") {
            fs::copy(f.path(), tmp.path().join(name))?;
        }
    }
    let db = Database::local(tmp.path())?;
    let original = db.snapshot(None)?;
    let projections = original.projections()?;
    ensure!(projections.iter().any(|p| p.name == PRIMARY));
    let mut runs = json!({});
    for (i, p) in projections.iter().enumerate() {
        let name = p
            .name
            .strip_prefix("urn:rank:")
            .context("unexpected projection")?;
        ensure!(
            p.model == model
                && p.encoding == VectorEncoding::F32
                && p.triples == ids.len()
                && reference["runs"][name]["bytes"] == p.bytes
        );
        db.take_io();
        let t = Instant::now();
        let result = db.quantize_projection(&format!("ablation-{i}"), &p.name)?;
        let us = t.elapsed().as_micros();
        ensure!(result.embedded == Some(0) && result.reused == Some(p.vectors));
        runs[name] = json!({"conversion_us":us,"conversion_io":db.take_io(),"vectors":p.vectors,"f32_bytes":p.bytes,"ontology_version":p.ontology_version});
    }
    let compressed = db.snapshot(None)?;
    let timing = timed(
        tmp.path(),
        [original.version, compressed.version],
        model,
        &qs[..n],
        &vs[..n],
    )?;
    for p in compressed.projections()? {
        let name = p.name.strip_prefix("urn:rank:").unwrap();
        ensure!(
            p.encoding == VectorEncoding::Int8
                && runs[name]["f32_bytes"] == p.bytes + (3 * p.dimensions * p.vectors) as u64
        );
        runs[name]["int8_bytes"] = json!(p.bytes);
        for (i, (case, mode)) in CASES.iter().enumerate() {
            let snapshot = if i < 2 { &original } else { &compressed };
            let relations = quality(snapshot, &p.name, model, &qs[..n], &vs[..n], &ids, *mode)?;
            if i == 0 {
                for j in 0..n {
                    let expected = &reference["runs"][name]["outcomes"][j];
                    ensure!(
                        relations["ranks"][j] == expected["rank"]
                            && relations["best"][j] == expected["best"],
                        "baseline drift at {name} {j}"
                    );
                }
            }
            let labels = quality(snapshot, &p.name, model, &qs[n..], &vs[n..], &ids, *mode)?;
            eprintln!(
                "{name} {case} {} labels {}",
                relations["all"], labels["all"]["hit1"]
            );
            runs[name][case] = json!({"relations":relations,"labels":labels});
        }
    }
    println!(
        "{}",
        json!({"model":model,"dimensions":provider.dimensions(),"facts_sha256":digest,
        "relations":qs[..n],"labels":qs[n..],"runs":runs,"timing":timing,"timed_projection":PRIMARY})
    );
    Ok(())
}
