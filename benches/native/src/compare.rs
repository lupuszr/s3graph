//! Check query and engine coverage before forming paired ratios.
use crate::*;
use rand::{Rng, SeedableRng, rngs::StdRng};

#[derive(Args)]
pub struct Comparison {
    input: PathBuf,
    oracle: PathBuf,
    #[arg(long)]
    manifest: Option<PathBuf>,
    #[arg(long, default_value = "s3graph")]
    baseline: String,
    #[arg(long, default_value = "hypergraph")]
    candidate: String,
    #[arg(long)]
    require_custom: bool,
    /// Number of paired bootstrap resamples for the speedup interval.
    #[arg(long, default_value = "0")]
    bootstrap: usize,
}

fn median(mut data: Vec<f64>) -> f64 {
    data.sort_unstable_by(f64::total_cmp);
    (data[(data.len() - 1) / 2] + data[data.len() / 2]) / 2.
}
fn stats(times: &[[f64; 2]], bootstrap: usize) -> Value {
    let ratios = times.iter().map(|[a, b]| a / b).collect::<Vec<_>>();
    let mut result = json!({
        "baseline_ms":median(times.iter().map(|t|t[0]).collect()),
        "candidate_ms":median(times.iter().map(|t|t[1]).collect()),
        "delta_ms":median(times.iter().map(|[a,b]|b-a).collect()),
        "wins":times.iter().filter(|[a,b]|a>b).count(),
        "speedup":median(ratios.clone())
    });
    if bootstrap > 0 {
        let mut rng = StdRng::seed_from_u64(7301);
        let mut boot: Vec<_> = (0..bootstrap)
            .map(|_| {
                median(
                    (0..ratios.len())
                        .map(|_| ratios[rng.random_range(0..ratios.len())])
                        .collect(),
                )
            })
            .collect();
        boot.sort_unstable_by(f64::total_cmp);
        result["ci95"] = json!([
            boot[(bootstrap / 40).saturating_sub(1)],
            boot[bootstrap - 1 - bootstrap / 40]
        ]);
    }
    result
}
struct Sample {
    ms: f64,
    peak: u64,
    io: Value,
}
pub fn run(args: Comparison) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&audit(args)?)?);
    Ok(())
}
fn audit(args: Comparison) -> Result<Value> {
    let modes = [&args.baseline, &args.candidate];
    ensure!(modes[0] != modes[1] && (!args.require_custom || args.candidate == "hypergraph"));
    let path = args.manifest.unwrap_or_else(|| {
        let p = args.input.with_added_extension("manifest.json");
        if p.exists() {
            p
        } else {
            args.input.with_file_name("manifest.json")
        }
    });
    let meta = json_file(&path)?;
    ensure!(
        meta["oracle"] == checksum(&args.oracle)?,
        "wrong reference file"
    );
    let oracle = json_file(&args.oracle)?;
    let names: Vec<String> = serde_json::from_value(meta["queries"].clone())?;
    let kinds: Vec<String> = serde_json::from_value(meta["series"].clone())?;
    let trials = meta["trials"].as_u64().context("trial count")?;
    let budget = meta["rss_mib"].as_u64().unwrap_or(256);
    ensure!(trials > 0 && !names.is_empty() && !kinds.is_empty());
    ensure!(
        names.iter().collect::<HashSet<_>>().len() == names.len()
            && names.iter().all(|q| oracle.get(q).is_some())
    );
    let mut records = BTreeMap::new();
    let mut hash = Sha256::new();
    let mut source = reports::reader(&args.input)?;
    let mut buf = String::new();
    loop {
        buf.clear();
        if source.read_line(&mut buf)? == 0 {
            break;
        }
        hash.update(buf.as_bytes());
        let row: Value = serde_json::from_str(&buf)?;
        let Some(arm) = modes
            .iter()
            .position(|name| row["engine"].as_str() == Some(name.as_str()))
        else {
            continue;
        };
        let trial = row["trial"].as_u64().context("trial")?;
        let kind = row["series"].as_str().context("series")?;
        let peak = row["peak_bytes"].as_u64().context("peak")?;
        ensure!((1..=trials).contains(&trial) && kinds.iter().any(|s| s == kind));
        ensure!(
            row["status"] == 0 && row["error"].is_null() && (budget == 0 || peak <= budget << 20),
            "invalid worker"
        );
        if let Some(layout) = row.get("layout") {
            ensure!(*layout == meta["pin"]["sha256"] && row["input"] == meta["inputs"]["sha256"]);
        }
        let mut sequence = names.clone();
        sequence.rotate_left(3 * (trial as usize - 1) % names.len());
        match kind {
            "pair" | "stream" => sequence.retain(|q| row["order"][0] == q.as_str()),
            "session" => {}
            "without9" => sequence.retain(|q| q != "q09"),
            _ => bail!("unsupported series"),
        }
        let runs = row["runs"].as_array().context("runs")?;
        ensure!(
            !sequence.is_empty()
                && runs.len() == sequence.len() * 2
                && row["order"] == json!([sequence.as_slice(), sequence.as_slice()].concat()),
            "wrong order"
        );
        for (index, r) in runs.iter().enumerate() {
            let q = &sequence[index % sequence.len()];
            let mut io = r["io"].clone();
            let disk = meta["storage"] == "disk" || meta["remote"] == false;
            if disk && io.is_object() {
                ensure!(io["gets"] == 0, "unexpected network access");
                // Legacy disk readers include opening I/O in the first counters.
                if index == 0
                    && kind != "stream"
                    && matches!(
                        modes[arm].as_str(),
                        "s3graph" | "hash" | "lateral" | "legacy"
                    )
                {
                    for key in ["gets", "reads", "bytes"] {
                        if let Some(open) = io["open_io"][key].as_u64() {
                            io[key] = io[key]
                                .as_u64()
                                .and_then(|v| v.checked_sub(open))
                                .context("invalid opening I/O")?
                                .into();
                        }
                    }
                }
            }
            ensure!(
                r["query"] == *q
                    && r["verified"] == true
                    && r["rows"] == oracle[q]["rows"]
                    && r["sha256"] == oracle[q]["sha256"],
                "invalid answer for {q}"
            );
            let ms = r["query_ms"].as_f64().context("time")?;
            ensure!(ms > 0.);
            if kind == "stream" && io.is_object() {
                ensure!(
                    io["first_ns"].is_null() == (r["rows"] == 0),
                    "time to first row"
                );
            }
            if args.require_custom && arm == 1 {
                if matches!(q.as_str(), "q06" | "q14") {
                    ensure!(io["planner_used"] == "stock" && io["fallback_reason"] == "single");
                } else {
                    ensure!(
                        io["planner_used"] == "hypergraph"
                            && !io["plan_id"].is_null()
                            && io["executor_used"] == "spareval"
                            && io["fallback_reason"].is_null(),
                        "unexpected fallback for {q}"
                    );
                }
            }
            let key = (
                kind.to_owned(),
                index / sequence.len(),
                trial,
                q.clone(),
                arm,
            );
            ensure!(
                records.insert(key, Sample { ms, peak, io }).is_none(),
                "duplicate trial"
            );
        }
    }
    if let Some(pin) = meta.get("runs_sha256") {
        ensure!(
            *pin == hex::encode(hash.finalize()),
            "archive hash mismatch"
        );
    }
    let mut result = json!({"baseline":args.baseline,"candidate":args.candidate,"verified":records.len(),"trials":trials,"series":{}});
    for kind in kinds {
        let queries = names
            .iter()
            .filter(|q| kind != "without9" || q.as_str() != "q09")
            .collect::<Vec<_>>();
        ensure!(!queries.is_empty());
        for (pass, label) in ["first", "repeat"].into_iter().enumerate() {
            let mut sums = vec![[0., 0.]; trials as usize];
            for q in &queries {
                let mut pairs = vec![];
                let mut details = json!({});
                for (arm, mode) in modes.iter().enumerate() {
                    let mut peak = 0;
                    let mut plans = BTreeMap::new();
                    let mut counters = BTreeMap::<&str, Vec<f64>>::new();
                    for i in 0..trials as usize {
                        let key = (kind.clone(), pass, i as u64 + 1, (*q).clone(), arm);
                        let r = records
                            .remove(&key)
                            .with_context(|| format!("missing trial {key:?}"))?;
                        if arm == 0 {
                            pairs.push([0., 0.]);
                        }
                        pairs[i][arm] = r.ms;
                        sums[i][arm] += r.ms;
                        peak = peak.max(r.peak);
                        let plan =
                            r.io.get("plan_id")
                                .or_else(|| r.io.get("planner_used"))
                                .and_then(Value::as_str)
                                .unwrap_or(mode);
                        *plans.entry(plan.to_owned()).or_insert(0_u64) += 1;
                        for key in [
                            "calls",
                            "gets",
                            "bytes",
                            "reads",
                            "first_ns",
                            "decoded",
                            "plan_ns",
                            "translation_terms",
                            "translation_hits",
                        ] {
                            if let Some(n) = r.io[key].as_f64() {
                                counters.entry(key).or_default().push(n);
                            }
                        }
                    }
                    let metrics = counters
                        .into_iter()
                        .map(|(k, v)| (k, median(v)))
                        .collect::<BTreeMap<_, _>>();
                    details[mode.as_str()] =
                        json!({"peak_mib":peak as f64/1048576.,"plans":plans,"median":metrics});
                }
                let mut info = stats(&pairs, args.bootstrap);
                info["workers"] = details;
                result["series"][&kind][label][q.as_str()] = info;
            }
            let name = if matches!(kind.as_str(), "pair" | "stream") {
                "isolated_sum"
            } else {
                "all"
            };
            result["series"][&kind][label][name] = stats(&sums, args.bootstrap);
        }
    }
    ensure!(records.is_empty(), "unexpected extra trials");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn historical_pairs_match_published_statistics() -> Result<()> {
        let dir = repo().join("evidence/hypergraph/c331530/disk/10/paired");
        let result = audit(Comparison {
            input: dir.join("runs.jsonl.gz"),
            oracle: repo().join("evidence/lubm/ten/answers.json"),
            manifest: None,
            baseline: "s3graph".into(),
            candidate: "hypergraph".into(),
            require_custom: true,
            bootstrap: 0,
        })?;
        let reference = json_file(&dir.join("paired.json"))?;
        assert_eq!(result["verified"], 2240);
        let mut checked = 0;
        for series in ["pair", "session"] {
            for pass in ["first", "repeat"] {
                for (query, item) in result["series"][series][pass].as_object().unwrap() {
                    if query == "isolated_sum" {
                        continue;
                    }
                    for field in ["baseline_ms", "candidate_ms", "wins", "delta_ms", "speedup"] {
                        let expected = reference["series"][series][pass][query][field]
                            .as_f64()
                            .context("published number")?;
                        ensure!(
                            (item[field].as_f64().unwrap() - expected).abs() < 1e-7,
                            "{series}/{pass}/{query}/{field}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 290);
        Ok(())
    }
    #[test]
    fn ratios_are_matched_by_trial() {
        let result = stats(&[[2., 1.], [12., 4.], [10., 2.]], 100);
        assert_eq!(result["wins"], 3);
        assert_eq!(result["speedup"], 3.);
        assert_eq!(result["delta_ms"], -8.);
    }
}
