//! Feed all checkpoints the same graph and vectors. Labels stay in the evaluator.
//! stdin is a JSON line per graph followed by [question, nodes, predicates] as
//! contiguous little-endian f32 rows. Each response lists selected edge indices.
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use s3graph::qsrag::{Features, Model, Ranking, Selection};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs::File,
    io::{self, BufRead, Read, Write},
};

#[derive(Deserialize)]
struct Graph {
    id: String,
    encoder: String,
    topics: Vec<bool>,
    predicates: usize,
    edges: Vec<[usize; 3]>,
}

fn main() -> Result<()> {
    let models = std::env::args_os()
        .skip(1)
        .map(|path| Model::load(File::open(path)?))
        .collect::<Result<Vec<_>>>()?;
    let first = models.first().context("provide at least one checkpoint")?;
    let dim = first.dimensions();
    ensure!(
        models
            .iter()
            .all(|m| m.dimensions() == dim && m.encoder() == first.encoder()),
        "incompatible checkpoints"
    );
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut header = String::new();
    let mut bytes = Vec::new();
    let mut values = Vec::new();
    let policies = [
        ("triples", Ranking::Triples),
        ("hybrid", Ranking::Hybrid),
        ("logit-paths", Ranking::LogitPaths),
        ("paths", Ranking::Paths),
    ];
    while input.read_line(&mut header)? > 0 {
        let g: Graph = serde_json::from_str(&header)?;
        header.clear();
        let n = g.topics.len();
        ensure!(g.predicates <= g.edges.len(), "invalid predicate count");
        let size = (1 + n + g.predicates)
            .checked_mul(dim * 4)
            .context("vector table too large")?;
        bytes.resize(size, 0u8);
        input.read_exact(&mut bytes)?;
        values.clear();
        values.extend(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes),
        );
        let rows: Vec<_> = values.chunks_exact(dim).collect();
        let f = Features {
            encoder: &g.encoder,
            question: rows[0],
            nodes: &rows[1..=n],
            relations: &rows[1 + n..],
            topics: &g.topics,
            triples: &g.edges,
        };
        let results = models
            .par_iter()
            .map(|model| -> Result<_> {
                let logits = model.logits(&f)?;
                let mut result = json!({});
                for (name, policy) in policies {
                    result[name] = json!({
                        "small":policy.select(&f,&logits,Selection::TopK(5))?,
                        "fixed":policy.select(&f,&logits,Selection::TopK(100))?,
                        "adaptive":policy.select(&f,&logits,Selection::default())?,
                    });
                }
                Ok(result)
            })
            .collect::<Result<Vec<_>>>()?;
        writeln!(output, "{}", json!({"id":g.id,"results":results}))?;
        output.flush()?;
    }
    Ok(())
}
