use crate::http::{self, Job, Server};
use crate::*;
use store::Store;
#[path = "lifecycle.rs"]
mod lifecycle;

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Suite {
    Counter,
    Race,
    Writes,
    Agents,
    Lubm,
    Scale,
    Updates,
    Lifecycle,
    Uploads,
    Spill,
    Fanout,
    Smoke,
}
const COUNT: &str =
    "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <did:dkg:context-graph:agents> { ?s ?p ?o } }";
const BY_P: &str = "SELECT ?p (COUNT(*) AS ?n) WHERE { GRAPH <did:dkg:context-graph:agents> { ?s ?p ?o } } GROUP BY ?p";
const TYPES: &str = "SELECT ?s ?t WHERE { GRAPH <did:dkg:context-graph:agents> { ?s a ?t } }";
const ALL: &str = "SELECT ?s ?p ?o WHERE { GRAPH <did:dkg:context-graph:agents> { ?s ?p ?o } }";
const SEED: &str = "INSERT DATA { <urn:counter> <urn:value> 0 }";
const CHECK: &str = "SELECT ?n WHERE { <urn:counter> <urn:value> ?n }";
const INC: &str = "DELETE { <urn:counter> <urn:value> ?n }
INSERT { <urn:counter> <urn:value> ?next }
WHERE { <urn:counter> <urn:value> ?n BIND(?n + 1 AS ?next) }";

pub fn flags(profile: &str) -> Result<Vec<String>> {
    let all = "--rdf-cache-mib 16 --singleflight --shared-prefetch-pool --no-read-diagnostics";
    let transport = match profile {
        "default" | "tree" => return Ok(vec![]),
        "segment" => return Ok(vec!["--insert-filter-mib=0".into()]),
        "ram" => return Ok(vec!["--insert-filter-mib=64".into()]),
        x if x.starts_with("cache-only-") => {
            return Ok(vec![format!(
                "--decoded-cache-mib={}",
                x[11..].parse::<u32>()?
            )]);
        }
        "base" => "",
        "cache" => "--rdf-cache-mib 16",
        "flight" => "--singleflight",
        "pool" => "--shared-prefetch-pool",
        "lean" => "--no-read-diagnostics",
        "transport" => all,
        "count" | "compact" | "decoded" | "budget" | "all" | "memory-base" | "spill-budget"
        | "spill-both" => all,
        x if x.starts_with("workspace-") || x.starts_with("decoded-") => all,
        _ => bail!("unknown profile {profile}"),
    };
    let mut args: Vec<String> = transport.split_whitespace().map(str::to_owned).collect();
    let workspace = profile
        .strip_prefix("workspace-")
        .map(str::parse::<u32>)
        .transpose()?
        .unwrap_or(if matches!(profile, "spill-budget" | "spill-both") {
            32
        } else if matches!(profile, "budget" | "all") {
            128
        } else {
            0
        });
    let cache = profile
        .strip_prefix("decoded-")
        .map(str::parse::<u32>)
        .transpose()?
        .unwrap_or(
            if matches!(profile, "decoded" | "all") || profile.starts_with("workspace-") {
                32
            } else {
                0
            },
        );
    let full =
        profile.starts_with("workspace-") || profile.starts_with("decoded-") || profile == "all";
    args.extend([
        format!("--indexed-counts={}", full || profile == "count"),
        format!(
            "--compact-seen={}",
            full || matches!(profile, "compact" | "spill-both")
        ),
        format!("--workspace-mib={workspace}"),
        format!("--decoded-cache-mib={cache}"),
    ]);
    Ok(args)
}
fn binding(data: &[u8], full: bool) -> Result<Value> {
    if full {
        return answer::triples(data);
    }
    let (cols, rows) = answer::parse(data)?;
    answer::bindings(&cols, rows)
}
fn timed(server: &Server, jobs: &[Vec<Job>], settle: bool) -> Result<(Vec<Bytes>, Value)> {
    let conn = &server.conns[0];
    let before = conn.counters()?;
    let conns: Vec<_> = server.conns.iter().collect();
    let ((replies, summary), mut row) =
        measure::measure(&server.pids, settle, || http::drive(&conns, jobs))?;
    row["io"] = conn.delta(&before)?;
    for name in ["errors", "rejected"] {
        ensure!(
            row["io"][name].as_u64().unwrap_or_default() == 0,
            "unexpected {name}"
        );
    }
    row.as_object_mut()
        .unwrap()
        .extend(summary.as_object().unwrap().clone());
    row["us"] = row["elapsed_us"].take();
    row.as_object_mut().unwrap().remove("elapsed_us");
    let mut data = vec![];
    for (reply, job) in replies.into_iter().zip(jobs.iter().flatten()) {
        if job.query() {
            data.push(reply.data);
        }
    }
    Ok((data, row))
}
fn validate_versions(row: &Value, start: u64) -> Result<()> {
    let mut versions = row["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["version"].as_u64().context("version"))
        .collect::<Result<Vec<_>>>()?;
    versions.sort_unstable();
    ensure!(
        versions
            .iter()
            .copied()
            .eq(start..start + versions.len() as u64),
        "lost or duplicate version"
    );
    Ok(())
}
fn counter(opts: &Run, server: &Server, records: &mut Vec<Value>) -> Result<()> {
    server.one(&Job::update(SEED))?;
    let jobs = (1..=opts.operations)
        .map(|i| Job::update(INC).key(format!("write-{i}")))
        .collect::<Vec<_>>();
    if opts.trace {
        for job in &jobs {
            let (_, mut row) = timed(server, &[vec![job.clone()]], false)?;
            row["name"] = json!("increment");
            records.push(row);
        }
    } else {
        let (_, mut row) = timed(server, &[jobs], false)?;
        if !row["io"].as_object().unwrap().is_empty() {
            validate_versions(&row, 2)?;
        }
        row["name"] = json!("counter");
        records.push(row);
    }
    let data = server.one(&Job::select(CHECK))?;
    let (_, result) = answer::parse(&data)?;
    let observed = result
        .iter()
        .map(|row| answer::integer(row[0].as_deref().context("counter")?))
        .collect::<Result<Vec<_>>>()?;
    for row in records {
        row["valid"] = json!(observed == [opts.operations as u64]);
        row["after"] = json!(observed);
    }
    Ok(())
}
fn race(opts: &Run, db: &Store, records: &mut Vec<Value>) -> Result<()> {
    ensure!(db.engine.sg(), "requires s3graph");
    let left = Server::start(db, opts, 4, 4, "tree")?;
    let right = Server::start(db, opts, 4, 4, "tree")?;
    left.one(&Job::update(SEED).key("initial".into()))?;
    let connections = left.conns.iter().chain(&right.conns).collect::<Vec<_>>();
    let jobs = (0..32)
        .map(|i| Job::update(INC).key(format!("inc-{i}")))
        .collect::<Vec<_>>();
    let waves = jobs.chunks(8).map(|v| v.to_vec()).collect::<Vec<_>>();
    let (rows, mut record) = http::drive(&connections, &waves)?;
    validate_versions(&record, 2)?;
    let mut metrics = vec![];
    for s in [left, right] {
        ensure!(answer::count(&s.one(&Job::select(CHECK))?)? == 32);
        metrics.push(s.conns[0].counters()?);
        s.close()?;
    }
    ensure!(
        metrics
            .iter()
            .map(|m| m["cas_conflicts_total"])
            .sum::<u64>()
            > 0,
        "no competing HEAD publication observed"
    );
    let again = Server::start(db, opts, 1, 4, "tree")?;
    for (mut job, original) in jobs.into_iter().zip(rows) {
        job.replay = true;
        let receipt = again.conns[0].send(&job)?;
        ensure!(receipt.stats["version"] == original.stats["version"]);
    }
    ensure!(
        answer::count(&again.one(&Job::select(CHECK))?)? == 32
            && again.conns[0].counters()?["head_puts_total"] == 0
    );
    again.close()?;
    record["name"] = json!("two-writer-race");
    record["us"] = record["elapsed_us"].clone();
    record["servers"] = json!(metrics);
    record["after"] = 32.into();
    records.push(record);
    Ok(())
}

fn dkg(opts: &Run) -> Result<&Path> {
    opts.dkg
        .as_deref()
        .context("--dkg requires the directory containing nt/")
}
fn waves(opts: &Run) -> Result<Vec<Vec<Job>>> {
    fixtures::history(
        opts.inputs
            .as_deref()
            .context("--inputs requires 136 ordered requests")?,
    )
}
fn lubm(opts: &Run) -> Result<&Path> {
    opts.lubm
        .as_deref()
        .context("--lubm requires a prepared workspace")
}
fn load_lubm(opts: &Run, server: &Server, life: bool, records: &mut Vec<Value>) -> Result<Value> {
    let dir = lubm(opts)?;
    let (pin, answers) = fixtures::verify_lubm(dir)?;
    if life {
        ensure!(pin["universities"] == 10, "lifecycle requires LUBM(10)");
    }
    let mut file = BufReader::new(File::open(dir.join("common.nt"))?);
    let mut bytes = 0;
    let (elapsed, mut row) = measure::measure(&server.pids, life, || {
        let mut elapsed = 0;
        loop {
            let mut block = vec![];
            for _ in 0..175000 {
                if file.read_until(b'\n', &mut block)? == 0 {
                    break;
                }
            }
            if block.is_empty() {
                break;
            }
            bytes += block.len();
            elapsed += server.conns[0].send(&Job::nq(block))?.stats["us"]
                .as_u64()
                .unwrap();
        }
        Ok(elapsed)
    })?;
    ensure!(bytes == pin["bytes"]);
    let raw = server.one(&Job::select("SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }"))?;
    ensure!(pin["triples"] == answer::count(&raw)?);
    row["name"] = json!("load");
    row["source"] = pin["sha256"].clone();
    row["http_us"] = elapsed.into();
    row["answers"] = json!([binding(&raw, false)?]);
    if life {
        row["id"] = 11.into();
    }
    records.push(row);
    Ok(answers)
}
fn count_pin(n: u64) -> Result<Value> {
    answer::bindings(
        &["n".into()],
        vec![vec![Some(format!(
            "\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>"
        ))]],
    )
}
struct Read {
    name: String,
    job: Job,
    pin: Value,
    full: bool,
    id: Option<u32>,
}
fn query(name: &str, text: impl Into<Bytes>, pin: Value) -> Read {
    Read {
        name: name.into(),
        job: Job::select(text),
        pin,
        full: false,
        id: None,
    }
}
fn load(opts: &Run, case: &str, server: &Server, records: &mut Vec<Value>) -> Result<Vec<Read>> {
    let life = opts.suite == Suite::Lifecycle;
    let mut reads = vec![];
    match case {
        "lubm" => {
            let pins = load_lubm(opts, server, life, records)?;
            for (i, (name, expected)) in pins.as_object().unwrap().iter().enumerate() {
                let mut r = query(
                    name,
                    fs::read(lubm(opts)?.join(format!("queries/{name}.rq")))?,
                    expected.clone(),
                );
                if life {
                    r.id = Some(i as u32 + 12);
                }
                reads.push(r);
            }
        }
        "agents" | "writes" => {
            let pins = lifecycle::pins("agents")?;
            if life {
                lifecycle::run_cases(server, lifecycle::agents(waves(opts)?), &pins, records)?;
                reads.push(query(
                    "restart-count",
                    COUNT,
                    pins[&102]["answers"][0].clone(),
                ));
                reads.push(query(
                    "restart-export",
                    ALL,
                    pins[&106]["answers"][0].clone(),
                ));
                reads[0].id = Some(102);
                reads[1].id = Some(106);
                reads[1].full = true;
                if opts.idle {
                    let start = Instant::now();
                    for sec in [1, 5, 15, 30] {
                        thread::sleep(Duration::from_secs(sec).saturating_sub(start.elapsed()));
                        let (_, mut r) = measure::measure(&server.pids, false, || Ok(()))?;
                        r["name"] = format!("idle-{sec}s").into();
                        records.push(r);
                    }
                }
            } else {
                let replay = waves(opts)?;
                let (_, mut row) = timed(server, &replay, false)?;
                if !row["io"].as_object().unwrap().is_empty() {
                    validate_versions(&row, 1)?;
                }
                row["name"] = json!("replay");
                records.push(row);
                if opts.scan {
                    reads.push(query(
                        "scan",
                        COUNT.replace("COUNT(*)", "COUNT(?s)"),
                        pins[&3]["answers"][0].clone(),
                    ));
                    return Ok(reads);
                }
                for (name, text, id) in [
                    ("full", ALL, 6),
                    ("count", COUNT, 2),
                    ("by_predicate", BY_P, 4),
                    ("type", TYPES, 5),
                ] {
                    let mut q = query(name, text, pins[&id]["answers"][0].clone());
                    q.full = id == 6;
                    reads.push(q);
                    if case == "writes" {
                        break;
                    }
                }
            }
        }
        "fanout" => {
            let mut rows = vec![];
            for i in 0..32 {
                server.one(&Job::update(format!(
                    "INSERT DATA {{ GRAPH <urn:g{i}> {{ <urn:s{i}> <urn:p> 1 }} }}"
                )))?;
                rows.push(vec![
                    Some(format!("<urn:g{i}>")),
                    Some(format!("<urn:s{i}>")),
                ]);
            }
            reads.push(query(
                "projection",
                "SELECT ?g ?s WHERE { GRAPH ?g { ?s <urn:p> ?o } }",
                answer::bindings(&["g".into(), "s".into()], rows)?,
            ));
        }
        "spill" => {
            use std::fmt::Write;
            for offset in [0, 120000] {
                let mut payload = String::new();
                for i in offset..offset + 130001 {
                    writeln!(payload, "<urn:s{i:06}> <urn:p> <urn:o> <urn:g> .")?;
                }
                server.one(&Job::nq(payload))?;
            }
            reads.push(query(
                "count",
                "SELECT (COUNT(*) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}}",
                count_pin(250001)?,
            ));
        }
        "smoke" => {
            server.one(&Job::nq("<urn:a> <urn:p> <urn:b> <urn:g> .\n"))?;
            server.one(&Job::update(
                "INSERT DATA { GRAPH <urn:g> { <urn:b> <urn:q> \"ok\"@en }}",
            ))?;
            reads.push(query(
                "join",
                "SELECT ?s ?v WHERE { GRAPH <urn:g> { ?s <urn:p> ?o . ?o <urn:q> ?v } }",
                answer::bindings(
                    &["s".into(), "v".into()],
                    vec![vec![Some("<urn:a>".into()), Some("\"ok\"@en".into())]],
                )?,
            ));
        }
        "updates" => {
            lifecycle::run_cases(
                server,
                lifecycle::updates(),
                &lifecycle::pins("updates")?,
                records,
            )?;
        }
        "uploads" => {
            let data = fixtures::scale(dkg(opts)?, "large")?;
            let body = std::str::from_utf8(&data)?;
            let mut jobs = vec![];
            for i in 0..8 {
                jobs.push(Job::update(body.replacen(
                    fixtures::GRAPH,
                    &format!("<urn:s3graph:benchmark:bulk{i:02}>"),
                    1,
                )));
            }
            let (_, mut row) = timed(server, &[jobs], true)?;
            row["name"] = json!("eight-uploads");
            row["id"] = 201.into();
            let mut answers = Vec::new();
            for i in 0..8 {
                let raw=server.one(&Job::select(format!("SELECT ?s ?p ?o WHERE {{ GRAPH <urn:s3graph:benchmark:bulk{i:02}> {{ ?s ?p ?o }} }}")))?;
                let (cols, rows) = answer::parse(&raw)?;
                let mut cols = cols;
                cols.insert(0, "g".into());
                let rows = rows
                    .into_iter()
                    .map(|mut r| {
                        r.insert(0, Some(fixtures::GRAPH.into()));
                        r
                    })
                    .collect();
                answers.push(answer::scale(
                    "full",
                    &cols,
                    rows,
                    &fixtures::scale_ref()?["pins"]["large"],
                )?);
            }
            row["answers"] = answers.into();
            records.push(row);
        }
        _ => {
            let body = fixtures::scale(dkg(opts)?, case)?;
            let pins = fixtures::scale_ref()?;
            let pin = &pins["pins"][case];
            let mut job = Job::update(body);
            if !life {
                job = job.key("write-1".into());
            }
            let (_, mut row) = timed(server, &[vec![job]], life)?;
            row["name"] = json!("insert");
            row["source"] = pin["request"].clone();
            if life {
                let pins = lifecycle::pins(case)?;
                let id = *pins.keys().next().unwrap();
                row["id"] = id.into();
                let raw = server.one(&Job::select(
                    "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }",
                ))?;
                let answer = binding(&raw, false)?;
                ensure!(pin["rows"] == answer::count(&raw)?);
                row["answers"] = json!([answer]);
                let mut r = query(
                    "export",
                    fixtures::scale_ref()?["queries"]["full"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                    pins[&(id + 1)]["answers"][0].clone(),
                );
                r.id = Some(id + 1);
                reads.push(r);
            } else {
                for k in ["full", "name", "group"] {
                    reads.push(query(
                        k,
                        pins["queries"][k].as_str().unwrap().to_owned(),
                        pin.clone(),
                    ));
                }
            }
            records.push(row);
        }
    }
    Ok(reads)
}

fn reads(
    opts: &Run,
    server: &Server,
    case: &str,
    items: &[Read],
    records: &mut Vec<Value>,
) -> Result<()> {
    let life = opts.suite == Suite::Lifecycle;
    let warm = match opts.suite {
        Suite::Writes | Suite::Lifecycle => 0,
        Suite::Scale | Suite::Spill => 1,
        _ => opts.warm,
    };
    for pass in 0..=warm {
        for q in items {
            let parallel = server.conns.len() > 1
                && !life
                && matches!(case, "agents" | "lubm" | "fanout" | "spill");
            if parallel && !matches!(q.name.as_str(), "count" | "scan" | "q08" | "projection") {
                continue;
            }
            let n = if parallel || q.id == Some(102) {
                server.conns.len()
            } else {
                1
            };
            if opts.trace {
                eprintln!("BEGIN {case} {pass} {}", q.name);
            }
            let (data, mut row) = timed(server, &[vec![q.job.clone(); n]], life)?;
            if (opts.scan || case == "spill") && server.pids[0].0 == "s3graph" {
                ensure!(row["io"]["indexed_counts"] == 0, "expected a scan");
            }
            if opts.trace {
                eprintln!("END {}", row["io"]["s3_gets"]);
            }
            ensure!(data.len() == n);
            let mut answers = vec![];
            for raw in data {
                let actual = if opts.suite == Suite::Scale {
                    let (cols, rows) = answer::parse(&raw)?;
                    answer::scale(&q.name, &cols, rows, &q.pin)?
                } else {
                    let a = binding(&raw, q.full)?;
                    answer::verify(&a, &q.pin).with_context(|| q.name.clone())?;
                    a
                };
                answers.push(actual);
            }
            row["answers"] = answers.into();
            row["name"] = q.name.clone().into();
            row["pass"] = pass.into();
            row["query"] = sha(&q.job.body).into();
            if let Some(id) = q.id {
                row["id"] = id.into();
            }
            records.push(row);
        }
    }
    Ok(())
}

struct Trial<'a> {
    opts: &'a Run,
    case: &'a str,
    engine: Engine,
    n: u8,
    group: u16,
    profile: &'a str,
    round: u32,
}
impl Trial<'_> {
    fn run(&self) -> Result<Value> {
        let Self {
            opts,
            case,
            engine,
            n,
            group,
            profile,
            round,
        } = *self;
        let db = Store::new(engine, opts.rustfs.as_deref())?;
        let mut records = vec![];
        let mut sizes = json!({});
        let start = |n, mode| Server::start(&db, opts, n, group, mode);
        if opts.suite == Suite::Race {
            race(opts, &db, &mut records)?;
        } else {
            let load_clients = if matches!(
                case,
                "agents" | "counter" | "writes" | "uploads" | "updates"
            ) {
                n
            } else {
                1
            };
            let start_mode = if case == "spill" && engine.sg() {
                "segment"
            } else {
                profile
            };
            let server = start(load_clients, start_mode)?;
            let mut queries = if case == "counter" {
                counter(opts, &server, &mut records)?;
                vec![]
            } else {
                load(opts, case, &server, &mut records)?
            };
            if opts.suite == Suite::Lifecycle && case != "agents" {
                reads(opts, &server, case, &queries, &mut records)?;
                if case == "lubm" {
                    queries.retain(|q| q.name == "q08");
                    queries[0].id = Some(119);
                } else {
                    queries.clear();
                }
            }
            server.close()?;
            sizes["closed"] = db.disk()?;
            if !queries.is_empty() {
                let n = if matches!(case, "writes" | "lubm")
                    && (case == "writes" || opts.suite == Suite::Lifecycle)
                {
                    1
                } else {
                    n
                };
                let reader = start(n, profile)?;
                reads(opts, &reader, case, &queries, &mut records)?;
                if engine.sg() {
                    let limit = flags(profile)?
                        .iter()
                        .find_map(|s| s.strip_prefix("--workspace-mib=")?.parse::<u64>().ok());
                    for row in records.iter().filter(|r| r["pass"].is_number()) {
                        if let Some(mib) = limit {
                            ensure!(
                                row["io"]["workspace_peak_bytes"]
                                    .as_u64()
                                    .context("workspace peak")?
                                    <= mib << 20
                            );
                        }
                        if case == "spill" {
                            let spilled = row["io"]["workspace_spill_rows"]
                                .as_u64()
                                .context("spill rows")?
                                > 0;
                            ensure!(
                                spilled == profile.starts_with("spill-"),
                                "unexpected spill behavior"
                            );
                        }
                    }
                }
                reader.close()?;
                sizes["reopened"] = db.disk()?;
                if engine == Engine::Rustfs {
                    ensure!(
                        sizes["closed"]["s3"] == sizes["reopened"]["s3"],
                        "read changed object inventory"
                    );
                }
                if opts.optimize && matches!(engine, Engine::Oxigraph | Engine::OxigraphSerial) {
                    let begin = Instant::now();
                    ensure!(
                        Command::new(bin("oxi-http")?)
                            .arg("--optimize")
                            .current_dir(db.dir.path())
                            .status()?
                            .success()
                    );
                    sizes["optimize_us"] = json!(begin.elapsed().as_micros());
                    let reader = start(n, profile)?;
                    let mut after = vec![];
                    reads(opts, &reader, case, &queries, &mut after)?;
                    reader.close()?;
                    sizes["optimized"] = db.disk()?;
                    sizes["after_optimize"] = after.into();
                }
            }
        }
        let cleanup = db.finish()?;
        if opts.trace {
            eprintln!("CLEAN {case}");
        }
        ensure!(!records.is_empty());
        Ok(
            json!({"schema":1,"engine":engine,"suite":opts.suite,"case":case,"clients":n,
            "round":round,"group":engine.sg().then_some(group),"profile":profile,
            "flags":if engine.sg(){opts.server_arg.clone()}else{vec![]},"records":records,"disk":sizes,"cleanup":cleanup}),
        )
    }
}
pub fn run(mut opts: Run) -> Result<()> {
    ensure!(
        !opts.scan || opts.suite == Suite::Agents,
        "--scan requires agents"
    );
    if opts.suite == Suite::Race {
        opts.groups = vec![4];
        opts.profiles = vec!["tree".into()];
    }
    if opts.suite == Suite::Spill {
        ensure!(
            opts.engines.iter().all(|e| e.sg()),
            "spill requires s3graph"
        );
        if opts.profiles == ["default"] {
            opts.profiles = ["compact", "spill-budget", "spill-both"]
                .map(String::from)
                .to_vec();
        }
        ensure!(
            opts.profiles
                .iter()
                .all(|s| matches!(s.as_str(), "compact" | "spill-budget" | "spill-both"))
        );
    }
    let cases = match opts.suite {
        Suite::Scale => opts.cases.clone(),
        Suite::Lifecycle => [
            "agents", "lubm", "base", "single", "split", "replicas", "large", "updates",
        ]
        .map(str::to_owned)
        .to_vec(),
        _ => vec![
            serde_json::to_value(opts.suite)?
                .as_str()
                .unwrap()
                .to_string(),
        ],
    };
    let mut file = create(&opts.output)?;
    let mut binaries = BTreeMap::new();
    for engine in &opts.engines {
        let path = match engine {
            Engine::Oxigraph | Engine::OxigraphSerial => bin("oxi-http")?,
            Engine::Blazegraph => fixtures::jar(opts.jar.as_deref())?,
            _ => opts.s3graph.clone().unwrap_or(bin("s3graph")?),
        };
        binaries.insert(format!("{engine:?}"), checksum(&path)?);
    }
    let mut invalid = false;
    for round in 1..=opts.rounds {
        for (i, case) in cases.iter().enumerate() {
            let clients = match opts.suite {
                Suite::Lifecycle | Suite::Updates | Suite::Uploads | Suite::Race => vec![8],
                _ => opts.clients.clone(),
            };
            let mut engines = opts.engines.clone();
            engines.rotate_left((i + round as usize - 1) % opts.engines.len());
            for engine in engines {
                for &n in &clients {
                    for &group in &opts.groups {
                        let mut profiles = opts.profiles.clone();
                        profiles.rotate_left((round as usize - 1) % opts.profiles.len());
                        for profile in &profiles {
                            ensure!(
                                engine.sg() || (profile == "default" && opts.groups.len() == 1),
                                "server profiles require s3graph"
                            );
                            eprintln!("round {round} {engine:?} {case} {profile} {n} client(s)");
                            let mut row = Trial {
                                opts: &opts,
                                case,
                                engine,
                                n,
                                group,
                                profile,
                                round,
                            }
                            .run()?;
                            row["binary_sha256"] = json!(binaries[&format!("{engine:?}")]);
                            invalid |= row["records"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|r| r["valid"] == false);
                            emit(&mut file, &row)?;
                        }
                    }
                }
            }
        }
    }
    ensure!(
        !invalid,
        "counter mismatch: evidence retained, invalid trials excluded from comparisons"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_cases_cover_both_archived_engines() -> Result<()> {
        let mut ids = std::collections::BTreeSet::new();
        for case in [
            "agents", "lubm", "base", "single", "split", "replicas", "large", "updates",
        ] {
            for (id, row) in lifecycle::pins(case)? {
                ensure!(ids.insert(id));
                ensure!(row["answers"].as_array().is_some_and(|v| !v.is_empty()));
            }
        }
        assert!(ids.into_iter().eq((1..=50).chain([102, 106, 119])));
        Ok(())
    }
    #[test]
    fn controls_pin_each_default() -> Result<()> {
        let args = flags("base")?;
        for expected in [
            "--indexed-counts=false",
            "--compact-seen=false",
            "--workspace-mib=0",
            "--decoded-cache-mib=0",
        ] {
            assert!(args.iter().any(|a| a == expected));
        }
        assert!(flags("spill-both")?.contains(&"--workspace-mib=32".to_owned()));
        assert_eq!(flags("cache-only-8")?, ["--decoded-cache-mib=8"]);
        assert!(flags("decoded-eight").is_err());
        Ok(())
    }
    #[test]
    fn receipts_have_no_gaps_or_duplicates() {
        let row = json!({"requests":[{"version":2},{"version":1}]});
        assert!(validate_versions(&row, 1).is_ok());
        assert!(validate_versions(&row, 2).is_err());
        let duplicated = json!({"requests":[{"version":2},{"version":2}]});
        assert!(validate_versions(&duplicated, 1).is_err());
    }
}
