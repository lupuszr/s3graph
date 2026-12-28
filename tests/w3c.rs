use anyhow::{Result, ensure};
use oxrdf::{Graph, Triple, graph::CanonicalizationAlgorithm};
use oxrdfio::{RdfFormat, RdfParser};
use s3graph::{
    planner::Planner,
    predicates::PredicateMode,
    prepare,
    query::Answer,
    reader::{Policy, Reader},
    store::Local,
    writer,
};
use sparesults::{QueryResultsFormat, QueryResultsParser, ReaderQueryResultsParserOutput};
use std::{
    fs::{self, File},
    path::PathBuf,
};

fn graph(iter: impl IntoIterator<Item = Triple>) -> Graph {
    let mut g = Graph::new();
    for triple in iter {
        g.insert(&triple);
    }
    g.canonicalize(CanonicalizationAlgorithm::Unstable);
    g
}
#[test]
#[ignore = "set W3C_SUITE to the pinned rdf-tests checkout"]
fn official() -> Result<()> {
    run_suite(
        PredicateMode::default(),
        Policy::default(),
        Planner::default(),
        false,
    )
}

#[test]
#[ignore = "set W3C_SUITE to the pinned rdf-tests checkout"]
fn official_previous_reader() -> Result<()> {
    run_suite(
        PredicateMode::default(),
        Policy::default(),
        Planner::default(),
        true,
    )
}

#[test]
#[ignore = "set W3C_SUITE to the pinned rdf-tests checkout"]
fn official_without_optimizations() -> Result<()> {
    run_suite(
        PredicateMode::Frequent,
        Policy {
            graph_dedup: false,
            share_terms: false,
            graph_index: false,
            adaptive_joins: false,
            subject_cache: false,
            prune_optional: false,
            ..Policy::default()
        },
        Planner::Legacy,
        true,
    )
}

#[cfg(feature = "lateral")]
#[test]
#[ignore = "set W3C_SUITE to the pinned rdf-tests checkout"]
fn official_adaptive() -> Result<()> {
    run_suite(
        PredicateMode::default(),
        Policy::default(),
        Planner::Adaptive,
        false,
    )
}

fn run_suite(
    mode: PredicateMode,
    policy: Policy,
    planner: Planner,
    previous_reader: bool,
) -> Result<()> {
    let suite = PathBuf::from(std::env::var("W3C_SUITE")?);
    let pin = std::process::Command::new("git")
        .current_dir(&suite)
        .args(["rev-parse", "HEAD"])
        .output()?;
    ensure!(String::from_utf8(pin.stdout)?.trim() == "03a6561af4a7e4ef782b00a37716ec1f8d3b76b3");
    let mut custom = 0;
    let mut count = 0;
    for name in [
        "pp01",
        "pp02",
        "pp03",
        "pp06",
        "pp07",
        "pp08",
        "pp09",
        "pp10",
        "pp11",
        "pp12",
        "pp14",
        "exists01",
        "exists02",
        "constructwhere01",
        "constructwhere02",
        "constructwhere03",
        "constructlist",
    ] {
        let kind = if name.starts_with("pp") {
            "property-path"
        } else if name.starts_with("exists") {
            "exists"
        } else {
            "construct"
        };
        let base = suite.join("sparql/sparql11").join(kind);
        let inputs = match name {
            "pp02" => vec!["pp01"],
            "pp06" => vec!["pp061", "pp062"],
            "pp12" => vec!["pp11"],
            "exists02" => vec!["exists01"],
            _ if kind == "construct" => vec!["data"],
            _ => vec![name],
        };
        let q = fs::read_to_string(
            base.join(format!("{}.rq", if name == "pp07" { "pp06" } else { name })),
        )?;
        for split in [false, true] {
            let tmp = tempfile::tempdir()?;
            let mut docs = vec![];
            for file in &inputs {
                let path = base.join(format!("{file}.ttl"));
                let g = if matches!(name, "pp06" | "pp07") {
                    format!("file://{}", path.display())
                } else {
                    String::new()
                };
                if split {
                    for quad in
                        RdfParser::from_format(RdfFormat::Turtle).for_reader(File::open(path)?)
                    {
                        let p = tmp.path().join(format!("{}.nt", docs.len()));
                        fs::write(&p, format!("{} .\n", quad?))?;
                        docs.push((p, g.clone()))
                    }
                } else {
                    docs.push((path, g))
                }
            }
            let mut prepared = vec![];
            for (i, (src, g)) in docs.iter().enumerate() {
                let p = tmp.path().join(i.to_string());
                prepare::prepare(src, &p, &format!("d{i}"))?;
                prepared.push((p, g))
            }
            let out = tmp.path().join("out");
            writer::from_prepared_with_index(
                prepared.iter().map(|(p, g)| (p.as_path(), g.as_str())),
                &out,
                Default::default(),
                mode,
            )?;
            let packed = tmp.path().join("compact");
            s3graph::compact::compact(&out, &packed, u64::MAX)?;
            for out in [out, packed] {
                let anchor = serde_json::from_slice(&fs::read(out.join("pin.json"))?)?;
                let mut rd = Reader::open(Box::new(Local(out)), &anchor, policy)?;
                rd.set_planner(planner)?;
                if previous_reader {
                    rd.set_optimizations(s3graph::reader::ReadOptimizations::NONE);
                }
                let result = rd.query(&q)?;
                custom += usize::from(rd.metrics().planning.planner_used == "hypergraph");
                if kind == "construct" {
                    let Answer::Graph(actual) = result else {
                        panic!()
                    };
                    let target = RdfParser::from_format(RdfFormat::Turtle)
                        .for_reader(File::open(base.join(format!("{name}result.ttl")))?)
                        .map(|q| q.map(Triple::from))
                        .collect::<Result<Vec<_>, _>>()?;
                    let rows = actual
                        .iter()
                        .map(|s| s.parse::<Triple>())
                        .collect::<Result<Vec<_>, _>>()?;
                    assert_eq!(graph(rows), graph(target), "{name}");
                } else {
                    let reference = QueryResultsParser::from_format(QueryResultsFormat::Xml)
                        .for_reader(File::open(base.join(format!("{name}.srx")))?)?;
                    match (reference, result) {
                        (ReaderQueryResultsParserOutput::Boolean(v), Answer::Ask(a)) => {
                            assert_eq!(v, a)
                        }
                        (
                            ReaderQueryResultsParserOutput::Solutions(target),
                            Answer::Select { vars, mut rows },
                        ) => {
                            let mut expected = target
                                .variables()
                                .iter()
                                .map(|v| v.as_str().to_owned())
                                .collect::<Vec<_>>();
                            expected.sort();
                            let mut v = vars.clone();
                            v.sort();
                            assert_eq!(v, expected);
                            let mut want = vec![];
                            for row in target {
                                let row = row?;
                                want.push(
                                    vars.iter()
                                        .map(|v| row.get(v.as_str()).map(ToString::to_string))
                                        .collect::<Vec<_>>(),
                                )
                            }
                            if name != "pp14" {
                                want.sort();
                                rows.sort()
                            }
                            assert_eq!(want, rows, "{name}")
                        }
                        _ => panic!("{name}: wrong result form"),
                    }
                }
                println!(
                    "{name} split={split} segments={} {} PASS",
                    docs.len(),
                    rd.catalog.format
                );
                count += 1;
            }
        }
    }
    println!("{planner:?} hypergraph coverage {custom}/{count}");
    assert_eq!(count, 68);
    Ok(())
}

#[path = "w3c/updates.rs"]
mod updates;
