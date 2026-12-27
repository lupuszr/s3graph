//! Evaluate frozen rankings. Nothing in retrieval or vector indexing reads qrels.
use super::*;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
type Grades = HashMap<String, u8>;
fn dcg(items: &[u8], k: usize) -> f64 {
    items
        .iter()
        .take(k)
        .enumerate()
        .map(|(i, &g)| g as f64 / ((i + 2) as f64).log2())
        .sum()
}
fn scores(rank: &[&str], gold: &Grades) -> [f64; 6] {
    let mut ideal = gold.values().copied().collect::<Vec<_>>();
    ideal.sort_unstable_by(|a, b| b.cmp(a));
    let grades: Vec<_> = rank
        .iter()
        .map(|e| gold.get(*e).copied().unwrap_or_default())
        .collect();
    let hits = |k| grades.iter().take(k).filter(|g| **g > 0).count() as f64;
    [
        dcg(&grades, 10) / dcg(&ideal, 10),
        dcg(&grades, 100) / dcg(&ideal, 100),
        hits(1),
        f64::from(hits(10) > 0.),
        f64::from(hits(20) > 0.),
        hits(20) / ideal.iter().filter(|g| **g > 0).count() as f64,
    ]
}
fn rank(row: &Value) -> Result<Vec<&str>> {
    row["rank"]
        .as_array()
        .context("rank")?
        .iter()
        .map(|v| v.as_str().context("IRI"))
        .collect()
}
pub fn report() -> Result<()> {
    let mut gold = HashMap::<String, Grades>::new();
    for line in fs::read_to_string("qrels-v2.txt")?.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() == 4 && fields[2].starts_with("<dbpedia:"));
        let iri = fields[2].replacen("<dbpedia:", "<http://dbpedia.org/resource/", 1);
        let grade = fields[3].parse::<u8>()?;
        ensure!(
            grade <= 2
                && gold
                    .entry(fields[0].into())
                    .or_default()
                    .insert(iri, grade)
                    .is_none()
        );
    }
    let bm: Value = serde_json::from_slice(&fs::read("bm25.json")?)?;
    let rows = bm["runs"].as_array().context("BM25 ranks")?;
    let rr = fs::read_to_string("rerank.jsonl")?;
    let mut times = vec![];
    let mut per_query = vec![];
    let mut wins = [0usize; 3];
    let mut totals = [[0.; 6]; 2];
    ensure!(rows.len() == 467 && rr.lines().count() == rows.len() && gold.len() == rows.len());
    for (a, line) in rows.iter().zip(rr.lines()) {
        let b: Value = serde_json::from_str(line)?;
        ensure!(a["id"] == b["id"]);
        let g = gold
            .remove(a["id"].as_str().context("id")?)
            .context("unknown or repeated ID")?;
        ensure!(g.values().any(|v| *v > 0));
        let first = rank(a)?;
        let mut second = rank(&b)?;
        let k = 20.min(first.len());
        let set = |ls: &[&str]| ls.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        ensure!(
            k > 0
                && set(&first).len() == first.len()
                && second.len() == k
                && set(&first[..k]) == set(&second)
        );
        second.extend_from_slice(&first[k..]);
        let metrics = [scores(&first, &g), scores(&second, &g)];
        for (rows, total) in metrics.iter().zip(&mut totals) {
            for (x, y) in rows.iter().zip(total) {
                *y += x;
            }
        }
        let d = metrics[1][0] - metrics[0][0];
        wins[if d.abs() < 1e-12 {
            1
        } else if d > 0. {
            0
        } else {
            2
        }] += 1;
        times.push(b["us"].as_u64().context("time")?);
        per_query.push(json!({"id":a["id"],"bm25":metrics[0][0],"e5":metrics[1][0],"us":b["us"],"cosines":b["cosines"]}));
    }
    let n = rows.len() as f64;
    times.sort_unstable();
    let summary = totals.map(|[d10, d100, h1, h10, h20, r20]| {
        json!({
            "ndcg10": d10/n, "ndcg100": d100/n,
            "hit1": h1 as usize, "hit10": h10 as usize, "hit20": h20 as usize,
            "recall20": r20/n
        })
    });
    let read = |name: &str| -> Result<Vec<Value>> {
        fs::read_to_string(name)?
            .lines()
            .map(|s| Ok(serde_json::from_str(s)?))
            .collect()
    };
    let qa = read("qald.jsonl")?;
    ensure!(qa.len() == 150);
    let count = |f: fn(&Value) -> bool| qa.iter().filter(|x| f(x)).count();
    let result = json!({
        "qald9": {
            "questions": qa.len(),
            "unmodified": count(|x| x["raw"] == true),
            "exact": count(|x| x["exact"] == true),
            "partial": count(|x| x["tp"] != 0 && x["exact"] == false),
            "errors": count(|x| !x["error"].is_null()),
            "mean_set_f1": qa.iter().map(|x| x["f1"].as_f64().unwrap()).sum::<f64>() / qa.len() as f64
        },
        "entity_v2": {
            "corpus": bm["entities"], "queries": rows.len(),
            "bm25": summary[0], "bm25_e5": summary[1],
            "ndcg10_win_tie_loss": wins,
            "rerank_median_us": times[times.len()/2],
            "rerank_p95_us": times[(times.len()*95).div_ceil(100)-1]
        }
    });
    fs::write("entity-scores.json", serde_json::to_vec(&per_query)?)?;
    fs::write("summary.json", serde_json::to_vec_pretty(&result)?)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
#[test]
fn unseen_relevant_entities_reduce_ndcg() {
    let g = Grades::from([("a".into(), 2), ("b".into(), 1)]);
    let m = scores(&["b", "unjudged"], &g);
    assert!((m[0] - 1. / (2. + 1. / 3f64.log2())).abs() < 1e-12);
    assert_eq!(m[5], 0.5);
}
