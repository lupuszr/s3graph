//! Change only the primary question embedding, keeping the same grounded
//! snapshot, masked query and SPARQL candidate selection for every arm.
use super::*;
use std::ffi::OsString;

pub(super) const MODES: [(&str, QueryNormalization); 4] = [
    ("none", QueryNormalization::None),
    ("stripQuestionMark", QueryNormalization::StripQuestionMark),
    ("lowercase", QueryNormalization::Lowercase),
    ("both", QueryNormalization::Both),
];

pub(super) fn run(args: &[OsString]) -> Result<()> {
    ensure!(
        (args.len() == 4 || (args.len() == 5 && args[4] == "--live")) && cfg!(feature = "lateral"),
        "--normalize DBPEDIA_DB TRIPS_DB QUERY_PROVIDER EVIDENCE_DIR [--live] requires the lateral feature"
    );
    let provider = LocalModel::open(&args[2])?;
    let reference = |file: &str| -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            Path::new(&args[3]).join(file),
        )?)?)
    };
    let source = reference("dbpedia-ablation.json")?;
    let old = reference("masking.json")?;
    let extra = reference("masking-transfer.json")?;
    ensure!(old["model"] == provider.model() && source["facts_sha256"] == old["facts_sha256"]);
    ensure!(
        extra["model"] == provider.model()
            && extra["questions_sha256"]
                == hex::encode(Sha256::digest(include_bytes!(
                    "../projection/benchmark/transfer.tsv"
                )))
    );
    let mut out = json!({"rounds":N,"model":provider.model(),"facts_sha256":source["facts_sha256"],"dimensions":provider.dimensions()});
    for (group, name, qs) in [
        (
            "relations",
            MAIN,
            serde_json::from_value(source["relations"].clone())?,
        ),
        (
            "labels",
            MAIN,
            serde_json::from_value(source["labels"].clone())?,
        ),
        (
            "trips",
            TRIPS,
            travels(include_str!("../projection/benchmark/queries.tsv")),
        ),
        (
            "transfer",
            TRIPS,
            travels(include_str!("../projection/benchmark/transfer.tsv")),
        ),
    ] {
        let dir = Path::new(&args[usize::from(name == TRIPS)]);
        let snapshot = Database::local(dir)?.snapshot(None)?;
        let p = snapshot
            .projections()?
            .into_iter()
            .find(|p| p.name == name)
            .context("projection missing")?;
        let prior = if group == "transfer" {
            &extra[group]
        } else {
            &old[group]
        };
        let info = if name == TRIPS {
            &old["people"]
        } else {
            &old["dbpedia"]
        };
        // A fresh INSERT generates new ontology list blank nodes. Check the
        // model inputs and actual results, not their incidental blank IDs.
        let concepts = snapshot.projection_concepts(name)?;
        ensure!(
            p.grounded
                && p.encoding == VectorEncoding::Int8
                && p.model == provider.model()
                && p.dimensions == provider.dimensions()
                && info["triples"] == p.triples
                && info["input_sha256"]
                    == hex::encode(Sha256::digest(serde_json::to_vec(&concepts)?))
                && prior["queries"] == qs.len(),
            "unexpected snapshot for {group}"
        );
        out[name] = json!({"projection":p.sha256,"bytes":p.bytes,"version":snapshot.version,"triples":p.triples});
        let trial = Trial {
            versions: [snapshot.version; 4],
            plans: MODES.map(|(label, _)| (label, Candidates::Masked)),
            masking: true,
            normalizing: true,
        };
        let mut data = compare(dir, name, &qs, &provider, trial, None, K)?;
        ensure!(data["masks"] == prior["masks"], "mask drift for {group}");
        data["input_sha256"] = json!(hex::encode(Sha256::digest(serde_json::to_vec(&qs)?)));
        for field in ["ranks", "first"] {
            data[format!("archived_{field}_match")] =
                json!(data["none"][field] == prior["masked"][field]);
            ensure!(
                data["none"][field] == prior["masked"][field],
                "baseline drift for {group} {field}"
            );
        }
        for (label, mode) in MODES {
            let mut changed = Vec::new();
            for (i, q) in qs.iter().enumerate() {
                if mode.prepare(&q.question)? != q.question {
                    changed.push(i);
                }
            }
            data[label]["changed"] = json!(changed);
        }
        if group == "relations" {
            out["single"] = compare(dir, name, &qs, &provider, trial, None, 1)?;
            for (label, _) in MODES {
                ensure!(
                    out["single"][label]["first"] == data[label]["first"],
                    "top-1 mismatch {label}"
                );
            }
        }
        if args.len() == 5 {
            let db = Database::local(dir)?.with_embedder(LocalModel::open(&args[2])?)?;
            live(&db, name, trial, &qs, &mut data)?;
        }
        out[group] = data;
    }
    println!("{out}");
    Ok(())
}

// Repeat the actual calls with a resident external provider, using the same
// request size as the dashboard. Batched FP16 inference may move near ties.
fn live(
    db: &Database,
    name: &str,
    trial: Trial,
    questions: &[Question],
    data: &mut Value,
) -> Result<()> {
    let mut snapshots = trial
        .versions
        .into_iter()
        .map(|v| db.snapshot(Some(v)))
        .collect::<Result<Vec<_>>>()?;
    let requests = questions
        .iter()
        .map(|q| std::array::from_fn::<_, 4, _>(|i| trial.query(i, name, &q.question, K)))
        .collect::<Vec<_>>();
    let mut runs: [Run; 4] = Default::default();
    for (i, s) in snapshots.iter_mut().enumerate() {
        execute(db, s, &requests[0][i], &mut Run::default())?;
        data[MODES[i].0]["live"] = json!({"drift":[],"ranks":[]});
    }
    for round in 0..N {
        for (j, qs) in requests.iter().enumerate() {
            for slot in 0..4 {
                let i = (slot + round + j) % 4;
                let answer = execute(db, &mut snapshots[i], &qs[i], &mut runs[i])?;
                let Answer::Select { rows, .. } = answer else {
                    anyhow::bail!("expected SELECT")
                };
                let r = &mut data[MODES[i].0];
                if rows
                    .first()
                    .and_then(|row| row[0].as_ref())
                    .map(|s| s.trim_matches(['<', '>']))
                    != r["first"][j].as_str()
                {
                    r["live"]["drift"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!([round, j]));
                }
                let q = &questions[j];
                let rank = rows
                    .iter()
                    .position(|row| {
                        row[1].as_ref() == Some(&q.subject)
                            && row[2].as_ref() == Some(&q.predicate)
                            && (q.object.is_empty() || row[3].as_ref() == Some(&q.object))
                    })
                    .map(|r| r + 1);
                r["live"]["ranks"].as_array_mut().unwrap().push(json!(rank));
            }
        }
    }
    for (i, run) in runs.iter().enumerate() {
        let r = &mut data[MODES[i].0]["live"];
        r["p50_us"] = json!(pct(&run.us, 50));
        r["p95_us"] = json!(pct(&run.us, 95));
        r["us"] = json!(run.us);
        eprintln!("live {} {} us", MODES[i].0, r["p50_us"]);
    }
    Ok(())
}
