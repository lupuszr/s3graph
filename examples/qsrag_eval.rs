//! Run the Rust retriever on the same graphs and frozen embeddings as the trainer.
use anyhow::{Context, Result, ensure};
use s3graph::qsrag::{Features, Model, Ranking, Selection};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    time::Instant,
};

#[derive(Deserialize)]
struct Row {
    id: String,
    question: String,
    topics: HashSet<String>,
    graph: Vec<[String; 3]>,
}

#[derive(Deserialize)]
struct Encoder {
    model: String,
    dimensions: usize,
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().context("expected an experiment directory")?);
    let mode = args.next().unwrap_or_else(|| "auto".into());
    let ranking = match mode.as_str() {
        "triples" => Ranking::Triples,
        "hybrid" => Ranking::Hybrid,
        "logit-paths" => Ranking::LogitPaths,
        "paths" => Ranking::Paths,
        "chains" => Ranking::Chains,
        "diverse" => Ranking::DiversePaths,
        "both" => Ranking::DiverseChains,
        "auto" => Ranking::default(),
        _ => anyhow::bail!("unknown ranking mode: {mode}"),
    };
    ensure!(args.next().is_none(), "unexpected argument");
    let model = Model::load(File::open(root.join("weights.json"))?)?;
    let encoder: Encoder = serde_json::from_reader(File::open(root.join("encoder.json"))?)?;
    ensure!(
        model.encoder() == encoder.model && model.dimensions() == encoder.dimensions,
        "wrong encoder"
    );
    let texts: Vec<String> =
        serde_json::from_reader(BufReader::new(File::open(root.join("texts.json"))?))?;
    let ids: HashMap<_, _> = texts.iter().enumerate().map(|(i, t)| (t, i)).collect();
    let mut file = BufReader::new(File::open(root.join("vectors.f32"))?);
    let count = ids
        .len()
        .checked_mul(encoder.dimensions)
        .context("table too large")?;
    ensure!(
        ids.len() == texts.len()
            && Some(file.get_ref().metadata()?.len()) == (count as u64).checked_mul(4),
        "invalid vector table"
    );
    let mut vectors = Vec::with_capacity(count);
    let mut row = vec![0; encoder.dimensions * 4];
    for _ in 0..ids.len() {
        file.read_exact(&mut row)?;
        vectors.extend(
            row.as_chunks::<4>()
                .0
                .iter()
                .map(|v| f32::from_le_bytes(*v)),
        );
    }
    let lookup = |text: &String| -> Result<&[f32]> {
        let i = ids.get(text).context("missing text")? * encoder.dimensions;
        Ok(&vectors[i..i + encoder.dimensions])
    };
    let mut out = BufWriter::new(io::stdout().lock());
    for line in BufReader::new(File::open(root.join("test.jsonl"))?).lines() {
        let row: Row = serde_json::from_str(&line?)?;
        let mut nodes = HashMap::new();
        let mut relations = HashMap::new();
        let mut edges = Vec::new();
        for [h, r, t] in &row.graph {
            let ni = nodes.len();
            let i = *nodes.entry(h).or_insert(ni);
            let nr = relations.len();
            let j = *relations.entry(r).or_insert(nr);
            let nt = nodes.len();
            let k = *nodes.entry(t).or_insert(nt);
            edges.push([i, j, k]);
        }
        let mut entities = vec![&[][..]; nodes.len()];
        let mut topics = vec![false; nodes.len()];
        for (node, i) in nodes {
            entities[i] = lookup(node)?;
            topics[i] = row.topics.contains(node);
        }
        let mut rels = vec![&[][..]; relations.len()];
        for (r, i) in relations {
            rels[i] = lookup(r)?;
        }
        let features = Features {
            encoder: &encoder.model,
            question: lookup(&row.question)?,
            nodes: &entities,
            topics: &topics,
            relations: &rels,
            triples: &edges,
        };
        let start = Instant::now();
        let logits = model.logits(&features)?;
        let selection_start = Instant::now();
        let (fixed, fixed_decision) =
            ranking.select_with_decision(&features, &logits, Selection::TopK(100))?;
        let fixed_ms = selection_start.elapsed().as_secs_f64() * 1000.;
        let top100_ms = start.elapsed().as_secs_f64() * 1000.;
        let (adaptive, adaptive_decision) =
            ranking.select_with_decision(&features, &logits, Selection::default())?;
        let ms = start.elapsed().as_secs_f64() * 1000.;
        // A path that fits a 100-edge budget may not fit the final slot of five.
        let (small, small_decision) =
            ranking.select_with_decision(&features, &logits, Selection::TopK(5))?;
        let cosine: Vec<_> = rels
            .iter()
            .map(|r| {
                r.iter()
                    .zip(features.question)
                    .map(|(x, y)| x * y)
                    .sum::<f32>()
            })
            .collect();
        let baseline: Vec<_> = edges.iter().map(|[_, r, _]| cosine[*r]).collect();
        let matched = if adaptive.is_empty() {
            Vec::new()
        } else {
            Selection::TopK(adaptive.len()).select(&baseline)?
        };
        let baseline = Selection::TopK(100).select(&baseline)?;
        let mut output = json!({"id":row.id, "logits":logits, "fixed":fixed, "adaptive":adaptive,
                   "baseline":baseline, "matched":matched, "ms":ms, "mode":mode,
                   "small":small, "fixed_ms":fixed_ms, "top100_ms":top100_ms});
        if ranking == Ranking::AdaptivePaths {
            output["decisions"] =
                json!({"fixed":fixed_decision,"adaptive":adaptive_decision,"small":small_decision});
        }
        writeln!(out, "{output}")?;
    }
    out.flush()?;
    Ok(())
}
