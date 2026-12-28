//! Validate a five-arm or paired I/O replay and emit paired and all-attempt medians.
//! cargo run --example p0_summary -- run.jsonl.gz [additional-rounds.jsonl.gz]
use anyhow::{Context, Result, ensure};
use flate2::read::MultiGzDecoder;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
};

const MODES: [&str; 5] = ["base", "partition", "aggregate", "cost", "all"];
const PASSES: [&str; 2] = ["first", "repeat"];
type Metrics = BTreeMap<String, u64>;
type Names = BTreeSet<String>;

fn summary(samples: &[&Value]) -> Result<Metrics> {
    let mut stats = Metrics::new();
    let mut times = vec![];
    for s in samples {
        let t = &s["timing"];
        times.push(t["us"].as_u64().context("timer")?);
        for metric in [
            "gets",
            "bytes",
            "decoded",
            "ibf_reads",
            "ibf_bytes",
            "calls",
            "checks",
            "batches",
            "bypasses",
            "aggregates",
            "cost_joins",
            "switches",
            "memo_hits",
            "correlated",
            "reduced",
        ] {
            *stats.entry(metric.into()).or_default() +=
                s[metric].as_u64().with_context(|| metric)?;
        }
        for k in [
            "io_semijoins",
            "io_probes",
            "io_budget_choices",
            "io_keys",
            "io_skipped_pages",
            "io_dictionary_pages",
            "io_estimated_routing_reads",
            "io_estimated_rdf_reads",
            "io_estimated_prefix_reads",
            "io_rdf_switches",
            "io_wide_switches",
        ] {
            if let Some(n) = s.get(k) {
                *stats.entry(k.into()).or_default() +=
                    n.as_u64().context("I/O decision counter")?;
            }
        }
        for process in ["combined", "reader", "rustfs"] {
            let r = &t["resources"][process];
            *stats.entry(format!("{process}_cpu_us")).or_default() +=
                r["cpu_us"].as_u64().context("CPU")?;
            let peak = stats.entry(format!("{process}_rss")).or_default();
            *peak = (*peak).max(r["rss"].as_u64().context("RSS")?);
        }
    }
    times.sort_unstable();
    stats.insert("us".into(), times.iter().sum());
    if !times.is_empty() {
        stats.insert("p95_us".into(), times[(times.len() * 95).div_ceil(100) - 1]);
    }
    Ok(stats)
}

fn medians(rounds: &[Metrics]) -> BTreeMap<String, f64> {
    rounds[0]
        .keys()
        .map(|k| {
            let mut v = rounds.iter().map(|r| r[k]).collect::<Vec<_>>();
            v.sort_unstable();
            (
                k.clone(),
                (v[(v.len() - 1) / 2] as f64 + v[v.len() / 2] as f64) / 2.,
            )
        })
        .collect()
}

fn read_replay(path: PathBuf) -> Result<Vec<Value>> {
    let file = File::open(&path)?;
    let stream: Box<dyn Read> = if path.extension().is_some_and(|s| s == "gz") {
        Box::new(MultiGzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let data = BufReader::new(stream)
        .lines()
        .map(|line| Ok(serde_json::from_str::<Value>(&line?)?))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        data.last().is_some_and(|v| v["cleanup"]["remaining"] == 0),
        "incomplete replay"
    );
    Ok(data)
}

// Independent RustFS runs can vary the order. Keep their raw files intact
// and merge only after checking the input pins, flags and trial boundaries.
fn report(paths: impl Iterator<Item = PathBuf>) -> Result<Value> {
    let replays = paths.map(read_replay).collect::<Result<Vec<_>>>()?;
    let header = replays
        .first()
        .context("expected .jsonl[.gz] files")?
        .first()
        .context("empty file")?;
    let modes: &[&str] = if header["compare_defaults"] == true {
        &["base", "default"]
    } else if header["compare_io"] == true {
        &["base", "io"]
    } else {
        ensure!(header["matrix"] == true, "unsupported benchmark mode");
        &MODES
    };
    let queries = header["queries"]
        .as_object()
        .context("query hashes")?
        .keys()
        .cloned()
        .collect::<Names>();
    let mut n = 0;
    let mut selected = Names::new();
    let mut pins = BTreeMap::new();
    let mut trials = BTreeMap::new();
    let mut paired = queries.clone();
    let mut failed = BTreeMap::<&str, Names>::new();
    for data in &replays {
        let rounds = data[0]["rounds"].as_u64().context("rounds")?;
        let mut input = data[0].clone();
        input["rounds"] = header["rounds"].clone();
        ensure!(&input == header, "incompatible replay headers");
        ensure!(
            data.len() >= 2
                && rounds >= 1
                && rounds <= data.len() as u64
                && data.len() as u64 == 2 + rounds * modes.len() as u64,
            "incomplete trial set"
        );
        for trial in &data[1..data.len() - 1] {
            let mode = trial["mode"].as_str().context("mode")?;
            let r = trial["round"].as_u64().context("round")?;
            ensure!(modes.contains(&mode) && (1..=rounds).contains(&r));
            let r = r + n;
            ensure!(trials.insert((mode, r), trial).is_none(), "duplicate trial");
            let samples = trial["samples"].as_array().context("samples")?;
            ensure!(samples.len() == 2 * queries.len());
            let failures = failed.entry(mode).or_default();
            for pass in PASSES {
                let mut seen = Names::new();
                for sample in samples.iter().filter(|s| s["pass"] == pass) {
                    let q = sample["query"].as_str().context("name")?;
                    ensure!(seen.insert(q.to_string()), "duplicate {q}");
                    // Include an empty posting intersection. It can resolve
                    // every key without picking either nonempty operator.
                    if matches!(mode, "io" | "default")
                        && sample["io_keys"].as_u64().context("key count")? > 0
                    {
                        selected.insert(q.to_owned());
                    }
                    let answer = &sample["answer"];
                    if answer.get("error").is_some() {
                        failures.insert(q.to_owned());
                        paired.remove(q);
                    } else {
                        ensure!(answer["sha256"].is_string() || answer["digest"].is_string());
                        ensure!(
                            *pins.entry(q).or_insert(answer) == answer,
                            "changed answer {q} {mode} {r} {pass}"
                        );
                    }
                }
                ensure!(seen == queries, "inconsistent query set");
            }
        }
        n += rounds;
    }
    let mut result =
        json!({"questions":queries.len(),"paired":paired.len(),"rounds":n,"verified":pins.len()});
    if header["compare_io"] == true || header["compare_defaults"] == true {
        result["decisions"] = json!(selected);
        if !header["io_runner_sha256"].is_null() {
            result["io_runner_sha256"] = header["io_runner_sha256"].clone();
        }
    }
    for &mode in modes {
        let bad = &failed[mode];
        result[mode] = json!({"complete":queries.len()-bad.len(),"errors":bad,
            "recovered":failed["base"].difference(bad).collect::<Vec<_>>(),
            "lost":bad.difference(&failed["base"]).collect::<Vec<_>>()});
        for pass in PASSES {
            let mut all = vec![];
            let mut common = vec![];
            let mut decisions = vec![];
            for round in 1..=n {
                let trial = trials[&(mode, round)];
                let mut samples = trial["samples"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|s| s["pass"] == pass)
                    .collect::<Vec<_>>();
                all.push(summary(&samples)?);
                if !selected.is_empty() {
                    let active = samples
                        .iter()
                        .copied()
                        .filter(|s| selected.contains(s["query"].as_str().unwrap()))
                        .collect::<Vec<_>>();
                    decisions.push(summary(&active)?);
                }
                samples.retain(|s| paired.contains(s["query"].as_str().unwrap()));
                common.push(summary(&samples)?);
            }
            result[mode][pass] = json!({"all":medians(&all),"paired":medians(&common),
                "min_us":common.iter().map(|r|r["us"]).min(),"max_us":common.iter().map(|r|r["us"]).max()});
            if !decisions.is_empty() {
                result[mode][pass]["decisions"] = json!(medians(&decisions));
            }
        }
    }
    Ok(result)
}
fn main() -> Result<()> {
    let paths = std::env::args_os().skip(1).map(PathBuf::from);
    println!("{}", serde_json::to_string_pretty(&report(paths)?)?);
    Ok(())
}
