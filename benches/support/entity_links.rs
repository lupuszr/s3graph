//! Local 2^3 ablation. Legacy parsing and policy selection exist only in
//! the test binary. Each arm pins its own snapshot and immutable link index.
use super::*;
use crate::query::Answer;
use oxrdf::Literal;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, fs, path::Path, time::Instant};

const ARMS: [&str; 8] = [
    "baseline",
    "iri",
    "labels",
    "iri_labels",
    "soft",
    "iri_soft",
    "labels_soft",
    "combined",
];
const DBP: &str = "urn:rank:english";
const TRIPS: &str = "urn:trips";
const ROUNDS: usize = 3;

fn old_words(n: &NamedNode) -> String {
    let tail = if let Some((_, fragment)) = n.as_str().rsplit_once('#') {
        fragment
    } else {
        n.as_str()
            .split('?')
            .next()
            .unwrap()
            .rsplit(['/', ':'])
            .next()
            .unwrap()
    };
    verbalize::component_words(n, tail)
}

fn arms(db: &Database, name: &str) -> Result<Vec<Snapshot>> {
    let version = db.snapshot(None)?.version;
    (0..8)
        .map(|i| {
            let s = db.snapshot(Some(version))?;
            let (reg, p) = s.projection(name)?;
            ensure!(p.grounded && p.encoding == VectorEncoding::Int8);
            let index = reg.load(&p, None)?;
            if i == 7 {
                index.links(None)?;
            } else {
                let get: fn(&NamedNode) -> String = if i & 1 != 0 {
                    verbalize::words
                } else {
                    old_words
                };
                let links = Links::build(&index.data, None, get, i & 2 != 0, i & 4 != 0)?;
                ensure!(index.links.set(links).is_ok());
            }
            Ok(s)
        })
        .collect()
}

#[derive(Deserialize, Serialize, Clone)]
struct Case {
    question: String,
    subject: String,
    predicate: String,
    object: String,
}
fn travels(path: &str) -> Result<Vec<Case>> {
    fs::read_to_string(path)?
        .lines()
        .map(|line| {
            let [_, s, p, q]: [&str; 4] = line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            Ok(Case {
                question: q.into(),
                subject: format!("<urn:{s}>"),
                predicate: match p {
                    "label" => rdfs::LABEL.to_string(),
                    "type" => rdf::TYPE.to_string(),
                    _ => format!("<urn:{p}>"),
                },
                object: String::new(),
            })
        })
        .collect()
}

impl Case {
    fn query(&self, name: &str, k: usize) -> String {
        let question = Literal::new_simple_literal(&self.question);
        format!("PREFIX vec:<urn:s3graph:vector:> SELECT ?hit ?s ?p ?o ?score WHERE {{
        SERVICE vec:search {{
         ?hit vec:projection <{name}>; vec:query {question}; vec:candidates vec:masked;
         vec:topK {k}; vec:subject ?s; vec:predicate ?p; vec:object ?o; vec:graph ?g; vec:score ?score .
        }} GRAPH ?g {{ ?s ?p ?o }} }} ORDER BY DESC(?score) ?hit")
    }
}

fn vectors(db: &Path, provider: &LocalModel, name: &str, qs: &[Case]) -> Result<Vectors> {
    let mut texts = BTreeSet::new();
    for s in arms(&Database::local(db)?, name)? {
        for case in qs {
            texts.insert(case.question.clone());
            texts.extend(s.masked_question(name, &case.question)?);
        }
    }
    let mut vectors = BTreeMap::new();
    for chunk in texts
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .chunks(64)
    {
        let batch = provider.embed(chunk)?;
        ensure!(batch.len() == chunk.len());
        vectors.extend(chunk.iter().map(|&s| s.to_owned()).zip(batch));
    }
    Ok(Vectors {
        model: provider.model().into(),
        dimensions: provider.dimensions(),
        vectors,
    })
}

#[derive(Serialize, Default)]
struct Run {
    us: Vec<u64>,
    reads: u64,
    bytes: u64,
    first: Vec<String>,
    ranks: Vec<Option<usize>>,
    eligible: Vec<u64>,
    cosines: Vec<u64>,
    linked: Vec<u64>,
    weak: Vec<u64>,
    boosted: Vec<u64>,
    returned: Vec<usize>,
    winners: Vec<Vec<String>>,
    #[serde(skip)]
    digests: Vec<[u8; 32]>,
}
fn run(db: Database, name: &str, qs: &[Case], k: usize, rounds: usize) -> Result<Value> {
    let mut snaps = arms(&db, name)?;
    let requests = qs.iter().map(|q| q.query(name, k)).collect::<Vec<_>>();
    let mut results: [Run; 8] = Default::default();
    for s in &snaps {
        s.query(&requests[0])?;
    }
    for round in 0..rounds {
        for (j, q) in qs.iter().enumerate() {
            for slot in 0..8 {
                let i = (slot + round + j) % 8;
                let s = &mut snaps[i];
                let r = &mut results[i];
                s.reader.replay();
                db.take_io();
                let start = Instant::now();
                let answer = s.query(&requests[j])?;
                r.us.push(start.elapsed().as_micros() as u64);
                let io = db.take_io();
                r.reads += io.data_reads;
                r.bytes += io.data_read_bytes;
                let m = s
                    .reader
                    .metrics()
                    .vector
                    .context("missing vector metrics")?;
                ensure!(m.searches == 1 && m.probes == u64::from(k <= crate::reader::BATCH));
                let Answer::Select { rows, .. } = answer else {
                    bail!("expected SELECT")
                };
                let hash: [u8; 32] = Sha256::digest(serde_json::to_vec(&rows)?).into();
                if round > 0 {
                    ensure!(
                        r.digests[j] == hash,
                        "unstable result {} {}",
                        ARMS[i],
                        q.question
                    );
                    continue;
                }
                ensure!(rows.len() == k.min(m.eligible as usize));
                r.digests.push(hash);
                r.returned.push(rows.len());
                r.eligible.push(m.eligible);
                r.cosines.push(m.cosines);
                r.linked.push(m.linked_entities);
                r.weak.push(m.weak_entities);
                r.boosted.push(m.boosted);
                let first = rows.first().context("missing first hit")?;
                r.first
                    .push(first[0].as_ref().unwrap().trim_matches(['<', '>']).into());
                if k == 25 {
                    r.winners
                        .push(first[1..].iter().flatten().cloned().collect());
                }
                r.ranks.push(
                    rows.iter()
                        .position(|row| {
                            row[1].as_ref() == Some(&q.subject)
                                && row[2].as_ref() == Some(&q.predicate)
                                && (q.object.is_empty() || row[3].as_ref() == Some(&q.object))
                        })
                        .map(|x| x + 1),
                );
            }
        }
    }
    let mut out = json!({});
    for (arm, r) in ARMS.into_iter().zip(results) {
        let mut times = r.us.clone();
        times.sort_unstable();
        let mut row = json!(r);
        for p in [50, 95] {
            row[format!("p{p}_us")] = json!(times[(times.len() * p).div_ceil(100) - 1]);
        }
        row["sha256"] = json!(hex::encode(Sha256::digest(r.digests.as_flattened())));
        out[arm] = row;
    }
    Ok(out)
}

// A private clone receives either shadow IRI nodes or deletion of the target
// names. Reuse every unchanged context embedding in the grounded projection.
fn control(
    src: &Path,
    passage: &Path,
    labels: &[Case],
    collision: bool,
) -> Result<tempfile::TempDir> {
    let tmp = tempfile::tempdir()?;
    for item in fs::read_dir(src)? {
        let f = item?;
        let name = f.file_name();
        let key = name.to_string_lossy();
        if key == "HEAD" || key.starts_with("tx-data-") || key.starts_with("tx-version-") {
            fs::copy(f.path(), tmp.path().join(&name))?;
        }
    }
    let model = LocalModel::open(passage)?;
    let model_id = model.model().to_owned();
    let db = Database::local(tmp.path())?.with_embedder(model)?;
    let (_, p) = db.snapshot(None)?.projection(DBP)?;
    let by_subject: BTreeMap<_, _> = labels.iter().map(|q| (&q.subject, &q.object)).collect();
    ensure!(by_subject.len() == 50);
    let mut lines = String::new();
    for (j, (subject, object)) in by_subject.into_iter().enumerate() {
        if collision {
            let Term::Literal(label) = object.parse()? else {
                bail!("expected literal")
            };
            let encoded = percent_encoding::utf8_percent_encode(
                label.value(),
                percent_encoding::NON_ALPHANUMERIC,
            );
            lines.push_str(&format!(
                "<https://example.org/shadow/{encoded}> {} \"Control {j}\" .\n",
                rdfs::LABEL
            ));
        } else {
            lines.push_str(&format!("{subject} {} {object} .\n", rdfs::LABEL));
        }
    }
    let op = if collision { "INSERT" } else { "DELETE" };
    db.update(
        "link-control",
        &format!("{op} DATA {{ GRAPH <{}> {{ {lines} }} }}", p.graph),
    )?;
    db.put_projection_with_encoding(
        "links",
        ProjectionSpec {
            name: DBP,
            graph: &p.graph,
            ontology: &p.ontology,
            ontology_version: p.ontology_version,
            model: &model_id,
        },
        p.encoding,
    )?;
    let (_, after) = db.snapshot(None)?.projection(DBP)?;
    ensure!(
        after.triples
            == if collision {
                p.triples + 50
            } else {
                p.triples - 50
            }
    );
    Ok(tmp)
}

#[test]
#[ignore = "requires the pinned local DBpedia and trips databases and E5 providers"]
fn entity_link_ablation() -> Result<()> {
    let path = |key| {
        env::var_os(key)
            .map(std::path::PathBuf::from)
            .with_context(|| format!("missing {key}"))
    };
    let db = path("LINK_DBPEDIA")?;
    let trips = path("LINK_TRIPS")?;
    let query = path("LINK_QUERY")?;
    let out = path("LINK_OUTPUT")?;
    let live = env::var_os("LINK_LIVE").is_some();
    let q = LocalModel::open(&query)?;
    let reference: Value = serde_json::from_slice(&fs::read("evidence/dbpedia-ablation.json")?)?;
    let previous: Value = serde_json::from_slice(&fs::read("evidence/normalization.json")?)?;
    ensure!(previous["model"] == q.model() && reference["model"] == q.model());
    let relations: Vec<Case> = serde_json::from_value(reference["relations"].clone())?;
    let labels: Vec<Case> = serde_json::from_value(reference["labels"].clone())?;
    let title = Case {
        question: "Ko je napisao delo heretics of dune".into(),
        subject: "<http://dbpedia.org/resource/Heretics_of_Dune>".into(),
        predicate: "<http://dbpedia.org/ontology/author>".into(),
        object: "<http://dbpedia.org/resource/Frank_Herbert>".into(),
    };
    let dune = vec![
        title.clone(),
        Case {
            question: "Ko je napisao delo  dune".into(),
            ..title.clone()
        },
        Case {
            question: "Ko je napisao delo dune".into(),
            ..title
        },
    ];
    let mut report = json!({"model":q.model(),"rounds":ROUNDS,"dimensions":q.dimensions()});
    for (group, qs) in [
        ("relations", relations.clone()),
        ("labels", labels.clone()),
        (
            "trips",
            travels("examples/projection/benchmark/queries.tsv")?,
        ),
        (
            "transfer",
            travels("examples/projection/benchmark/transfer.tsv")?,
        ),
        ("diagnostic", dune),
        ("collisions", relations.clone()),
        ("unlabeled", relations),
    ] {
        let fixture = matches!(group, "collisions" | "unlabeled");
        let scratch = if fixture {
            Some(control(
                &db,
                &path("LINK_PASSAGE")?,
                &labels,
                group == "collisions",
            )?)
        } else {
            None
        };
        let (dir, name) = if matches!(group, "trips" | "transfer") {
            (trips.as_path(), TRIPS)
        } else {
            (scratch.as_ref().map_or(db.as_path(), |t| t.path()), DBP)
        };
        let (_, p) = Database::local(dir)?.snapshot(None)?.projection(name)?;
        let k = if group == "diagnostic" { 25 } else { 10 };
        let model = vectors(dir, &q, name, &qs)?;
        let mut data = run(
            Database::local(dir)?.with_embedder(model)?,
            name,
            &qs,
            k,
            ROUNDS,
        )?;
        if !fixture && k == 10 {
            for field in ["ranks", "first"] {
                ensure!(
                    data["baseline"][field] == previous[group]["none"][field],
                    "baseline drift {group} {field}"
                );
            }
        }
        data["cases"] = json!(qs);
        data["projection"] = json!(p.sha256);
        data["bytes"] = json!(p.bytes);
        data["k"] = json!(k);
        if live && !fixture {
            let observed = run(
                Database::local(dir)?.with_embedder(LocalModel::open(&query)?)?,
                name,
                &qs,
                k,
                ROUNDS,
            )?;
            for arm in ARMS {
                for field in ["first", "ranks", "eligible"] {
                    ensure!(
                        observed[arm][field] == data[arm][field],
                        "live drift {group} {arm} {field}"
                    );
                }
                for field in ["us", "p50_us", "p95_us", "sha256", "reads", "bytes"] {
                    data[arm]["live"][field] = observed[arm][field].clone();
                }
            }
        }
        report[group] = data;
        fs::write(&out, serde_json::to_vec(&report)?)?;
        eprintln!("verified {group}");
    }
    Ok(())
}
