//! Differential CI workloads against actual HTTP servers on disposable storage.
use crate::{
    http::{self, Job, Reply, Server},
    store::Store,
    *,
};
use cases::Trial;
mod cases;
mod report;
mod storage;

#[derive(Parser)]
pub struct Options {
    /// First executable, normally built from the PR's base.
    #[arg(long)]
    base: PathBuf,
    #[arg(long)]
    candidate: PathBuf,
    /// A new JSONL file, written incrementally.
    #[arg(long)]
    samples: PathBuf,
    #[arg(long, default_value="pr", value_parser=["pr","main","nightly","weekly"])]
    profile: String,
    /// Select exact case names or entire groups, for example insert,select/s.
    #[arg(long, value_delimiter = ',')]
    operation: Vec<String>,
    #[arg(long, default_value = "default")]
    strategy: String,
    #[arg(long,default_value="disk",value_parser=["disk","rustfs","minio"])]
    storage: String,
    /// A local RustFS or MinIO executable.
    #[arg(long)]
    s3_bin: Option<PathBuf>,
    #[arg(long,default_value_t=0,value_parser=clap::value_parser!(u32).range(0..=1000))]
    latency_ms: u32,
    #[arg(long,default_value_t=8,value_parser=clap::value_parser!(u8).range(1..=64))]
    clients: u8,
    /// Server processes for multi/* and concurrent/distributed.
    #[arg(long,default_value_t=2,value_parser=clap::value_parser!(u8).range(2..=8))]
    instances: u8,
    #[arg(long,default_value_t=40,value_parser=clap::value_parser!(u32).range(1..=10000))]
    operations: u32,
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u32).range(1..=128))]
    stream_mib: u32,
    #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u32).range(1..=51))]
    rounds: u32,
    /// Distribution for the layout workload only.
    #[arg(long, default_value="tiny", value_parser=["tiny","small","fragmented","medium","large","zipf","history"])]
    layout: String,
    /// Record performance warnings without relaxing any correctness check.
    #[arg(long)]
    observe: bool,
}
impl Options {
    fn size(&self) -> usize {
        match self.profile.as_str() {
            "pr" => 128,
            "main" => 1024,
            "nightly" => 4096,
            _ => 16384,
        }
    }
    fn flags(&self) -> Result<Vec<String>> {
        let flags = match self.strategy.as_str() {
            "default" => vec![],
            "serial" => vec!["--group-commit=1"],
            "independent" => vec!["--group-commit=0"],
            "no-optimizations" => vec!["--optimize=none"],
            "no-io-joins" => vec!["--optimize=partitions,aggregates,joins"],
            "singleflight" => vec!["--singleflight"],
            "no-reuse" => vec![
                "--rdf-cache-mib=0",
                "--catalog-cache-mib=0",
                "--dictionary-cache-mib=0",
                "--decoded-cache-mib=0",
                "--query-cache-mib=0",
            ],
            "no-write-cache" => vec![
                "--writer-cache=false",
                "--selective-updates=false",
                "--reuse-writer-head=false",
            ],
            "inline" | "packed" | "delta" | "graph-log" | "graph-writer" | "local-wal"
            | "async-wal" => {
                ensure!(
                    self.storage != "disk",
                    "remote strategy requires isolated S3"
                );
                match self.strategy.as_str() {
                    "inline" => vec!["--s3-head-log-kib=128"],
                    "packed" => vec!["--s3-head-log-kib=128", "--packed-head-checkpoint"],
                    "delta" => vec!["--s3-delta-objects"],
                    "graph-log" => vec!["--s3-graph-log"],
                    "graph-writer" => vec!["--s3-graph-writers"],
                    "local-wal" => vec!["--s3-wal=trial.redb", "--durability=local"],
                    _ => vec!["--s3-wal=trial.redb", "--durability=async"],
                }
            }
            s if s.starts_with("rdf-cache-") => {
                let mb = s[10..].parse::<u32>()?;
                ensure!([0, 16, 32, 64, 256].contains(&mb), "unsupported cache size");
                return Ok(vec![format!("--rdf-cache-mib={mb}")]);
            }
            s => bail!("unknown strategy {s}"),
        }
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
        Ok(flags)
    }
    fn selected(&self) -> Result<Vec<&'static str>> {
        let matches = |name: &str, key: &str| {
            name == key || name.split_once('/').is_some_and(|(group, _)| group == key)
        };
        for key in &self.operation {
            ensure!(
                cases::CASES.iter().any(|name| matches(name, key)),
                "unknown operation {key}"
            )
        }
        let names = cases::CASES
            .iter()
            .copied()
            .filter(|n| self.operation.is_empty() || self.operation.iter().any(|k| matches(n, k)))
            .collect::<Vec<_>>();
        if names.contains(&"multi/owners") {
            ensure!(
                self.operations.is_multiple_of(u32::from(self.clients)),
                "owner routing requires complete waves"
            );
        }
        if names.iter().any(|name| cases::distributed(name)) {
            ensure!(
                self.instances <= self.clients && self.operations >= u32::from(self.clients),
                "distributed requires operations >= clients >= instances"
            );
            ensure!(
                !self.strategy.ends_with("-wal") && self.strategy != "graph-log",
                "single-publisher mode cannot run distributed"
            );
        }
        Ok(names)
    }
}
fn trial_server(
    db: &Store,
    exe: &Path,
    location: &str,
    clients: u8,
    flags: &[String],
) -> Result<Server> {
    let mut cmd = Command::new(exe);
    cmd.args([
        "serve",
        location,
        "--bind",
        "127.0.0.1:0",
        "--query-timeout-ms=120000",
    ]);
    if db.server.is_some() {
        cmd.args(["--bucket", &db.vars["RFC226_BUCKET"]]);
    }
    if clients > 16 {
        cmd.arg(format!("--max-concurrent-requests={clients}"));
    }
    cmd.args(flags);
    let mut server = Server::spawn(db, clients, cmd)?;
    for c in &mut server.conns {
        c.timing = true;
    }
    Ok(server)
}

fn number(v: &Value, key: &str) -> Result<u64> {
    v[key].as_u64().with_context(|| format!("missing {key}"))
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Receipt {
    Numbered(u64),
    Delta(u64),
    Stream(u64),
}
fn receipt(reply: &Reply, remote: bool) -> Result<Receipt> {
    if let Some(v) = reply.stats["version"].as_u64() {
        return Ok(Receipt::Numbered(v));
    }
    ensure!(remote, "local response missing numbered bookmark");
    if let Some(id) = reply.stats["delta"].as_u64() {
        return Ok(Receipt::Delta(id));
    }
    Ok(Receipt::Stream(number(&reply.stats, "stream")?))
}

fn invoke(servers: &[Server], trial: &Trial) -> Result<(Vec<Reply>, u64)> {
    let conn = &servers[0].conns[0];
    if trial.jobs.len() == 1 {
        let r = conn.request(&trial.jobs[0], trial.route, trial.reject)?;
        let elapsed = number(&r.stats, "us")?;
        Ok((vec![r], elapsed))
    } else if trial.clients == 1 {
        let start = Instant::now();
        let replies = trial
            .jobs
            .iter()
            .map(|j| conn.send(j))
            .collect::<Result<Vec<_>>>()?;
        Ok((replies, start.elapsed().as_micros() as u64))
    } else {
        let conns = (0..trial.clients)
            .map(|i| &servers[i % servers.len()].conns[i / servers.len()])
            .collect::<Vec<_>>();
        // Equal-width waves give every instance a request. A fast writer
        // cannot consume all jobs while another is waiting for its first PUT.
        let waves = trial
            .jobs
            .chunks(trial.clients)
            .map(<[Job]>::to_vec)
            .collect::<Vec<_>>();
        let (replies, stats) = http::drive(&conns, &waves)?;
        Ok((replies, number(&stats, "elapsed_us")?))
    }
}

fn check_replies(
    trial: &Trial,
    replies: &[Reply],
    remote: bool,
    seed: Option<Receipt>,
) -> Result<()> {
    ensure!(trial.jobs.len() == replies.len());
    let mut versions = Vec::new();
    let mut deltas = std::collections::BTreeSet::new();
    for (job, r) in trial.jobs.iter().zip(replies) {
        if job.query() {
            trial
                .result
                .as_ref()
                .context("missing expected answer")?
                .verify(&r.data)?;
        } else if trial.reject {
            ensure!(r.stats["status"] == 409)
        } else if job.replay {
            ensure!(Some(receipt(r, remote)?) == seed, "retry changed receipt")
        } else {
            match receipt(r, remote)? {
                Receipt::Numbered(v) => versions.push(v),
                Receipt::Delta(id) => ensure!(deltas.insert(id), "duplicate delta ID"),
                Receipt::Stream(_) => {} // Stream ordinals are scoped by graph.
            }
        }
    }
    versions.sort_unstable();
    for (i, v) in versions.iter().enumerate() {
        ensure!(
            *v == (trial.seed.len() + i + 1) as u64,
            "unexpected published version {v}"
        );
    }
    Ok(())
}
fn measure_trial(ctx: &storage::TrialStore, name: &str, t: &Trial) -> Result<Vec<report::Point>> {
    let db = &ctx.store;
    let open = |n| trial_server(db, &ctx.exe, &ctx.location, n, &ctx.flags);
    if let Some(layout) = t.layout {
        let server = open(1)?;
        layout.load(&server, db.server.is_some())?;
        server.close()?;
    }
    let remote = db.server.is_some();
    let mut seed = None;
    if !t.seed.is_empty() {
        let init = open(1)?;
        for (i, job) in t.seed.iter().enumerate() {
            let r = receipt(&init.conns[0].send(job)?, remote)?;
            if i == 0 {
                seed = Some(r);
            }
            match r {
                Receipt::Numbered(v) => ensure!(v == i as u64 + 1, "seed version"),
                _ if name.starts_with("maintenance/") => {
                    // Historical cases need eight durable numbered points.
                    // Keep their creation in setup on both protocols.
                    ensure!(
                        init.conns[0].checkpoint()? == i as u64 + 1,
                        "seed checkpoint"
                    );
                }
                _ => {}
            }
        }
        init.close()?;
    }
    let mut points = vec![];
    if let Some(args) = &t.maintenance {
        let mut cmd = Command::new(&ctx.exe);
        cmd.current_dir(db.workdir()).args(["tx", &ctx.location]);
        if db.server.is_some() {
            cmd.args(["--bucket", &db.vars["RFC226_BUCKET"]]);
        }
        db.env(&mut cmd);
        let wire = ctx.start_io()?;
        let start = Instant::now();
        let output = cmd.args(args).output()?;
        let us = start.elapsed().as_micros() as u64;
        ensure!(
            output.status.success(),
            "maintenance: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed: Value = serde_json::from_slice(&output.stdout)?;
        if name == "maintenance/gc" {
            ensure!(
                parsed["oldest"] == 8 && number(&parsed, "deleted")? > 0,
                "GC retained obsolete versions"
            );
        } else {
            ensure!(
                parsed["version"] == 9 && parsed["replayed"] == false,
                "compaction did not publish"
            );
        }
        points.push(report::Point::cli(us, ctx.end_io(wire)?));
    } else {
        let n = if cases::distributed(name) {
            ctx.instances
        } else {
            1
        };
        let servers = (0..n)
            .map(|_| open(t.clients.div_ceil(n) as u8))
            .collect::<Result<Vec<_>>>()?;
        let mut pids = vec![];
        for (i, s) in servers.iter().enumerate() {
            pids.push((
                [
                    "s3graph", "server2", "server3", "server4", "server5", "server6", "server7",
                    "server8",
                ][i],
                s.pids[0].1,
            ));
        }
        if let Some(remote) = &db.server {
            pids.push((ctx.backend, remote.0.id()));
        }
        for phase in if t.jobs.iter().all(Job::query) {
            &["first", "repeat"][..]
        } else {
            &["write"][..]
        } {
            let before = servers
                .iter()
                .map(|s| s.conns[0].counters())
                .collect::<Result<Vec<_>>>()?;
            let wire = ctx.start_io()?;
            let ((replies, us), stats) = measure::measure(&pids, false, || invoke(&servers, t))?;
            let wal = ctx.flags.iter().any(|s| s.starts_with("--s3-wal="));
            let flush = if wal && *phase == "write" {
                let start = Instant::now();
                servers[0].conns[0].flush_wal()?;
                Some(start.elapsed().as_micros() as u64)
            } else {
                None
            };
            let net = ctx.end_io(wire)?;
            let mut counts = BTreeMap::<String, u64>::new();
            for (s, b) in servers.iter().zip(before) {
                for (k, v) in s.conns[0].delta(&b)?.as_object().context("counters")? {
                    *counts.entry(k.clone()).or_default() +=
                        v.as_u64().context("non-numeric metric")?;
                }
            }
            check_replies(t, &replies, remote, seed)?;
            let mut point = report::Point::sample(phase, us, &replies, stats, counts, net)?;
            point.wal_flush_us = flush;
            points.push(point);
        }
        for s in servers {
            s.close()?;
        }
    }
    if !t.checks.is_empty() {
        let reader = trial_server(db, &ctx.exe, &ctx.location, 1, &[])?;
        for q in &t.checks {
            q.verify(&reader.one(&q.job)?)?;
        }
        reader.close()?;
    }
    let disk = db.disk()?;
    for point in &mut points {
        point.disk = disk.clone();
    }
    Ok(points)
}
pub fn rustfs_suites(args: &[std::ffi::OsString]) -> Result<Vec<Options>> {
    let mut runs: Vec<Options> = vec![];
    for group in args.split(|arg| arg == "--") {
        let opts = Options::try_parse_from(
            std::iter::once(std::ffi::OsStr::new("rustfs-job"))
                .chain(group.iter().map(|s| s.as_os_str())),
        )?;
        ensure!(
            opts.storage == "rustfs",
            "rustfs-job requires --storage rustfs"
        );
        let binary = opts.s3_bin.as_ref().context("missing --s3-bin")?;
        if let Some(first) = runs.first() {
            ensure!(
                first.s3_bin.as_ref() == Some(binary),
                "RustFS executable changed within a job"
            );
        }
        runs.push(opts);
    }
    Ok(runs)
}

pub fn run(runs: Vec<Options>, shared: bool) -> Result<()> {
    let start = Instant::now();
    let mut session = storage::Session::new(shared);
    for opts in runs {
        run_suite(opts, &mut session)?;
    }
    let (starts, cleaned) = (session.starts, session.cleaned);
    session.finish()?;
    if starts > 0 {
        let msg = format!(
            "Started {starts} storage process(es) and cleaned {cleaned} trial bucket(s). Total time including setup and teardown was {:.2} s.",
            start.elapsed().as_secs_f64()
        );
        eprintln!("{msg}");
        if let Some(path) = env::var_os("GITHUB_STEP_SUMMARY") {
            writeln!(
                File::options().create(true).append(true).open(path)?,
                "\n{msg}"
            )?;
        }
    }
    Ok(())
}
fn run_suite(opts: Options, session: &mut storage::Session) -> Result<()> {
    ensure!(
        opts.rounds % 2 == 1 && (opts.observe || opts.rounds >= 5),
        "use an odd number of pairs (at least five for gating)"
    );
    let names = opts.selected()?;
    let flags = opts.flags()?;
    let binaries = [opts.base.canonicalize()?, opts.candidate.canonicalize()?];
    let mut file = create(&opts.samples)?;
    let lifetime = if session.shared { "job" } else { "trial" };
    let mut summary = report::Summary::new(&opts, lifetime);
    emit(
        &mut file,
        &json!({"schema":1,"storage_lifetime":lifetime,"profile":opts.profile,"strategy":opts.strategy,
        "layout":opts.layout,"storage":opts.storage,"latency_ms":opts.latency_ms,"cases":names,"clients":opts.clients,
        "instances":opts.instances,"rounds":opts.rounds,"operations":opts.operations,"stream_mib":opts.stream_mib,
        "base_sha256":checksum(&binaries[0])?,"candidate_sha256":checksum(&binaries[1])?,"flags":flags}),
    )?;
    let mut samples = BTreeMap::new();
    for round in 0..opts.rounds {
        for &name in &names {
            for side in [round as usize % 2, 1 - round as usize % 2] {
                let t = cases::build(name, &opts)?;
                let ctx = storage::TrialStore::create(&opts, &binaries[side], &flags, session)?;
                let result = measure_trial(&ctx, name, &t)
                    .with_context(|| format!("{name}, round {}, side {side}", round + 1));
                let cleanup = ctx.finish(session);
                let values = match (result, cleanup) {
                    (Err(err), Err(cleanup)) => {
                        return Err(err.context(format!("cleanup also failed: {cleanup:#}")));
                    }
                    (result, cleanup) => {
                        cleanup?;
                        result?
                    }
                };
                for value in values {
                    let key = (name, value.phase);
                    emit(
                        &mut file,
                        &json!({"case":name,"phase":value.phase,"round":round+1,"side":(["base","candidate"][side]),"sample":value}),
                    )?;
                    let pair = samples.entry(key).or_insert_with(|| [vec![], vec![]]);
                    pair[side].push(value);
                }
                eprintln!("{} {} {name} ok", round + 1, ["base", "candidate"][side]);
            }
        }
    }
    for ((name, phase), both) in samples {
        summary.compare(name, phase, &both)?;
    }
    summary.finish(&opts)
}

#[cfg(test)]
mod job_tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn require_numbered_local_bookmarks_and_distinguish_remote_receipts() {
        let reply = |stats| Reply {
            data: Default::default(),
            stats,
        };
        let numbered = reply(serde_json::json!({"version": 1}));
        let delta = reply(serde_json::json!({"delta": (1_u64 << 63) + 5}));
        let stream = reply(serde_json::json!({"stream": 1}));
        for remote in [false, true] {
            assert_eq!(receipt(&numbered, remote).unwrap(), Receipt::Numbered(1));
            assert!(receipt(&reply(serde_json::json!({})), remote).is_err());
        }
        assert!(receipt(&delta, false).is_err());
        assert!(receipt(&stream, false).is_err());
        assert_eq!(
            receipt(&delta, true).unwrap(),
            Receipt::Delta((1_u64 << 63) + 5)
        );
        assert_eq!(receipt(&stream, true).unwrap(), Receipt::Stream(1));
    }

    fn group(storage: &str, executable: &str, operation: &str) -> Vec<OsString> {
        [
            "--storage",
            storage,
            "--s3-bin",
            executable,
            "--operation",
            operation,
            "--base",
            "server A",
            "--candidate",
            "server B",
            "--samples",
            operation,
        ]
        .into_iter()
        .map(OsString::from)
        .collect()
    }

    #[test]
    fn shared_job_preserves_per_suite_options() -> Result<()> {
        let mut args = group("rustfs", "local rustfs", "insert");
        args.extend(["--latency-ms".into(), "25".into(), "--".into()]);
        args.extend(group("rustfs", "local rustfs", "join"));
        let runs = rustfs_suites(&args)?;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].latency_ms, 25);
        assert_eq!(runs[1].latency_ms, 0);
        assert_eq!(runs[1].base, Path::new("server A"));
        assert_eq!(runs[1].operation, ["join"]);
        assert_eq!(runs[0].samples, Path::new("insert"));
        Ok(())
    }

    #[test]
    fn shared_job_rejects_backend_and_executable_changes() {
        for (storage, binary) in [("minio", "rustfs"), ("disk", "rustfs"), ("rustfs", "other")] {
            let mut args = group("rustfs", "rustfs", "insert");
            args.push("--".into());
            args.extend(group(storage, binary, "select"));
            assert!(rustfs_suites(&args).is_err());
        }
    }
}
