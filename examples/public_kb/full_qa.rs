//! The local E5 worker receives only the questions and their candidates. It
//! returns references to those candidates, never plans or answer values.
use super::*;
use crate::full::GRAPH;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use s3graph::{
    planner::VectorMetrics,
    prepare::digest,
    tx::projection::{
        Embedder, Hit, LocalModel, Reranker, Statement, TripleContext, VectorEncoding,
    },
    writer::Anchor,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::File,
    io::{BufWriter, Write},
    time::Instant,
};

const INPUT: &str = "frontier.jsonl.gz";
#[path = "coverage.rs"]
pub(crate) mod coverage;
const OUTPUT: &str = "seeds.jsonl";
type Fact = [String; 3];

#[derive(Serialize, Deserialize)]
struct Frontier {
    id: String,
    catalog: String,
    text: String,
    facts: Vec<Fact>,
}
#[derive(Serialize, Deserialize)]
struct Rank {
    id: String,
    catalog: String,
    frontier: String,
    model: String,
    us: u64,
    passages: usize,
    hits: Vec<AnchorHit>,
}
#[derive(Serialize, Deserialize)]
struct AnchorHit {
    position: usize,
    evidence: Vec<usize>,
    score: f64,
    cosine: f64,
    iri: String,
}

fn statement([s, p, o]: &Fact) -> Result<Statement> {
    Ok(Statement {
        subject: s.parse()?,
        predicate: p.parse()?,
        object: o.parse()?,
    })
}
fn schema() -> Result<Vec<Statement>> {
    let raw = semantic::ontology()?;
    oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads)
        .for_slice(raw.as_bytes())
        .map(|t| {
            let q = t?;
            Ok(Statement {
                subject: q.subject.into(),
                predicate: q.predicate,
                object: q.object,
            })
        })
        .collect()
}
fn frontier() -> Result<impl Iterator<Item = Result<Frontier>>> {
    Ok(BufReader::new(GzDecoder::new(File::open(INPUT)?))
        .lines()
        .map(|s| Ok(serde_json::from_str(&s?)?)))
}
pub fn rank(passage: &str, question: &str, pool: bool) -> Result<()> {
    let passages = semantic::Cached::open(passage)?;
    let queries = LocalModel::open(question)?;
    let model = queries.model().to_owned();
    let reranker = Reranker::new(schema()?, &passages, &queries, VectorEncoding::Int8)?;
    let hash = digest(Path::new(INPUT))?;
    let mut input = frontier()?;
    let mut out = tempfile::NamedTempFile::new_in(".")?;
    for (i, q) in live::tasks()?.iter().enumerate() {
        let row = input.next().context("short candidate file")??;
        ensure!(row.id == q.id && row.text == q.text && row.facts.len() <= 192);
        let now = Instant::now();
        let facts = row
            .facts
            .iter()
            .map(statement)
            .collect::<Result<Vec<_>>>()?;
        let position = |s: &Statement| {
            facts
                .iter()
                .position(|t| s == t)
                .context("unknown statement")
        };
        let before = passages.entries();
        let hits = reranker
            .rerank(GRAPH, &row.text, facts.clone(), if pool { 64 } else { 10 })?
            .into_iter()
            .map(|h| {
                Ok(AnchorHit {
                    position: position(&h.context.statement)?,
                    evidence: h
                        .context
                        .dependencies
                        .iter()
                        .map(position)
                        .collect::<Result<_>>()?,
                    score: h.score,
                    cosine: h.cosine,
                    iri: h.iri,
                })
            })
            .collect::<Result<_>>()?;
        let r = Rank {
            id: q.id.clone(),
            catalog: row.catalog,
            frontier: hash.clone(),
            model: model.clone(),
            us: now.elapsed().as_micros() as u64,
            passages: passages.entries() - before,
            hits,
        };
        writeln!(out, "{}", serde_json::to_string(&r)?)?;
        eprintln!("rank {} {} {} {}", i + 1, q.id, r.hits.len(), r.passages);
    }
    ensure!(input.next().is_none());
    out.as_file().sync_all()?;
    out.persist_noclobber(if pool { "pool.jsonl" } else { OUTPUT })?;
    Ok(())
}

fn restore(r: &Rank, f: &Frontier) -> Result<Vec<Hit>> {
    ensure!(r.hits.len() <= 10);
    restore_pool(r, f)
}
fn restore_pool(r: &Rank, f: &Frontier) -> Result<Vec<Hit>> {
    ensure!(r.hits.len() <= 64 && r.catalog == f.catalog && r.id == f.id);
    let item = |i: &usize| statement(f.facts.get(*i).context("bad hit position")?);
    r.hits
        .iter()
        .map(|h| {
            Ok(Hit {
                iri: h.iri.clone(),
                graph: GRAPH.into(),
                score: h.score,
                cosine: h.cosine,
                context: TripleContext {
                    statement: item(&h.position)?,
                    text: String::new(),
                    dependencies: h.evidence.iter().map(item).collect::<Result<_>>()?,
                },
            })
        })
        .collect()
}

pub fn run(wait_seconds: u64) -> Result<()> {
    let tasks = live::tasks()?;
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let schema = schema()?;
    let mut rd = shortlist::index::open(&anchor)?;
    let mut temp = tempfile::NamedTempFile::new_in(".")?;
    let mut out = GzEncoder::new(BufWriter::new(&mut temp), Compression::fast());
    let selected = shortlist::index::scan(&mut rd, &anchor, &tasks)?;
    ensure!(tasks.len() == selected.len());
    for (task, entries) in tasks.iter().zip(selected) {
        let row = Frontier {
            id: task.id.clone(),
            catalog: anchor.sha256.clone(),
            text: task.text.clone(),
            facts: entries
                .into_iter()
                .map(std::sync::Arc::unwrap_or_clone)
                .collect(),
        };
        serde_json::to_writer(&mut out, &row)?;
        writeln!(out)?;
    }
    out.finish()?.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(INPUT)?;
    let hash = digest(Path::new(INPUT))?;
    eprintln!("ready {hash}");
    let wait = Instant::now();
    while !Path::new(OUTPUT).is_file() {
        ensure!(
            wait.elapsed().as_secs() < wait_seconds,
            "waiting for ranked anchors"
        );
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    let mut out = File::create_new("full.jsonl")?;
    for_rank(&anchor, &hash, |n, task, r, row, hits| {
        let record = measure(&mut rd, task, r, row, hits, &schema);
        writeln!(out, "{record}")?;
        eprintln!(
            "answer {} {} {}us error={}",
            n + 1,
            task.id,
            record["us"],
            record.get("error").is_some()
        );
        Ok(())
    })?;
    out.sync_all()?;
    Ok(())
}

fn for_rank(
    anchor: &Anchor,
    hash: &str,
    mut f: impl FnMut(usize, &shortlist::Question, &Rank, &Frontier, &[Hit]) -> Result<()>,
) -> Result<()> {
    let tasks = live::tasks()?;
    let mut ranks = BufReader::new(File::open(OUTPUT)?).lines();
    let mut inputs = frontier()?;
    let mut model = None;
    for (n, task) in tasks.iter().enumerate() {
        let row = inputs.next().context("missing candidates")??;
        let r: Rank = serde_json::from_str(&ranks.next().context("missing rank")??)?;
        ensure!(
            row.id == task.id
                && row.text == task.text
                && r.catalog == anchor.sha256
                && r.frontier == hash
                && model.get_or_insert_with(|| r.model.clone()) == &r.model
        );
        ensure!(row.catalog == anchor.sha256 && row.facts.len() <= 192);
        let hits = restore(&r, &row)?;
        f(n, task, &r, &row, &hits)?;
    }
    ensure!(ranks.next().is_none() && inputs.next().is_none());
    Ok(())
}

fn measure(
    rd: &mut s3graph::reader::Reader,
    task: &shortlist::Question,
    r: &Rank,
    row: &Frontier,
    hits: &[Hit],
    schema: &[Statement],
) -> serde_json::Value {
    rd.replay();
    let now = Instant::now();
    let mut metrics = VectorMetrics::default();
    let result = rd.answer_from_hits(&task.text, hits, schema, &mut metrics);
    let us = now.elapsed().as_micros();
    let mut record = json!({"id":task.id,"mode":"auto","us":us,"model_us":r.us,
            "passages":r.passages,"candidates":row.facts.len(),"anchors":hits.len(),
            "pin":row.catalog,"metrics":metrics,"io":rd.metrics(),"answers":[]});
    match result {
        Ok(plans) => {
            if let Some(p) = plans.first() {
                record["query"] = json!(p.sparql);
                record["answers"] = json!(
                    p.answers
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                );
            }
        }
        Err(e) => record["error"] = json!(format!("{e:#}")),
    }
    record
}

use s3graph::reader::{Interleaved, ReadLimits, Reader, SectionFilters};
use std::{env, sync::Arc};

fn reader(anchor: &Anchor, remote: bool) -> Result<Reader> {
    if !remote {
        return shortlist::index::open(anchor);
    }
    let endpoint = reqwest::Url::parse(&env::var("AWS_ENDPOINT_URL_S3")?)?;
    ensure!(
        endpoint.host_str() == Some("127.0.0.1") && endpoint.scheme() == "https",
        "the replay requires a private loopback RustFS endpoint"
    );
    let s3 = s3graph::s3::S3::from_env(env::var("QA_BUCKET")?, env::var("QA_PREFIX")?)?;
    let mut rd = Reader::open(Box::new(s3), anchor, Default::default())?;
    rd.set_read_limits(ReadLimits {
        reads: 1_000_000,
        bytes: 8 << 30,
        decoded: 32 << 30,
        seconds: 600,
    });
    Ok(rd)
}

fn resident() -> Option<u64> {
    fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|v| {
            v.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .map(|n| n * 1024)
}

struct Arm {
    name: &'static str,
    rd: Reader,
    out: File,
}

pub fn replay(dir: &Path, remote: bool) -> Result<()> {
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let schema = schema()?;
    let hash = digest(Path::new(INPUT))?;
    let now = Instant::now();
    fs::create_dir(dir)?;
    let mut arms = vec![];
    for (name, lazy, batch) in [
        ("baseline", false, false),
        ("ibf", false, false),
        ("lazy", true, false),
        ("batch", false, true),
        ("combined", true, true),
    ] {
        let mut rd = reader(&anchor, remote)?;
        rd.set_answer_expansion(lazy, batch);
        arms.push(Arm {
            name,
            rd,
            out: File::create_new(dir.join(format!("{name}.jsonl")))?,
        });
    }
    let open_s = now.elapsed().as_secs_f64();
    let start = Instant::now();
    let mut lines = BufReader::new(File::open("filters/pins")?).lines();
    ensure!(
        lines.next().context("no pin")?? == anchor.sha256,
        "wrong filter manifest"
    );
    let mut old_bytes = 0;
    let mut old = vec![];
    let filters = lines.map(|line| -> Result<_> {
        let line = line?;
        let mut fields = line.split_whitespace();
        let i = fields.next().context("segment")?.parse::<usize>()?;
        let j = fields.next().context("section")?.parse::<usize>()?;
        let pin = hex::decode(fields.next().context("digest")?)?
            .try_into()
            .ok()
            .context("pin length")?;
        ensure!(fields.next().is_none());
        let data = fs::read(format!("filters/{i}-{j}"))?;
        let part = SectionFilters::from_scratch(&data, pin)?;
        let filter = part.dictionary();
        old_bytes += filter.bytes();
        ensure!(old_bytes <= 2usize << 30);
        old.push(filter);
        Ok(part)
    });
    let bank = Arc::new(Interleaved::build(&arms[0].rd, filters, 3usize << 30)?);
    for arm in &mut arms {
        if matches!(arm.name, "ibf" | "combined") {
            arm.rd.set_interleaved(Some(bank.clone()))?;
        } else {
            for f in &old {
                arm.rd.retain_dictionary_filter(f.clone());
            }
        }
    }
    let meta = json!({"catalog":anchor.sha256,"frontier":hash,"rustfs":remote,"open_all_s":open_s,
        "open_per_arm":arms[0].rd.metrics(),"baseline_bytes":old_bytes,"ibf_bytes":bank.bytes(),
        "load_s":start.elapsed().as_secs_f64(),"shared_rss":resident(),"sections":old.len()});
    fs::write(dir.join("setup.json"), serde_json::to_vec_pretty(&meta)?)?;
    eprintln!(
        "loaded {old_bytes} dictionary and {} role bytes",
        bank.bytes()
    );
    for_rank(&anchor, &hash, |n, task, r, row, hits| {
        for k in 0..arms.len() {
            let pos = (k + n) % arms.len();
            let arm = &mut arms[pos];
            let mut record = measure(&mut arm.rd, task, r, row, hits, &schema);
            record["arm"] = json!(arm.name);
            record["order"] = json!(k);
            record["shared_rss"] = json!(resident());
            writeln!(arm.out, "{record}")?;
            eprintln!(
                "{} {} {} {}us {} reads error={}",
                n + 1,
                arm.name,
                task.id,
                record["us"],
                record["io"]["reads"],
                record.get("error").is_some()
            );
        }
        Ok(())
    })?;
    for arm in arms {
        arm.out.sync_all()?;
    }
    fs::write(dir.join("complete"), b"150\n")?;
    Ok(())
}

#[path = "ready_ibf.rs"]
mod ready_ibf;
pub mod zipper;

#[path = "cost.rs"]
pub mod cost;

#[path = "anchors.rs"]
pub(crate) mod anchors;
#[path = "policy.rs"]
pub mod policy;

#[path = "prepare_routes.rs"]
pub mod prepare_routes;
