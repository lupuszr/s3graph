//! Exhaust the reachable join choices at a fixed pattern order. Test-only so
//! forcing a plan adds no production API, environment option or runtime branch.
use crate::{query::Answer, reader::Reader, store::Local};
use anyhow::{Result, ensure};
use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{cell::Cell, env, fs, io::Write, path::PathBuf, time::Instant};

thread_local! {
    static MASK: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(super) fn select(step: usize, proposed: bool) -> bool {
    MASK.get().map_or(proposed, |m| m & (1 << (step - 1)) != 0)
}

fn run(rd: &mut Reader, query: &str, mask: Option<usize>, reference: &Value) -> Result<Value> {
    rd.replay();
    MASK.set(mask);
    let start = Instant::now();
    let result = rd.query(query);
    let ns = start.elapsed().as_nanos();
    MASK.set(None);
    let Answer::Select { vars, mut rows } = result? else {
        anyhow::bail!("expected SELECT")
    };
    rows.sort_unstable();
    let bytes = serde_json::to_vec(&(&vars, &rows))?;
    ensure!(bytes.is_ascii(), "this fixture uses ASCII bindings");
    let digest = hex::encode(Sha256::digest(&bytes));
    ensure!(reference["sha256"] == digest && reference["rows"] == rows.len());
    let metrics = rd.metrics();
    ensure!(metrics.joins.len() < 128, "incomplete decision trace");
    // A large left input can be split into batches. The forced alternative
    // applies one strategy per join step, regardless of batch count.
    let mut plan = Vec::new();
    let mut batches = Vec::new();
    for d in &metrics.joins {
        let i = d.step - 1;
        let strategy = if d.strategy == "hash" { 'H' } else { 'L' };
        if i >= plan.len() {
            plan.resize(i + 1, '-');
            batches.resize(i + 1, 0);
        }
        if plan[i] == '-' {
            plan[i] = strategy;
        }
        if plan[i] != strategy {
            plan[i] = 'M';
        }
        batches[i] += 1;
    }
    let plan: String = plan.into_iter().collect();
    ensure!(!plan.contains('-'));
    Ok(
        json!({"ns":ns,"plan":plan,"calls":metrics.calls,"reads":metrics.reads,
              "sha256":digest,"batches":batches}),
    )
}

#[test]
#[ignore = "requires the local LUBM fixture, see benches/lubm/README.md"]
fn compare_operators() -> Result<()> {
    let dir = PathBuf::from(env::var("S3GRAPH_LUBM")?);
    let snapshot = dir.join("snapshot");
    let pin = serde_json::from_slice(&fs::read(snapshot.join("pin.json"))?)?;
    let reference: Value = serde_json::from_slice(&fs::read(dir.join("answers.json"))?)?;
    let source: Value = serde_json::from_slice(&fs::read(dir.join("input.json"))?)?;
    let mut output = fs::File::create_new(dir.join("choices.jsonl"))?;
    let mut rng = StdRng::seed_from_u64(226);
    for i in 1..=14 {
        let id = format!("q{i:02}");
        let query = fs::read_to_string(dir.join(format!("queries/{id}.rq")))?;
        let mut rd = Reader::open(Box::new(Local(snapshot.clone())), &pin, Default::default())?;
        if source["universities"] == 10 {
            rd.policy.max_select_rows = 131_072;
        }
        let answer = &reference[&id];
        let auto = run(&mut rd, &query, None, answer)?;
        let count = auto["plan"].as_str().unwrap().len();
        ensure!(count <= 5);
        let mut cases = vec![None];
        if count != 0 {
            cases.extend((0..(1 << count)).map(Some));
        }
        // The warm-up covers every access path before the measured shuffles.
        for trial in 0..=5 {
            cases.shuffle(&mut rng);
            for &mask in &cases {
                let mut row = run(&mut rd, &query, mask, answer)?;
                let plan = row["plan"].as_str().unwrap();
                ensure!(plan.len() == count);
                if let Some(bits) = mask {
                    ensure!(
                        plan.bytes()
                            .enumerate()
                            .all(|(i, b)| (b == b'H') == (bits & (1 << i) != 0))
                    );
                } else {
                    ensure!(row["plan"] == auto["plan"]);
                }
                row["query"] = json!(id);
                row["trial"] = json!(trial);
                row["auto"] = json!(mask.is_none());
                writeln!(output, "{row}")?;
            }
        }
    }
    Ok(())
}
