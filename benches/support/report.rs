//! Recompute a compact summary from immutable per-process JSON lines.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    ((values[n / 2] + values[(n - 1) / 2]) * 500.).round() / 1000.
}
pub fn report(dir: &Path) -> Result<()> {
    let mut result = vec![];
    let mut answers = BTreeMap::new();
    let mut total = 0;
    let mut remote = 0;
    let mut peak = 0;
    for file in ["trials", "named", "layouts", "codecs"] {
        let mut groups = BTreeMap::<String, Vec<Value>>::new();
        for line in fs::read_to_string(dir.join(format!("{file}.jsonl")))?.lines() {
            let pair: Value = serde_json::from_str(line)?;
            let rss = pair["peak_bytes"].as_u64().context("missing RSS")?;
            peak = peak.max(rss);
            let runs = pair["runs"].as_array().context("missing runs")?;
            ensure!(
                rss <= 256 << 20
                    && pair["verified"] == true
                    && runs.len() == 2
                    && runs[0]["phase"] == "cold"
                    && runs[1]["phase"] == "warm"
            );
            ensure!(runs[1]["io"]["reads"] == 0 && runs[1]["io"]["bytes"] == 0);
            let minio = pair["minio"].as_bool().context("missing backend")?;
            let query = (&pair["view"], &pair["case"]);
            let k = serde_json::to_string(&query)?;
            for run in runs {
                total += 1;
                remote += usize::from(minio);
                ensure!(
                    run["io"]["gets"]
                        == if minio {
                            run["io"]["reads"].clone()
                        } else {
                            json!(0)
                        }
                );
                let answer = (&run["rows"], &run["answer_sha256"]);
                let prior = answers.entry(k.clone()).or_insert(json!(answer));
                ensure!(prior == &json!(answer), "query parity");
            }
            let key = serde_json::to_string(
                &[
                    "dataset", "minio", "copy", "single", "full", "lateral", "view", "case",
                ]
                .map(|k| &pair[k]),
            )?;
            groups.entry(key).or_default().push(pair);
        }
        for group in groups.values() {
            let mut v = group[0].clone();
            let obj = v.as_object_mut().unwrap();
            for k in ["runs", "verified", "trial", "peak_bytes"] {
                obj.remove(k);
            }
            let get = |i: usize, k: &str| {
                median(
                    group
                        .iter()
                        .map(|x| x["runs"][i][k].as_f64().unwrap())
                        .collect(),
                )
            };
            let cold = &group[0]["runs"][0];
            let warm = &group[0]["runs"][1];
            let max = group
                .iter()
                .map(|r| r["peak_bytes"].as_u64().unwrap())
                .max()
                .unwrap();
            for x in group {
                ensure!(
                    x["runs"][0]["io"]["bytes"] == cold["io"]["bytes"]
                        && x["runs"][0]["io"]["reads"] == cold["io"]["reads"]
                )
            }
            result.push(json!({"file":file,"settings":v,"pairs":group.len(),"cold_ms":get(0,"ms"),"warm_ms":get(1,"ms"),"rows":cold["rows"],"reads":cold["io"]["reads"],"gets":cold["io"]["gets"],"bytes":cold["io"]["bytes"],"cold_copy":cold["io"]["copied"],"warm_copy":warm["io"]["copied"],"peak_bytes":max}));
        }
    }
    let mut objects = 0;
    for name in ["raw", "real", "aligned", "packed", "n1000", "n10000"] {
        let load = |action: &str| -> Result<Value> {
            Ok(serde_json::from_slice(&fs::read(
                dir.join(format!("{action}-{name}.json")),
            )?)?)
        };
        let a = load("stage")?;
        let b = load("cleanup")?;
        ensure!(a["staged"] == b["deleted"] && b["remaining"] == 0);
        objects += b["deleted"].as_u64().context("missing deleted count")?;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"executions":total,"minio":remote,"peak_bytes":peak,"deleted":objects,"remaining":0,"answers":answers,"groups":result})
        )?
    );
    Ok(())
}
