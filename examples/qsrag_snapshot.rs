//! Run the same Rust retriever on a plain, immutable benchmark snapshot.
use anyhow::Result;
use clap::Parser;
use oxrdf::NamedNode;
use s3graph::{
    qsrag::{Model, Ranking, Request, Selection},
    reader::Reader,
    store::Local,
    tx::projection::{Embedder, LocalModel, Vectors},
};
use std::{
    fs,
    io::{BufWriter, Write},
    path::PathBuf,
};

#[derive(Parser)]
struct Args {
    snapshot: PathBuf,
    weights: PathBuf,
    #[arg(long, required_unless_present = "vectors", conflicts_with = "vectors")]
    embedder: Option<PathBuf>,
    #[arg(long)]
    vectors: Option<PathBuf>,
    #[arg(long, required = true)]
    topic: Vec<String>,
    #[arg(long, default_value = "urn:dbpedia:facts")]
    graph: String,
    #[arg(long, default_value_t = 2)]
    hops: usize,
    #[arg(long, default_value_t = 100001)]
    max_candidates: usize,
    /// Retain incident triples of high-degree nodes without expanding their neighbors.
    #[arg(long)]
    fanout_limit: Option<usize>,
    /// Set a fixed evidence budget instead of the mass-based cutoff.
    #[arg(long)]
    top_k: Option<usize>,
    /// Use fixed suffix scoring instead of the adaptive default.
    #[arg(long)]
    paths: bool,
    /// Rank complete chains with a cost for branching at intermediate nodes.
    #[arg(long)]
    whole_chains: bool,
    /// Discount repeated predicate/object pairs.
    #[arg(long)]
    diversify: bool,
    /// Route the current shortlist to one path strategy (default).
    #[arg(long, conflicts_with_all = ["whole_chains", "diversify"])]
    adaptive_ranking: bool,
    /// Write per-candidate attention and ranking to a new JSONL file.
    #[arg(long)]
    trace: Option<PathBuf>,
    question: String,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let pin = serde_json::from_slice(&fs::read(args.snapshot.join("pin.json"))?)?;
    let reader = Reader::open(Box::new(Local(args.snapshot)), &pin, Default::default())?;
    let model = Model::load(fs::File::open(args.weights)?)?;
    let encoder: Box<dyn Embedder> = if let Some(v) = args.vectors {
        Box::new(Vectors::load(v)?)
    } else {
        Box::new(LocalModel::open(args.embedder.expect("required by clap"))?)
    };
    let request = Request {
        question: &args.question,
        graph: Some(NamedNode::new(args.graph)?),
        topics: args
            .topic
            .into_iter()
            .map(NamedNode::new)
            .collect::<Result<_, _>>()?,
        hops: args.hops,
        max_candidates: args.max_candidates,
        selection: args.top_k.map_or_else(Selection::default, Selection::TopK),
        ranking: if !args.adaptive_ranking && (args.paths || args.whole_chains || args.diversify) {
            Ranking::paths(args.whole_chains, args.diversify)
        } else {
            Ranking::default()
        },
    };
    let encoder = encoder.as_ref();
    let hits = match (args.trace, args.fanout_limit) {
        (None, Some(limit)) => model.retrieve_with_fanout_limit(&reader, encoder, &request, limit),
        (None, None) => model.retrieve(&reader, encoder, &request),
        (Some(path), limit) => {
            let explanation = match limit {
                Some(limit) => model.explain_with_fanout_limit(&reader, encoder, &request, limit),
                None => model.explain(&reader, encoder, &request),
            };
            explanation.and_then(|explanation| {
                let mut file = BufWriter::new(fs::File::create_new(path)?);
                for edge in explanation.ranking {
                    serde_json::to_writer(&mut file, &edge)?;
                    file.write_all(b"\n")?;
                }
                file.flush()?;
                Ok(explanation.evidence)
            })
        }
    };
    eprintln!("{}", serde_json::to_string(&reader.metrics())?);
    println!("{}", serde_json::to_string(&hits?)?);
    Ok(())
}
