//! Offline syntax input for the Bekko benchmark. Takes only the question list and a local model.
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{env, fs, io, time::Instant};
use udpipe_rs::{Model, Word};

fn dependencies(words: &[Word]) -> Result<String> {
    ensure!(!words.is_empty(), "no tokens");
    let mut edges = Vec::with_capacity(words.len());
    for sentence in words.chunk_by(|a, b| a.sentence_id == b.sentence_id) {
        for (i, word) in sentence.iter().enumerate() {
            ensure!(word.id == i as i32 + 1, "invalid token index");
            let head = match word.head {
                0 => "ROOT",
                n if n > 0 && n != word.id => {
                    &sentence
                        .get((n - 1) as usize)
                        .context("invalid dependency head")?
                        .lemma
                }
                _ => anyhow::bail!("invalid dependency"),
            };
            edges.push(format!("{}({}, {})", word.deprel, head, word.lemma));
        }
    }
    Ok(edges.join(" "))
}

fn main() -> Result<()> {
    let [model_path, input_path]: [String; 2] = env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| anyhow::anyhow!("Usage: s3graph-udpipe MODEL.udpipe QUESTIONS.json"))?;
    let input = fs::read(input_path)?;
    let questions: Vec<Value> = serde_json::from_slice(&input)?;
    ensure!(!questions.is_empty(), "missing questions");
    let start = Instant::now();
    let model = Model::load(&model_path)?;
    let load_us = start.elapsed().as_micros();
    let mut rows = Map::new();
    let mut times = Vec::new();
    for q in questions {
        let text = q["text"].as_str().context("missing text")?;
        ensure!(
            !text.trim().is_empty() && !rows.contains_key(text),
            "empty or duplicate question"
        );
        let now = Instant::now();
        let words = model.parse(text)?;
        let syntax = dependencies(&words)?;
        let us = now.elapsed().as_micros();
        times.push(us);
        rows.insert(
            text.to_owned(),
            json!({"syntax":syntax, "us":us,"tokens":words.len()}),
        );
    }
    times.sort_unstable();
    let n = times.len();
    let summary = json!({"questions": n,"loadUs":load_us,
        "modelSha256":format!("{:x}", Sha256::digest(fs::read(model_path)?)),
        "inputSha256":format!("{:x}", Sha256::digest(&input)),
        "totalUs":times.iter().sum::<u128>(),
        "medianUs":(times[(n-1)/2] + times[n/2]) as f64 / 2.,
        "p95Us":times[(95*n).div_ceil(100)-1]});
    eprintln!("{summary}");
    serde_json::to_writer(io::stdout().lock(), &json!({"summary":summary,"rows":rows}))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn token(sentence_id: i32, id: i32, head: i32, lemma: &str, deprel: &str) -> Word {
        Word {
            id,
            head,
            sentence_id,
            lemma: lemma.into(),
            deprel: deprel.into(),
            form: String::new(),
            upostag: String::new(),
            xpostag: String::new(),
            feats: String::new(),
            misc: String::new(),
        }
    }
    #[test]
    fn heads_are_sentence_local() -> Result<()> {
        let words = [
            token(0, 1, 2, "who", "nsubj"),
            token(0, 2, 0, "found", "root"),
            token(1, 1, 0, "write", "root"),
            token(1, 2, 1, "book", "obj"),
        ];
        assert_eq!(
            dependencies(&words)?,
            "nsubj(found, who) root(ROOT, found) root(ROOT, write) obj(write, book)"
        );
        Ok(())
    }
    #[test]
    fn reject_invalid_heads() {
        assert!(dependencies(&[]).is_err());
        for head in [-1, 1, 2] {
            assert!(dependencies(&[token(0, 1, head, "word", "obj")]).is_err());
        }
    }
}
