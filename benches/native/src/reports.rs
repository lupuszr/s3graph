use crate::*;
use std::collections::BTreeSet;

pub(super) fn reader(path: &Path) -> Result<impl BufRead> {
    let file = File::open(path)?;
    let raw: Box<dyn Read> = if path.extension().is_some_and(|e| e == "gz") {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    Ok(BufReader::new(raw))
}
fn median(items: &mut [u64]) -> f64 {
    items.sort_unstable();
    (items[(items.len() - 1) / 2] as f64 + items[items.len() / 2] as f64) / 2.0
}

// Keep worker lifetime measurements separate from per-operation HTTP measurements.
fn normalize(mut trial: Value) -> Result<Value> {
    if trial["schema"] == 1 {
        if trial["engine"] == "rustfs" {
            ensure!(trial["cleanup"]["remaining"] == 0, "missing cleanup");
        }
        return Ok(trial);
    }
    if trial["runs"].is_array() {
        ensure!(trial["status"] == 0 && trial["input"].is_string());
        let runs = trial["runs"].as_array().unwrap();
        ensure!(
            runs.len().is_multiple_of(2)
                && runs.len() == trial["order"].as_array().context("order")?.len()
        );
        let mut records = vec![];
        for (i, r) in runs.iter().enumerate() {
            let pos = i % (runs.len() / 2);
            ensure!(
                r["verified"] == true
                    && r["sha256"].is_string()
                    && trial["order"][pos] == r["query"]
                    && trial["order"][i] == r["query"]
            );
            records.push(
                json!({"name":r["query"],"pass":i/(runs.len()/2),"answers":[r["rows"],r["sha256"]],
                "us":(r["query_ms"].as_f64().context("missing time")?*1000.).round() as u64,
                "worker_rss":trial["peak_bytes"],"worker_cpu_us":trial["cpu_us"],
                "io":{"s3_gets":r["io"]["gets"]},"open_ms":trial["open_ms"]}),
            );
        }
        trial["suite"] = json!("planner");
        trial["case"] = json!([trial["input"], trial["series"]]);
        trial["profile"] = json!([trial["storage"], trial["layout"]]);
        trial["records"] = records.into();
    } else if trial["records"].is_array() {
        if trial["engine"] == "rustfs" {
            ensure!(trial["cleanup"]["remaining"] == 0);
        }
        trial["suite"] = json!(format!(
            "embedded-{}",
            trial["mode"].as_str().unwrap_or("read")
        ));
        trial["profile"] = trial["writer"].clone();
        let mut records = vec![];
        for r in trial["records"].as_array().unwrap() {
            if let Some(samples) = r["samples"].as_array() {
                ensure!(
                    samples.len() == 1
                        && samples[0]["rows"] == 80400
                        && samples[0]["version"] == 546
                );
                let s = &samples[0];
                records.push(json!({"name":"chunks","answers":[s["rows"],s["input"]],"variant":s["mib"],
                    "us":s["us"],"worker_rss":r["rss"],"worker_cpu_us":r["cpu_us"],"io":{"s3_puts":s["io"]["puts"],"s3_gets":s["io"]["gets"]}}));
                continue;
            }
            ensure!(r["answer"]["sha256"].is_string() || r["sha256"].is_string());
            let mut record = json!({"worker_rss":r["peak_bytes"],"worker_cpu_us":r["cpu_us"],"open_us":r["open_ns"].as_u64().map(|n|n/1000),
                "answers":[r["answer"],r["sha256"]],"name":r["name"],"pass":r["pass"],"variant":r["variant"]});
            if let Some(commits) = r["commits"].as_array() {
                ensure!(
                    !commits.is_empty()
                        && commits.len()
                            == r["requests"].as_array().context("request hashes")?.len()
                );
                let mut ns = 0;
                for c in commits {
                    ns += c
                        .as_u64()
                        .or_else(|| c[0].as_u64())
                        .context("missing commit time")?;
                }
                record["name"] = json!("commit");
                record["us"] = json!(ns / 1000);
                record["source"] = r["requests"].clone();
            } else {
                record["us"] = json!(r["ns"].as_u64().context("query time")? / 1000);
                record["io"] = json!({"s3_gets":r["io"]["io"]["gets"]});
            }
            records.push(record);
        }
        trial["records"] = records.into();
    } else if trial["phase"] == "compact-original"
        || trial["method"].is_string()
        || trial["phase"] == "paired"
    {
        let (phase, data, after) = if trial["phase"] == "compact-original" {
            (
                "compact",
                &trial["details"]["cost"],
                &trial["details"]["after"],
            )
        } else if trial["phase"] == "paired" {
            ("paired", &trial["result"], &trial["after"])
        } else {
            ("replay", &trial["history"], &trial["after"])
        };
        ensure!(after["digest"].is_string());
        let mut records = vec![];
        for item in data["samples"].as_array().context("operations")? {
            records.push(json!({"name":item["op"],"us":item["us"],"variant":item["method"],"answers":after["digest"],
                "worker_rss":data["rss"],"worker_cpu_us":data["cpu_us"],"io":{"s3_gets":item["io"]["gets"],"s3_puts":item["io"]["puts"]}}));
        }
        trial["engine"] = if trial["cleanup"].is_object() {
            ensure!(trial["cleanup"]["remaining"] == 0);
            json!("rustfs")
        } else {
            json!("disk")
        };
        trial["profile"] = trial["method"].clone();
        trial["case"] = json!(phase);
        trial["suite"] = json!("overlap");
        trial["records"] = records.into();
    } else {
        bail!("unknown evidence schema")
    }
    Ok(trial)
}

pub fn report(files: &[PathBuf], html: Option<&Path>) -> Result<()> {
    let mut verified = BTreeMap::new();
    let mut groups: BTreeMap<String, BTreeMap<&str, Vec<u64>>> = BTreeMap::new();
    for file in files {
        for line in reader(file)?.lines() {
            let trial = normalize(serde_json::from_str(&line?)?)?;
            let rows = trial["records"].as_array().context("missing records")?;
            ensure!(!rows.is_empty() && trial["engine"].is_string());
            for row in rows {
                let case = json!([
                    trial["suite"],
                    trial["case"],
                    row["name"],
                    row["pass"],
                    row["id"],
                    trial["clients"]
                ]);
                ensure!(
                    row["valid"] != false && row["us"].is_u64(),
                    "invalid sample {case}"
                );
                let fingerprint =
                    json!([row["answers"], row["query"], row["source"], row["after"]]);
                if let Some(other) = verified.insert(case.to_string(), fingerprint.clone()) {
                    ensure!(
                        other == fingerprint,
                        "answers or inputs disagree for {case}"
                    );
                }
                let key = json!([
                    case,
                    trial["engine"],
                    trial["profile"],
                    trial["group"],
                    trial["flags"],
                    row["variant"],
                    trial["worker"],
                    trial["binary_sha256"]
                ])
                .to_string();
                let entry = groups.entry(key).or_default();
                let combined = &row["resources"]["combined"];
                let disk = &trial["disk"]["closed"];
                for (source, fields) in [
                    (
                        row,
                        &[
                            "us",
                            "p50_us",
                            "p95_us",
                            "p99_us",
                            "worker_rss",
                            "worker_cpu_us",
                            "open_us",
                        ][..],
                    ),
                    (
                        combined,
                        &["rss", "footprint", "cpu_us", "read", "written", "idle"],
                    ),
                    (
                        &row["io"],
                        &[
                            "s3_gets",
                            "s3_puts",
                            "s3_deletes",
                            "workspace_spill_rows",
                            "workspace_peak_bytes",
                        ],
                    ),
                    (disk, &["logical", "allocated"]),
                    (&disk["s3"], &["payload"]),
                ] {
                    for &k in fields {
                        if let Some(n) = source[k].as_u64() {
                            entry.entry(k).or_default().push(n);
                        }
                    }
                }
                if let Some(open) = row["open_ms"].as_f64() {
                    entry
                        .entry("open_us")
                        .or_default()
                        .push((open * 1000.).round() as u64);
                }
                if let Some(r) = row["ops_s"].as_f64() {
                    entry
                        .entry("milli_ops_s")
                        .or_default()
                        .push((1000. * r).round() as u64);
                }
            }
        }
    }
    ensure!(!groups.is_empty(), "no valid samples");
    let mut results = Vec::new();
    for (key, fields) in groups {
        let mut record =
            json!({"group":serde_json::from_str::<Value>(&key)?,"samples":fields["us"].len()});
        for (k, mut values) in fields {
            if k == "milli_ops_s" {
                record["ops_s"] = (median(&mut values) / 1000.).into();
            } else {
                record[k] = median(&mut values).into();
            }
        }
        results.push(record);
    }
    if let Some(path) = html {
        render(&mut create(path)?, &results)?;
    }
    for r in results {
        println!("{r}");
    }
    Ok(())
}

fn render(out: &mut impl Write, rows: &[Value]) -> Result<()> {
    let fields = [
        ("samples", "n", 1.),
        ("us", "ms", 1000.),
        ("p95_us", "p95 ms", 1000.),
        ("p99_us", "p99 ms", 1000.),
        ("ops_s", "ops/s", 1.),
        ("rss", "RSS MiB", 1048576.),
        ("cpu_us", "CPU ms", 1000.),
        ("written", "Written MiB", 1048576.),
        ("allocated", "Disk MiB", 1048576.),
        ("s3_gets", "GET", 1.),
        ("s3_puts", "PUT", 1.),
        ("worker_rss", "Worker MiB", 1048576.),
        ("worker_cpu_us", "Worker CPU ms", 1000.),
    ];
    out.write_all(br#"<!doctype html><meta charset="utf-8"><title>s3graph benchmarks</title>
<style>body{font:15px system-ui;margin:2rem;color:#142b30}table{border-collapse:collapse}td,th{padding:8px;border-bottom:1px solid #dde6eb;text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap}th{position:sticky;top:0;color:white;background:#144d50}tr:nth-child(even){background:#f3f9fb}td:first-child{text-align:left}</style>
<h1>s3graph benchmarks</h1><p>Medians of completed samples. Percentiles are per batch. HTTP RSS includes local object storage. Worker measurements cover the whole process.</p>
<table><thead><tr><th>Suite / case / operation / pass / ID / clients</th><th>Engine and controls</th>"#)?;
    for (_, label, _) in fields {
        write!(out, "<th>{label}</th>")?;
    }
    write!(out, "</tr></thead><tbody>")?;
    for row in rows {
        let group = row["group"].as_array().context("group")?;
        let label = |parts: &[Value]| {
            parts
                .iter()
                .filter(|x| {
                    !x.is_null() && !x.is_array() || x.as_array().is_some_and(|a| !a.is_empty())
                })
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string())
                })
                .collect::<Vec<_>>()
                .join(" / ")
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        write!(
            out,
            "<tr><td>{}</td><td>{}</td>",
            label(group[0].as_array().context("case")?),
            label(&group[1..])
        )?;
        for (k, _, scale) in fields {
            if let Some(x) = row[k].as_f64() {
                write!(out, "<td>{:.3}</td>", x / scale)?;
            } else {
                write!(out, "<td>&ndash;</td>")?;
            }
        }
        write!(out, "</tr>")?;
    }
    write!(out, "</tbody></table>")?;
    Ok(())
}

pub fn ranges(path: &Path, budgets: &[u64]) -> Result<()> {
    let mut captures = 0;
    let mut events = vec![];
    let mut ids = BTreeMap::new();
    let mut active = None;
    for line in reader(path)?.lines() {
        let line = line?;
        if line.starts_with('{') {
            let v: Value = serde_json::from_str(&line)?;
            ensure!(v["remaining"] == 0);
            captures += 1;
            simulate(
                &v["suite"],
                v["events"].as_array().context("events")?,
                budgets,
            )?;
            continue;
        }
        let words: Vec<_> = line.split_whitespace().collect();
        match words.as_slice() {
            ["BEGIN", suite, phase, q] => {
                ensure!(active.is_none());
                active = Some(json!({"suite":suite,"pass":phase,"query":q,"ranges":[]}));
            }
            ["RANGE", id, start, len] if active.is_some() => {
                let n = ids.len();
                let num = *ids.entry(id.to_string()).or_insert(n);
                active.as_mut().unwrap()["ranges"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!([num, start.parse::<u64>()?, len.parse::<u64>()?]));
            }
            ["END", gets] => {
                let mut event = active.take().context("end without begin")?;
                event["gets"] = gets.parse::<u64>()?.into();
                events.push(event);
            }
            ["CLEAN", name] => {
                captures += 1;
                simulate(&json!(name), &events, budgets)?;
                events.clear();
            }
            _ => {}
        }
    }
    ensure!(
        active.is_none() && events.is_empty() && captures > 0,
        "missing or incomplete range capture"
    );
    Ok(())
}
fn simulate(name: &Value, events: &[Value], budgets: &[u64]) -> Result<()> {
    ensure!(!events.is_empty());
    for mib in budgets {
        let limit = mib.checked_mul(1 << 20).context("invalid capacity")?;
        let mut cache = BTreeMap::new();
        let mut order = BTreeSet::new();
        let (mut used, mut peak, mut seq) = (0, 0, 0_u64);
        let mut totals: BTreeMap<String, [u64; 3]> = BTreeMap::new();
        for e in events {
            let ranges = e["ranges"].as_array().context("ranges")?;
            let total = e["gets"].as_u64().context("gets")?;
            ensure!(total >= ranges.len() as u64);
            let values = totals.entry(e["pass"].to_string()).or_default();
            values[0] += total;
            values[1] += total - ranges.len() as u64;
            for item in ranges {
                let key: [u64; 3] = serde_json::from_value(item.clone())?;
                let cost = key[2] + 128;
                seq += 1;
                if let Some(previous) = cache.remove(&key) {
                    order.remove(&(previous, key));
                } else {
                    values[1] += 1;
                    values[2] += key[2];
                    if cost > limit {
                        continue;
                    }
                    while used + cost > limit {
                        let (_, old) = order.pop_first().context("LRU empty")?;
                        cache.remove(&old);
                        used -= old[2] + 128;
                    }
                    used += cost;
                    peak = peak.max(used);
                }
                order.insert((seq, key));
                cache.insert(key, seq);
            }
        }
        for (phase, [total, missed, bytes]) in totals {
            println!(
                "{}",
                json!({"suite":name,"phase":serde_json::from_str::<Value>(&phase)?,"mib":mib,"total":total,"missed":missed,"bytes":bytes,"peak":peak})
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_answers_in_a_batch_fail_before_publication() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("trial.jsonl");
        let mut file = create(&path)?;
        let mut record = json!({"schema":1,"engine":"disk","case":"join","records":[{"name":"q","us":120,"answers":["first"]}]});
        emit(&mut file, &record)?;
        record["engine"] = json!("oxigraph");
        record["records"][0]["answers"] = json!(["different"]);
        emit(&mut file, &record)?;
        let page = temp.path().join("report.html");
        assert!(report(&[path], Some(&page)).is_err());
        assert!(!page.exists());
        Ok(())
    }
    #[test]
    fn cleanup_required_and_order_checked() {
        assert!(
            normalize(json!({"schema":1,"engine":"rustfs","cleanup":{"remaining":1}})).is_err()
        );
        assert!(normalize(json!({"runs":[{"query":"q01","verified":true,"sha256":"a","query_ms":1},
            {"query":"q02","verified":true,"sha256":"b","query_ms":2}],"order":["q01","q02"],"status":0,"input":"abc"})).is_err());
    }
    #[test]
    fn percentile_is_not_a_pooled_average() {
        assert_eq!(median(&mut [15, 10, 8, 99]), 12.5);
        assert_eq!(median(&mut [15, 10, 99]), 15.);
    }
    #[test]
    fn rejected_partial_trace() -> Result<()> {
        let mut trace = tempfile::NamedTempFile::new()?;
        writeln!(trace, "BEGIN test cold q01\nRANGE object 0 100")?;
        assert!(ranges(trace.path(), &[1]).is_err());
        Ok(())
    }
}
