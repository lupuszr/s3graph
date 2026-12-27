//! Reuse immutable E5 results across the paired arms. The grader runs separately.
use super::*;
use oxrdf::NamedNode;
use s3graph::tx::projection::anchors::{Lexicon, Names};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
#[derive(clap::Args)]
pub struct Build {
    out: PathBuf,
    #[arg(long)]
    passage: PathBuf,
}
pub fn build(b: Build) -> Result<()> {
    let a: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let t = Instant::now();
    let rd = reader(&a, false)?;
    let model = LocalModel::open(&b.passage)?;
    let names = Names {
        aliases: vec![NamedNode::new("http://xmlns.com/foaf/0.1/nick")?],
        redirects: vec![NamedNode::new(
            "http://dbpedia.org/ontology/wikiPageRedirects",
        )?],
    };
    let l = Lexicon::scan(&rd, GRAPH, &schema()?, &names)?;
    let scan = t.elapsed();
    fs::create_dir(&b.out)?;
    let meta = b.out.join("names.json");
    fs::write(&meta, serde_json::to_vec(&l)?)?;
    eprintln!("encoding {} names", l.inputs().len());
    let start = Instant::now();
    let v = l.encode(&model)?;
    let embed = start.elapsed();
    fs::write(b.out.join("rows.i8"), &v)?;
    let sha = hex::encode(Sha256::digest(&v));
    let idx = l.attach(model.model(), model.dimensions(), v)?;
    let info = json!({"format":"s3graph-anchor-replay-1","model":model.model(),"dim":model.dimensions(),"catalog":a.sha256,
        "schema":digest(Path::new("ontology.nt"))?,"names":digest(&meta)?,"bytes":meta.metadata()?.len(),
        "vectors":sha,"vector_bytes":idx.vector_bytes(),"labels":idx.counts(),"scan_us":scan.as_micros(),"encode_us":embed.as_micros(),"us":t.elapsed().as_micros(),"io":rd.metrics()});
    fs::write(b.out.join("build.json"), serde_json::to_vec_pretty(&info)?)?;
    println!("{info}");
    Ok(())
}

use s3graph::tx::projection::{
    Vectors,
    anchors::{AnchorIndex, AnchorInput, AnchorOptions},
};
use serde_json::Value;

#[derive(clap::Args)]
pub struct Replay {
    out: PathBuf,
    #[arg(long)]
    entities: bool,
    #[arg(long)]
    ontology: bool,
    #[arg(long)]
    bidirectional: bool,
    #[arg(long)]
    diversity: bool,
    #[arg(long)]
    rustfs: bool,
    #[arg(long)]
    ranked: bool,
    #[arg(long, default_value_t = 128)]
    extra_reads: u64,
}

fn load(a: &Anchor, q: &Vectors) -> Result<AnchorIndex> {
    let meta: Value = serde_json::from_slice(&fs::read("labels/build.json")?)?;
    let names = fs::read("labels/names.json")?;
    let rows = fs::read("labels/rows.i8")?;
    ensure!(
        meta["format"] == "s3graph-anchor-replay-1"
            && meta["catalog"] == a.sha256
            && meta["schema"] == digest(Path::new("ontology.nt"))?
            && meta["model"] == q.model()
            && meta["dim"] == q.dimensions()
            && meta["names"] == hex::encode(Sha256::digest(&names))
            && meta["vectors"] == hex::encode(Sha256::digest(&rows)),
        "incompatible label index"
    );
    let dict: Lexicon = serde_json::from_slice(&names)?;
    dict.attach(q.model(), q.dimensions(), rows.into())
}

pub fn run(r: Replay) -> Result<()> {
    let start = Instant::now();
    let a: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let hash = digest(Path::new(INPUT))?;
    let schema = schema()?;
    let mut rd = reader(&a, r.rustfs)?;
    rd.set_interleaved(Some(zipper::bank(&rd, &a)?))?;
    rd.set_answer_expansion(true, true);
    let options = AnchorOptions {
        entities: r.entities,
        ontology: r.ontology,
        bidirectional: r.bidirectional,
        diversity: r.diversity,
    };
    let queries = (r.ranked || r.entities || r.ontology)
        .then(|| Vectors::load("vec/questions.json"))
        .transpose()?;
    let ranker = r
        .ranked
        .then(|| policy::load(Path::new("model.json"), Path::new("vec")))
        .transpose()?;
    let labels = (r.entities || r.ontology)
        .then(|| load(&a, queries.as_ref().unwrap()))
        .transpose()?;
    let mut pool = r
        .diversity
        .then(|| File::open("pool.jsonl").map(|f| BufReader::new(f).lines()))
        .transpose()?;
    let setup = json!({"options":options,"ranked":r.ranked,"rustfs":r.rustfs,"extra_reads":r.extra_reads,
        "label_counts":labels.as_ref().map(AnchorIndex::counts),"setup_us":start.elapsed().as_micros(),"catalog":a.sha256,"frontier":hash,"seeds":digest(Path::new(OUTPUT))?,"open":rd.metrics()});
    fs::create_dir(&r.out)?;
    fs::write(r.out.join("setup.json"), serde_json::to_vec_pretty(&setup)?)?;
    let mut file = BufWriter::new(File::create_new(r.out.join("rows.jsonl"))?);
    for_rank(&a, &hash, |_, task, rank, frontier, initial| {
        let mut ranked = initial.to_vec();
        let mut mismatch = 0;
        if let Some(lines) = &mut pool {
            let p: Rank = serde_json::from_str(&lines.next().context("short E5 pool")??)?;
            ensure!(p.frontier == hash && p.model == rank.model, "changed pool");
            let wider = restore_pool(&p, frontier)?;
            mismatch = initial
                .iter()
                .zip(&wider)
                .filter(|(a, b)| a.iri != b.iri)
                .count();
            ensure!(wider.len() >= initial.len(), "pool lost original anchors");
            ensure!(mismatch == 0, "wider pool does not match control anchors");
            // Retain the original winners and their exact scores in every arm.
            ranked.extend(
                wider
                    .into_iter()
                    .filter(|h| !initial.iter().any(|i| i.iri == h.iri)),
            );
            ranked.truncate(64);
        }
        let facts = frontier
            .facts
            .iter()
            .map(statement)
            .collect::<Result<Vec<_>>>()?;
        rd.replay();
        let now = Instant::now();
        let q = queries
            .as_ref()
            .map(|qs| -> Result<_> {
                ensure!(qs.model() == rank.model, "wrong query encoder");
                qs.vectors.get(&task.text).context("missing question")
            })
            .transpose()?;
        let question = ranker
            .as_ref()
            .map(|m| m.from_vector(&task.text, &rank.model, q.unwrap().clone()))
            .transpose()?;
        let batch = rd.anchors(AnchorInput {
            graph: GRAPH,
            question: &task.text,
            schema: &schema,
            ranked: &ranked,
            frontier: &facts,
            options,
            vector: labels
                .as_ref()
                .map(|i| (i, rank.model.as_str(), q.unwrap().as_slice())),
            extra_reads: r.extra_reads,
        })?;
        let prep = now.elapsed().as_micros();
        let candidate = rd.metrics();
        let mut metrics = VectorMetrics::default();
        let answers = batch.plans(1, question.as_ref(), &mut metrics)?;
        let elapsed = now.elapsed().as_micros();
        let mut row = json!({"id":task.id,"mode":"auto","us":elapsed,"prepare_us":prep,"pool_mismatch":mismatch,
            "selected":batch.hits().iter().map(|h|&h.context.statement).collect::<Vec<_>>(),"anchors":batch.stats(),"io":rd.metrics(),
            "anchor_io":{"gets":candidate.gets,"reads":candidate.reads,"bytes":candidate.bytes},"metrics":metrics,"answers":[]});
        if let Some(p) = answers.first() {
            row["answers"] = json!(
                p.answers
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
            row["query"] = json!(p.sparql);
        }
        writeln!(file, "{row}")?;
        Ok(())
    })?;
    if let Some(mut lines) = pool {
        ensure!(lines.next().is_none(), "extra pool rows")
    }
    file.flush()?;
    Ok(())
}
