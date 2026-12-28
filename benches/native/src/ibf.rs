//! Paired plain SPARQL trials. Stage once, then isolate setup and every reader in fresh processes.
use crate::*;
use s3graph::{
    query::Answer,
    reader::{Interleaved, Policy, ReadLimits, ReadOptimizations, Reader, SectionFilters},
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
    /// Five-arm P0 comparison. Every arm keeps automatic IBF routing enabled.
    #[arg(long, conflicts_with = "adaptive")]
    matrix: bool,
    /// Compare the combined P0 reader against the physical join planner on one layout.
    #[arg(long, group = "paired", conflicts_with_all = ["adaptive", "matrix", "partitioned"])]
    compare_io: bool,
    /// Compare the previous reader (four strategies off) to a fresh default reader on one layout.
    #[arg(long, group = "paired", conflicts_with_all = ["adaptive", "matrix", "partitioned"])]
    compare_defaults: bool,
    /// Use the io worker from a previous trusted bench-run binary as the base arm.
    #[arg(long, requires = "compare_io", require_equals = true)]
    baseline_runner: Option<PathBuf>,
    /// After cleanup, verify any recovered answers with the stock reader on disk.
    #[arg(long, requires_all = ["paired", "record_errors"])]
    check_recovered: Option<PathBuf>,
    /// Only run the local answer check against an existing, complete default comparison.
    #[arg(long, requires_all = ["compare_defaults", "check_recovered"], conflicts_with = "worker")]
    recheck: bool,
    /// Hard-linked reindex of SNAPSHOT. Used by the partition and combined arms.
    #[arg(long, requires = "matrix")]
    partitioned: Option<PathBuf>,
    /// Record errors separately and verify every successful answer.
    #[arg(long, conflicts_with = "oracle")]
    record_errors: bool,
    /// Print worker progress to stderr outside the timed query.
    #[arg(long)]
    progress: bool,
    #[arg(long, default_value="4", value_parser=clap::value_parser!(u32).range(1..))]
    rounds: u32,
    #[arg(long, hide=true, value_parser=["prepare","off","on","base","partition","aggregate","cost","all","io","default"])]
    worker: Option<String>,
}

impl Comparison {
    fn multi_arm(&self) -> bool {
        self.matrix || self.compare_io || self.compare_defaults
    }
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

fn fingerprint(answer: Answer) -> Result<Value> {
    match answer {
        Answer::Select { vars, rows } => answer::bindings(&vars, rows),
        Answer::Ask(value) => Ok(json!({"digest":sha(value.to_string()),"ask":value})),
        Answer::Graph(_) => bail!("expected SELECT or ASK"),
    }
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

// Share the numbered immutable RDF objects between layouts. Only catalog
// and IBF bytes differ. Every arm still reads its own authenticated ranges.
// Leading zeroes distinguish these temporary aliases from canonical object
// keys while honoring the store's numeric-key validation.
const ALT_CATALOG: &str = "00000000000000000001.bin";
const ALT_IBF: &str = "00000000000000000002.bin";
struct Layout {
    s3: s3graph::s3::S3,
    alternate: bool,
}
impl s3graph::store::Store for Layout {
    fn get(&self, name: &str, offset: u64, n: usize, total: u64) -> Result<Bytes> {
        let name = match (self.alternate, name) {
            (true, "catalog.z") => ALT_CATALOG,
            (true, "ibf.bin") => ALT_IBF,
            _ => name,
        };
        self.s3.get(name, offset, n, total)
    }
    fn remote(&self) -> bool {
        true
    }
}

fn stage_layouts(db: &store::Store, opts: &Comparison) -> Result<Value> {
    use std::os::unix::fs::{MetadataExt, symlink};
    let Some(other) = &opts.partitioned else {
        return db.stage(&opts.snapshot);
    };
    let shared = TempDir::new()?;
    let catalog = |dir: &Path| -> Result<_> {
        let pin = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
        s3graph::catalog::CatalogView::open(fs::read(dir.join("catalog.z"))?.into(), &pin)
    };
    let base = catalog(&opts.snapshot)?;
    let objects = base.object_count();
    ensure!(
        sha(serde_json::to_vec(&base.into_owned())?)
            == sha(serde_json::to_vec(&catalog(other)?.into_owned())?),
        "catalogs differ outside IBF"
    );
    let link = |root: &Path, name: &str, dest: &str| -> Result<()> {
        symlink(root.join(name).canonicalize()?, shared.path().join(dest))?;
        Ok(())
    };
    for i in 0..objects {
        let name = s3graph::format::object(i);
        let a = fs::metadata(opts.snapshot.join(&name))?;
        let b = fs::metadata(other.join(&name))?;
        ensure!(
            (a.dev(), a.ino()) == (b.dev(), b.ino()),
            "RDF object not shared: {name}"
        );
        link(&opts.snapshot, &name, &name)?;
    }
    link(&opts.snapshot, "catalog.z", "catalog.z")?;
    if opts.snapshot.join("ibf.bin").exists() {
        link(&opts.snapshot, "ibf.bin", "ibf.bin")?;
    }
    link(other, "catalog.z", ALT_CATALOG)?;
    link(other, "ibf.bin", ALT_IBF)?;
    db.stage(shared.path())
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
    let features = ReadOptimizations {
        partition_probes: opts.compare_io || matches!(mode, "partition" | "all"),
        index_aggregates: opts.compare_io || matches!(mode, "aggregate" | "all"),
        cost_joins: opts.compare_io || matches!(mode, "cost" | "all"),
        io_joins: mode == "io",
    };
    let alternate = features.partition_probes && opts.partitioned.is_some();
    let root = if alternate {
        opts.partitioned.as_ref().unwrap()
    } else {
        &opts.snapshot
    };
    let anchor: Anchor = serde_json::from_reader(File::open(root.join("pin.json"))?)?;
    let s3 = s3graph::s3::S3::from_env(env::var("RFC226_BUCKET")?, env::var("HG_PREFIX")?)?;
    let (mut rd, open) = measure::measure(&pids, false, || {
        Reader::open(
            Box::new(Layout { s3, alternate }),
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
    // Leave the default arm untouched so it exercises the actual Reader::open path.
    if mode != "default" {
        rd.set_optimizations(features);
        rd.set_adaptive_ibf(opts.multi_arm() || (opts.adaptive && mode == "on"));
    }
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
                Ok(answer) => fingerprint(answer)?,
                Err(e) if opts.record_errors => json!({"error":format!("{e:#}")}),
                Err(e) => return Err(e).with_context(|| format!("{key} {pass} {mode}")),
            };
            let m = rd.metrics();
            ensure!(opts.multi_arm() || mode == "on" || (m.ibf_probes == 0 && m.ibf_builds == 0));
            samples.push(json!({
                "query": key, "pass": pass, "timing": timing, "answer": answer,
                "gets": m.gets, "bytes": m.bytes, "decoded": m.decoded,
                "checks": m.segment_checks, "calls": m.calls,
                "ibf_reads":m.ibf_page_reads,"ibf_bytes":m.ibf_page_bytes,
                "ibf_hits":m.ibf_page_hits,
                "batches":m.ibf_batches, "bypasses":m.ibf_bypasses,
                "aggregates":m.indexed_aggregates, "cost_joins":m.cost_joins,
                "switches":m.cost_switches,"memo_hits":m.memo_hits,"correlated":m.correlated_joins,"reduced":m.reduced_joins, "join_checks":m.planning.join_checks,
                "io_semijoins":m.io_semijoins,"io_probes":m.io_probes,
                "io_budget_choices":m.io_budget_choices,"io_keys":m.io_keys,
                "io_estimated_routing_reads":m.io_estimated_routing_reads,
                "io_estimated_rdf_reads":m.io_estimated_rdf_reads,
                "io_estimated_prefix_reads":m.io_estimated_prefix_reads,
                "io_rdf_switches":m.io_rdf_switches,
                "io_wide_switches":m.io_wide_switches,
                "io_skipped_pages":m.io_skipped_pages,"io_dictionary_pages":m.io_dictionary_pages,
                "planner":m.planning.planner_used,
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
    if opts.recheck {
        return recheck(&opts, &queries);
    }
    let query_pin = sha(serde_json::to_vec(&queries)?);
    if opts.oracle.is_some() {
        ensure!(
            expected.keys().eq(queries.keys()),
            "oracle query set mismatch"
        );
    }
    let current = env::current_exe()?;
    let baseline = opts
        .baseline_runner
        .as_ref()
        .map(fs::canonicalize)
        .transpose()?;
    let runners = if let Some(path) = &baseline {
        Some(json!({"base":checksum(path)?, "io":checksum(&current)?}))
    } else {
        None
    };
    let mut failed = std::collections::BTreeSet::new();
    let mut out = create(&opts.output)?;
    let db = store::Store::new(Engine::Rustfs, Some(&opts.rustfs))?;
    let scratch = TempDir::new()?;
    let result = (|| -> Result<()> {
        let staged = stage_layouts(&db, &opts)?;
        let alt = opts
            .partitioned
            .as_ref()
            .map(|dir| json_file(&dir.join("pin.json")))
            .transpose()?;
        let hashes: BTreeMap<_, _> = queries.iter().map(|(key, q)| (key, sha(q))).collect();
        emit(
            &mut out,
            &json!({
                "staged": staged, "queries": hashes, "rounds": opts.rounds,
                "oracle": opts.oracle.is_some(), "union": opts.union,
                "record_errors": opts.record_errors, "adaptive":opts.adaptive,
                "matrix":opts.matrix,"compare_io":opts.compare_io,"compare_defaults":opts.compare_defaults,"partition_anchor":alt,
                "io_runner_sha256":runners,
                "anchor": json_file(&opts.snapshot.join("pin.json"))?,
                "rustfs": checksum(&opts.rustfs)?
            }),
        )?;
        let invoke = |mode: &str| -> Result<Value> {
            let previous = baseline.as_ref().filter(|_| mode == "base");
            let worker_mode = if previous.is_some() { "io" } else { mode };
            let mut cmd = Command::new(previous.unwrap_or(&current));
            db.env(&mut cmd);
            if opts.progress {
                cmd.stderr(Stdio::inherit());
            }
            let child = cmd
                // The old worker predates this parent-only option. Clap
                // requires '=' so the path cannot leak into its arguments.
                .args(
                    env::args_os()
                        .skip(1)
                        .filter(|arg| !arg.as_encoded_bytes().starts_with(b"--baseline-runner=")),
                )
                .args(["--worker", worker_mode])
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
        if !opts.adaptive && !opts.multi_arm() {
            emit(&mut out, &invoke("prepare")?)?;
        }
        let mut mismatches = Vec::new();
        for round in 1..=opts.rounds {
            let mut modes = if opts.compare_defaults {
                vec!["base", "default"]
            } else if opts.compare_io {
                vec!["base", "io"]
            } else if opts.matrix {
                vec!["base", "partition", "aggregate", "cost", "all"]
            } else {
                vec!["off", "on"]
            };
            if opts.multi_arm() {
                let count = modes.len();
                modes.rotate_left((round - 1) as usize % count);
            } else if round % 2 == 0 {
                modes.reverse();
            }
            for mode in modes {
                let mut trial = invoke(mode)?;
                trial["mode"] = json!(mode);
                trial["round"] = json!(round);
                let samples = trial["samples"].as_array().context("samples")?;
                ensure!(samples.len() == 2 * queries.len());
                emit(&mut out, &trial)?;
                for sample in samples {
                    if opts.check_recovered.is_some()
                        && mode == "base"
                        && sample["answer"].get("error").is_some()
                    {
                        failed.insert(sample["query"].as_str().context("query")?.to_owned());
                    }
                    if let Err(error) = check_sample(&mut expected, sample)
                        .with_context(|| format!("round {round} {mode}"))
                    {
                        if !opts.multi_arm() || !opts.record_errors {
                            return Err(error);
                        }
                        eprintln!("{error:#}");
                        mismatches.push(format!("{error:#}"));
                    }
                }
                let failed = samples
                    .iter()
                    .filter(|s| s["answer"].get("error").is_some())
                    .count();
                eprintln!("round {round} {mode}, {failed} query errors");
            }
        }
        ensure!(mismatches.is_empty(), "answer mismatches: {mismatches:?}");
        Ok(())
    })();
    let cleanup = db.finish()?;
    ensure!(cleanup["remaining"] == 0);
    emit(&mut out, &json!({"cleanup":cleanup}))?;
    result?;
    if let Some(file) = &opts.check_recovered {
        verify_recovered(file, &opts, &queries, &expected, failed)?;
    }
    Ok(())
}

// A failed local verification must not require another upload or timed run.
fn recheck(opts: &Comparison, queries: &BTreeMap<String, String>) -> Result<()> {
    let mut lines = reports::reader(&opts.output)?.lines();
    let header: Value = serde_json::from_str(&lines.next().context("missing header")??)?;
    let hashes: BTreeMap<_, _> = queries.iter().map(|(key, q)| (key, sha(q))).collect();
    ensure!(
        header["compare_defaults"] == true
            && header["queries"] == json!(hashes)
            && header["anchor"] == json_file(&opts.snapshot.join("pin.json"))?
            && header["union"] == opts.union
            && header["rustfs"] == checksum(&opts.rustfs)?,
        "reference input mismatch"
    );
    let mut expected = BTreeMap::new();
    let mut failed = std::collections::BTreeSet::new();
    let rounds = header["rounds"].as_u64().context("missing rounds")?;
    ensure!(rounds > 0);
    for round in 1..=rounds {
        let mut modes = HashSet::new();
        for _ in 0..2 {
            let trial: Value = serde_json::from_str(&lines.next().context("missing trial")??)?;
            let mode = trial["mode"].as_str().context("mode")?;
            ensure!(
                trial["round"] == round
                    && matches!(mode, "base" | "default")
                    && modes.insert(mode.to_owned())
            );
            let mut seen = HashSet::new();
            for sample in trial["samples"].as_array().context("missing samples")? {
                let name = sample["query"].as_str().context("query")?;
                let pass = sample["pass"].as_str().context("pass")?;
                ensure!(
                    queries.contains_key(name)
                        && matches!(pass, "first" | "repeat")
                        && seen.insert((name, pass))
                );
                check_sample(&mut expected, sample)?;
                if mode == "base" && sample["answer"].get("error").is_some() {
                    failed.insert(name.to_owned());
                }
            }
            ensure!(seen.len() == 2 * queries.len());
        }
    }
    let footer: Value = serde_json::from_str(&lines.next().context("missing cleanup")??)?;
    ensure!(footer["cleanup"]["remaining"] == 0 && lines.next().is_none());
    verify_recovered(
        opts.check_recovered.as_deref().context("reference path")?,
        opts,
        queries,
        &expected,
        failed,
    )
}

fn verify_recovered(
    file: &Path,
    opts: &Comparison,
    queries: &BTreeMap<String, String>,
    expected: &BTreeMap<String, Value>,
    failed: std::collections::BTreeSet<String>,
) -> Result<()> {
    // This is a separate correctness check. Keep its relaxed limits and
    // local reads entirely outside the measured RustFS workers.
    let anchor = json_file(&opts.snapshot.join("pin.json"))?;
    let mut reader = Reader::open(
        Box::new(s3graph::store::Local(opts.snapshot.clone())),
        &serde_json::from_value(anchor.clone())?,
        Policy {
            union: opts.union,
            ..Default::default()
        },
    )?;
    reader.set_planner(s3graph::planner::Planner::Stock)?;
    reader.set_optimizations(ReadOptimizations::NONE);
    // The stock plan for a correlated UNION may need a broad predicate scan.
    // The default comparison's control runs on local disk after all measurements.
    let limits = if opts.compare_defaults {
        ReadLimits {
            reads: 4 << 20,
            bytes: 16 << 30,
            decoded: 64 << 30,
            seconds: 600,
        }
    } else {
        ReadLimits {
            reads: 262144,
            bytes: 1 << 30,
            decoded: 4 << 30,
            seconds: 600,
        }
    };
    reader.set_read_limits(limits);
    let mut checked = BTreeMap::new();
    for name in failed {
        let Some(pin) = expected.get(&name) else {
            continue;
        };
        reader.replay();
        if opts.progress {
            eprintln!("stock reference {name}");
        }
        let answer = fingerprint(
            reader
                .query(&queries[&name])
                .with_context(|| format!("reference {name}: {:?}", reader.metrics()))?,
        )?;
        answer::verify(&answer, pin).with_context(|| format!("stock answer for {name}"))?;
        checked.insert(
            name.clone(),
            json!({"answer":answer, "query":sha(&queries[&name]), "reads":reader.metrics().reads,
                "bytes":reader.metrics().bytes, "decoded":reader.metrics().decoded}),
        );
    }
    serde_json::to_writer_pretty(
        create(file)?,
        &json!({
            "planner":"stock", "store":"local", "union":opts.union, "anchor":anchor,
            "limits":{"reads":limits.reads, "bytes":limits.bytes, "decoded":limits.decoded, "seconds":limits.seconds},
            "checked":checked,
        }),
    )?;
    Ok(())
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
