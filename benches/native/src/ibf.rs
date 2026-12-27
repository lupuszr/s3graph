//! Paired plain SPARQL trials. Stage once, then isolate setup and every reader in fresh processes.
use crate::*;
use s3graph::{
    query::Answer,
    reader::{Interleaved, Policy, ReadLimits, Reader, SectionFilters},
    writer::Anchor,
};
use std::sync::Arc;

#[derive(Args)]
pub struct Comparison {
    /// Immutable snapshot directory with a trusted pin.json.
    snapshot: PathBuf,
    /// All .rq files in lexical order.
    queries: PathBuf,
    output: PathBuf,
    #[arg(long)]
    rustfs: PathBuf,
    /// Optional SQLite-style answer pins keyed by query stem.
    #[arg(long)]
    oracle: Option<PathBuf>,
    /// Read all graphs as the default graph.
    #[arg(long)]
    union: bool,
    /// Compare the adaptive default (including learning) against no IBF.
    #[arg(long)]
    adaptive: bool,
    /// Record errors separately and verify every successful answer.
    #[arg(long, conflicts_with = "oracle")]
    record_errors: bool,
    /// Print worker progress to stderr outside the timed query.
    #[arg(long)]
    progress: bool,
    #[arg(long, default_value="4", value_parser=clap::value_parser!(u32).range(1..))]
    rounds: u32,
    #[arg(long, hide=true, value_parser=["prepare","off","on"])]
    worker: Option<String>,
}

fn query_files(dir: &Path) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|s| s == "rq") {
            let key = path
                .file_stem()
                .and_then(|s| s.to_str())
                .context("query stem")?;
            map.insert(key.to_owned(), fs::read_to_string(path)?);
        }
    }
    ensure!(!map.is_empty(), "no .rq queries");
    Ok(map)
}

fn prepare(rd: &mut Reader, dir: &Path) -> Result<Value> {
    // The one-time scan may exceed the per-query decoded byte budget.
    rd.set_read_limits(ReadLimits {
        reads: 1_000_000,
        bytes: 8 << 30,
        decoded: 32 << 30,
        seconds: 600,
    });
    let mut pins = vec![];
    let mut bytes = 0;
    for i in 0..rd.catalog.segment_count() {
        for s in rd.catalog.sections(i) {
            let (data, pin) = rd.section(i, s).section_filters()?.scratch();
            create(&dir.join(pins.len().to_string()))?.write_all(&data)?;
            pins.push(pin);
            bytes += data.len();
        }
    }
    serde_json::to_writer(create(&dir.join("pins"))?, &pins)?;
    Ok(json!({"filters":pins.len(),"scratch_bytes":bytes}))
}

fn attach(rd: &mut Reader, dir: &Path) -> Result<usize> {
    let pins: Vec<[u8; 32]> = serde_json::from_reader(File::open(dir.join("pins"))?)?;
    let filters = pins
        .into_iter()
        .enumerate()
        .map(|(i, pin)| SectionFilters::from_scratch(&fs::read(dir.join(i.to_string()))?, pin));
    let bank = Arc::new(Interleaved::build(rd, filters, 256 << 20)?);
    let bytes = bank.bytes();
    rd.set_interleaved(Some(bank))?;
    Ok(bytes)
}

fn worker(opts: &Comparison, mode: &str) -> Result<Value> {
    let endpoint = reqwest::Url::parse(&env::var("AWS_ENDPOINT_URL_S3")?)?;
    ensure!(
        endpoint.host_str() == Some("127.0.0.1")
            && endpoint.scheme() == "https"
            && endpoint.port().is_some_and(|p| p > 1024 && p != 9000)
    );
    let pids = [
        ("reader", std::process::id()),
        ("rustfs", env::var("BENCH_SERVER_PID")?.parse()?),
    ];
    let scratch = PathBuf::from(env::var_os("BENCH_FILTERS").context("missing scratch dir")?);
    let anchor: Anchor = serde_json::from_reader(File::open(opts.snapshot.join("pin.json"))?)?;
    let s3 = s3graph::s3::S3::from_env(env::var("RFC226_BUCKET")?, env::var("HG_PREFIX")?)?;
    let (mut rd, open) = measure::measure(&pids, false, || {
        Reader::open(
            Box::new(s3),
            &anchor,
            Policy {
                union: opts.union,
                ..Default::default()
            },
        )
    })?;
    let mut trial =
        json!({"open":open,"catalog_gets":rd.metrics().gets,"catalog_bytes":rd.metrics().bytes});
    rd.replay();
    if mode == "prepare" {
        let (stats, time) = measure::measure(&pids, false, || prepare(&mut rd, &scratch))?;
        let m = rd.metrics();
        trial["prepare"] =
            json!({"index":stats,"timing":time,"gets":m.gets,"bytes":m.bytes,"decoded":m.decoded});
        return Ok(trial);
    }
    rd.set_adaptive_ibf(opts.adaptive && mode == "on");
    if mode == "on" && !opts.adaptive {
        let (bytes, timing) = measure::measure(&pids, false, || attach(&mut rd, &scratch))?;
        trial["attach"] = json!({"timing":timing,"bits_bytes":bytes,"gets":rd.metrics().gets});
    }
    let queries = query_files(&opts.queries)?;
    ensure!(
        env::var("BENCH_QUERY_SHA256")? == sha(serde_json::to_vec(&queries)?),
        "query files changed during benchmark"
    );
    let mut samples = vec![];
    for pass in ["first", "repeat"] {
        for (ordinal, (key, query)) in queries.iter().enumerate() {
            if opts.progress {
                eprintln!("{mode} {pass} {}/{} {key}", ordinal + 1, queries.len());
            }
            rd.replay();
            let (result, timing) = measure::measure(&pids, false, || Ok(rd.query(query)))?;
            let answer = match result {
                Ok(Answer::Select { vars, rows }) => answer::bindings(&vars, rows)?,
                Ok(Answer::Ask(value)) => json!({"digest":sha(value.to_string()),"ask":value}),
                Ok(Answer::Graph(_)) => bail!("expected SELECT or ASK"),
                Err(e) if opts.record_errors => json!({"error":format!("{e:#}")}),
                Err(e) => return Err(e).with_context(|| format!("{key} {pass} {mode}")),
            };
            let m = rd.metrics();
            ensure!(mode == "on" || (m.ibf_probes == 0 && m.ibf_builds == 0));
            samples.push(json!({
                "query": key, "pass": pass, "timing": timing, "answer": answer,
                "gets": m.gets, "bytes": m.bytes, "decoded": m.decoded,
                "checks": m.segment_checks, "calls": m.calls,
                "ibf_reads":m.ibf_page_reads,"ibf_bytes":m.ibf_page_bytes,
                "ibf_hits":m.ibf_page_hits,
                "builds": m.ibf_builds, "built_bytes": m.ibf_bytes,
                "build_decoded": m.ibf_build_decoded,
                "probes": m.ibf_probes, "candidates": m.ibf_candidates,
                "cache_bytes": m.cache_bytes, "cache_limit_bytes": m.cache_limit_bytes
            }));
            if opts.progress {
                // Keep a restart diagnostic even if a multi-hour arm is interrupted.
                // The paired JSONL remains authoritative after answer validation.
                eprintln!("sample {mode} {}", samples.last().unwrap());
            }
        }
    }
    trial["samples"] = Value::Array(samples);
    Ok(trial)
}

// A budget error on one arm must not become the reference answer for the other.
fn check_sample(expected: &mut BTreeMap<String, Value>, sample: &Value) -> Result<()> {
    let name = sample["query"].as_str().context("query")?;
    let actual = sample.get("answer").context("answer")?;
    if actual.get("error").is_some() {
        return Ok(());
    }
    let pin = expected
        .entry(name.to_owned())
        .or_insert_with(|| actual.clone());
    answer::verify(actual, pin).with_context(|| format!("answer mismatch for {name}"))
}

pub fn run(opts: Comparison) -> Result<()> {
    if let Some(mode) = &opts.worker {
        println!("{}", worker(&opts, mode)?);
        return Ok(());
    }
    let mut expected = BTreeMap::<String, Value>::new();
    if let Some(path) = &opts.oracle {
        expected = serde_json::from_value(json_file(path)?)?;
    }
    let queries = query_files(&opts.queries)?;
    let query_pin = sha(serde_json::to_vec(&queries)?);
    if opts.oracle.is_some() {
        ensure!(
            expected.keys().eq(queries.keys()),
            "oracle query set mismatch"
        );
    }
    let mut out = create(&opts.output)?;
    let db = store::Store::new(Engine::Rustfs, Some(&opts.rustfs))?;
    let scratch = TempDir::new()?;
    let result = (|| -> Result<()> {
        let staged = db.stage(&opts.snapshot)?;
        let hashes: BTreeMap<_, _> = queries.iter().map(|(key, q)| (key, sha(q))).collect();
        emit(
            &mut out,
            &json!({
                "staged": staged, "queries": hashes, "rounds": opts.rounds,
                "oracle": opts.oracle.is_some(), "union": opts.union,
                "record_errors": opts.record_errors, "adaptive":opts.adaptive,
                "anchor": json_file(&opts.snapshot.join("pin.json"))?,
                "rustfs": checksum(&opts.rustfs)?
            }),
        )?;
        let invoke = |mode: &str| -> Result<Value> {
            let mut cmd = Command::new(env::current_exe()?);
            db.env(&mut cmd);
            if opts.progress {
                cmd.stderr(Stdio::inherit());
            }
            let child = cmd
                .args(env::args_os().skip(1))
                .args(["--worker", mode])
                .env("BENCH_FILTERS", scratch.path())
                .env("BENCH_QUERY_SHA256", &query_pin)
                .env(
                    "BENCH_SERVER_PID",
                    db.server.as_ref().unwrap().0.id().to_string(),
                )
                .output()?;
            ensure!(
                child.status.success(),
                "{mode}: {}",
                String::from_utf8_lossy(&child.stderr)
            );
            Ok(serde_json::from_slice(&child.stdout)?)
        };
        if !opts.adaptive {
            emit(&mut out, &invoke("prepare")?)?;
        }
        for round in 1..=opts.rounds {
            let modes = if round % 2 == 1 {
                ["off", "on"]
            } else {
                ["on", "off"]
            };
            for mode in modes {
                let mut trial = invoke(mode)?;
                trial["mode"] = json!(mode);
                trial["round"] = json!(round);
                let samples = trial["samples"].as_array().context("samples")?;
                ensure!(samples.len() == 2 * queries.len());
                emit(&mut out, &trial)?;
                for sample in samples {
                    check_sample(&mut expected, sample)
                        .with_context(|| format!("round {round} {mode}"))?;
                }
                let failed = samples
                    .iter()
                    .filter(|s| s["answer"].get("error").is_some())
                    .count();
                eprintln!("round {round} {mode}, {failed} query errors");
            }
        }
        Ok(())
    })();
    let cleanup = db.finish()?;
    ensure!(cleanup["remaining"] == 0);
    emit(&mut out, &json!({"cleanup":cleanup}))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_never_pin_or_replace_an_answer() -> Result<()> {
        let mut pins = BTreeMap::new();
        let error = json!({"query":"q","answer":{"error":"read budget"}});
        let answer = json!({"query":"q","answer":{"digest":"a"}});
        check_sample(&mut pins, &error)?;
        assert!(pins.is_empty());
        check_sample(&mut pins, &answer)?;
        check_sample(&mut pins, &error)?;
        check_sample(&mut pins, &answer)?;
        let changed = json!({"query":"q","answer":{"digest":"b"}});
        assert!(check_sample(&mut pins, &changed).is_err());
        Ok(())
    }
}
