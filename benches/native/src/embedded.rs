use crate::store::Store;
use crate::*;
use std::io::Seek;

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Planner,
    Overlap,
    Choices,
    Dkg,
    Insert,
    Scale,
    Read,
    Chunks,
}
#[derive(Args, Clone)]
pub struct Matrix {
    #[arg(value_enum)]
    mode: Mode,
    /// Prepared worker directory. Every write uses a disposable copy.
    dir: PathBuf,
    output: PathBuf,
    #[arg(long, value_delimiter = ',')]
    arms: Vec<String>,
    #[arg(long, value_delimiter = ',', default_value = "pair,session")]
    series: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    queries: Vec<String>,
    #[arg(long,default_value="1",value_parser=clap::value_parser!(u32).range(1..))]
    trials: u32,
    #[arg(long, default_value = "256")]
    rss_mib: u64,
    #[arg(long, default_value = "120")]
    timeout: u64,
    #[arg(long)]
    jar: Option<PathBuf>,
    #[arg(long)]
    rustfs: Option<PathBuf>,
    /// Stage a planner fixture on the configured HTTPS loopback MinIO.
    #[arg(long, conflicts_with = "rustfs")]
    minio: bool,
    /// Use the remote cost model without any network traffic.
    #[arg(long, conflicts_with_all = ["minio","rustfs"])]
    simulate: bool,
    /// Pair a preloaded MinIO update with samples from its local process.
    #[arg(long)]
    server_pid: Option<u32>,
    #[arg(long)]
    dkg: Option<PathBuf>,
    #[arg(long)]
    worker: Option<PathBuf>,
    /// Alternate s3graph CLI for building the read fixture.
    #[arg(long)]
    writer: Option<PathBuf>,
    #[arg(long)]
    paired: bool,
    /// Additional label=executable pairs, interleaved in declaration order.
    #[arg(long)]
    variant: Vec<String>,
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "base,single,split,replicas,large"
    )]
    cases: Vec<String>,
    #[arg(long, value_delimiter = ',', default_value = "both")]
    reuse: Vec<String>,
}
struct Output {
    samples: Vec<Value>,
    peak: u64,
    cpu_us: u64,
}
impl Output {
    fn row(&self) -> Value {
        json!({"samples":self.samples,"rss":self.peak,"cpu_us":self.cpu_us})
    }
}
impl Matrix {
    fn collect(&self, cmd: &mut Command) -> Result<Output> {
        self.collect_paired(cmd, None)
    }
    fn collect_paired(&self, cmd: &mut Command, server: Option<u32>) -> Result<Output> {
        // Avoid a full stdout pipe distorting worker timing. No RDF output is published.
        let mut stdout = tempfile::tempfile()?;
        // read-stage creates a second process. Its own high-water mark includes
        // staging. Preserve the actual reader's RSS reported on stderr.
        let read_stage = cmd.get_args().next().is_some_and(|s| s == "read-stage");
        let mut errors = tempfile::tempfile()?;
        if read_stage {
            cmd.stderr(errors.try_clone()?);
        }
        let child = cmd
            .stdin(Stdio::null())
            .stdout(stdout.try_clone()?)
            .spawn()?;
        let begin = Instant::now();
        let mut peak = 0;
        let mut status = 0;
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        let mut limit = None;
        let mut pairs = measure::Pairs::default();
        let mut child = child;
        loop {
            // SAFETY: wait4 only observes this unreaped child. A positive return fills usage.
            let pid = unsafe {
                libc::wait4(
                    child.id() as _,
                    &mut status,
                    libc::WNOHANG,
                    usage.as_mut_ptr(),
                )
            };
            if pid > 0 {
                break;
            }
            if pid < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
            if let Ok(size) = measure::rss(child.id()) {
                peak = peak.max(size);
            }
            if let Some(pid) = server {
                pairs.push(child.id(), pid);
            }
            if limit.is_none() {
                if self.rss_mib > 0 && peak > self.rss_mib << 20 {
                    limit = Some("worker RSS limit");
                }
                if begin.elapsed().as_secs() >= self.timeout {
                    limit = Some("worker timeout");
                }
                if limit.is_some() {
                    let _ = child.kill();
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        // SAFETY: the loop exits only after wait4 reaps our child.
        let usage = unsafe { usage.assume_init() };
        peak = peak.max(usage.ru_maxrss as u64 * if cfg!(target_os = "macos") { 1 } else { 1024 });
        if read_stage && status == 0 {
            errors.rewind()?;
            let mut text = String::new();
            errors.read_to_string(&mut text)?;
            peak = text
                .lines()
                .find_map(|line| line.strip_prefix("worker maxrss "))
                .context("missing reader peak")?
                .parse()?;
        }
        if let Some(reason) = limit {
            bail!("{reason}, peak {peak} bytes");
        }
        ensure!(
            self.rss_mib == 0 || peak <= self.rss_mib << 20,
            "worker RSS limit, peak {peak} bytes"
        );
        ensure!(
            status == 0,
            "worker failed with status {status}, peak {peak} bytes"
        );
        stdout.rewind()?;
        let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
        let mut samples: Vec<Value> = if self.mode == Mode::Choices {
            vec![]
        } else {
            BufReader::new(stdout)
                .lines()
                .map(|s| Ok(serde_json::from_str(&s?)?))
                .collect::<Result<_>>()?
        };
        if server.is_some() {
            ensure!(samples.len() == 1);
            samples[0]["paired"] = pairs.window(&samples[0])?;
        }
        Ok(Output {
            samples,
            peak,
            cpu_us: us(usage.ru_utime) + us(usage.ru_stime),
        })
    }
    fn engine(&self, name: &str, dir: &Path, insert: bool) -> Result<Command> {
        let mut cmd = match name {
            "blazegraph" => {
                let mut cmd = Command::new("java");
                let heap = if self.rss_mib >= 1024 {
                    704
                } else if self.mode == Mode::Scale {
                    144
                } else {
                    96
                };
                let direct = if heap == 704 { 96 } else { 40 };
                cmd.args([
                    "-Xms12m",
                    "-Xss512k",
                    "-XX:+UseSerialGC",
                    "-XX:ActiveProcessorCount=2",
                ])
                .arg(format!("-Xmx{heap}m"))
                .arg(format!("-XX:MaxDirectMemorySize={direct}m"))
                .arg(format!("-Dbenchmark.insert={insert}"))
                .arg(format!("-Dbenchmark.quads={}", self.mode != Mode::Planner))
                .arg(format!(
                    "-Dlog4j.configuration=file:{}",
                    repo().join("benches/lubm/log4j.properties").display()
                ))
                .arg("-cp")
                .arg(env::join_paths([
                    self.dir.clone(),
                    fixtures::jar(self.jar.as_deref())?,
                ])?)
                .arg("BlazeLubm");
                cmd
            }
            "oxigraph" => {
                let mut cmd = Command::new(bin("oxi-lubm")?);
                if insert {
                    cmd.arg("--insert");
                }
                cmd
            }
            _ => Command::new(match &self.worker {
                Some(p) => p.canonicalize()?,
                None => bin(if self.mode == Mode::Planner {
                    "sg-lubm"
                } else {
                    "dkg_get"
                })?,
            }),
        };
        cmd.current_dir(dir);
        Ok(cmd)
    }
    fn planner(&self, out: &mut File) -> Result<()> {
        let (pin, oracle) = fixtures::verify_lubm(&self.dir)?;
        let snapshot = self.dir.join("snapshot");
        ensure!(
            json_file(&snapshot.join("pin.json"))?["sha256"]
                == checksum(&snapshot.join("catalog.z"))?
        );
        let mut order: Vec<_> = oracle.as_object().unwrap().keys().cloned().collect();
        if !self.queries.is_empty() {
            order = self.queries.clone();
        }
        ensure!(
            order.iter().all(|q| oracle.get(q).is_some()),
            "unknown query"
        );
        let remote = if let Some(path) = &self.rustfs {
            let db = Store::new(Engine::Rustfs, Some(path))?;
            let mut cmd = Command::new(env::current_exe()?);
            db.env(&mut cmd);
            ensure!(
                cmd.current_dir(db.dir.path())
                    .arg("bucket")
                    .arg(format!("stage={}", snapshot.display()))
                    .status()?
                    .success()
            );
            Some(db)
        } else {
            None
        };
        let mut arms = self.arms.clone();
        let mut minio = self
            .minio
            .then(|| store::Staged::new(&snapshot))
            .transpose()?;
        let storage = if self.minio {
            "minio"
        } else if remote.is_some() {
            "rustfs"
        } else if self.simulate {
            "simulated"
        } else {
            "disk"
        };
        let mut variants = BTreeMap::new();
        for pair in &self.variant {
            let (key, binary) = pair.split_once('=').context("expected label=binary")?;
            ensure!(!arms.iter().any(|a| a == key));
            variants.insert(key, Path::new(binary).canonicalize()?);
            arms.push(key.to_owned());
        }
        let mut commands = vec![];
        for arm in &arms {
            let mut cmd = self.engine(arm, &self.dir, false)?;
            if let Some(p) = variants.get(arm.as_str()) {
                cmd = Command::new(p);
                cmd.current_dir(&self.dir).args(["--planner", "hypergraph"]);
            } else {
                match arm.as_str() {
                    "default" | "oxigraph" | "blazegraph" => {}
                    "lateral" => {
                        cmd.arg("--static");
                    }
                    "hash" => {
                        cmd = Command::new(self.dir.join("hash-lubm"));
                        cmd.current_dir(&self.dir).args(["--planner", "legacy"]);
                    }
                    "s3graph" => {
                        cmd.args(["--planner", "legacy"]);
                    }
                    "linear" | "bushy" | "reverse" => {
                        ensure!(order == ["q09"]);
                        cmd.args(["--manual-q9", arm]);
                    }
                    name => {
                        cmd.args(["--planner", name]);
                    }
                }
            }
            if let Some(db) = &remote {
                ensure!(!matches!(arm.as_str(), "oxigraph" | "blazegraph"));
                db.env(&mut cmd);
                cmd.arg("--s3");
            }
            if self.minio || self.simulate {
                ensure!(!matches!(arm.as_str(), "oxigraph" | "blazegraph"));
                cmd.arg(if self.minio { "--s3" } else { "--s3-cost" });
            }
            commands.push(cmd);
        }
        let mut binaries = BTreeMap::new();
        for (name, cmd) in arms.iter().zip(&commands) {
            let hash = if name == "blazegraph" {
                checksum(&fixtures::jar(self.jar.as_deref())?)?
            } else {
                checksum(Path::new(cmd.get_program()))?
            };
            ensure!(binaries.insert(name, hash).is_none(), "duplicate arm");
        }
        let mut objects = BTreeMap::new();
        for entry in fs::read_dir(&snapshot)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "bin") {
                objects.insert(
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    checksum(&path)?,
                );
            }
        }
        let layout = json_file(&snapshot.join("pin.json"))?;
        let manifest = self.output.with_added_extension("manifest.json");
        serde_json::to_writer_pretty(
            create(&manifest)?,
            &json!({
                "platform":env::consts::OS,"arch":env::consts::ARCH,"inputs":pin,"pin":layout,
                "objects":objects,"oracle":checksum(&self.dir.join("answers.json"))?,
                "trials":self.trials,"queries":order,"series":self.series,"storage":storage,
                "binary_sha256":binaries,"rss_mib":self.rss_mib,"timeout_seconds":self.timeout
            }),
        )?;
        for trial in 1..=self.trials {
            for kind in &self.series {
                let groups = match kind.as_str() {
                    "pair" | "stream" => order.iter().map(|q| vec![q.clone()]).collect::<Vec<_>>(),
                    "session" => vec![order.clone()],
                    "without9" => vec![order.iter().filter(|x| *x != "q09").cloned().collect()],
                    _ => bail!("unknown query series {kind}"),
                };
                for (i, ids) in groups.iter().enumerate() {
                    ensure!(!ids.is_empty());
                    for j in 0..arms.len() {
                        let index = (trial as usize - 1 + i + j) % arms.len();
                        let name = &arms[index];
                        let base = &commands[index];
                        let mut cmd = Command::new(base.get_program());
                        cmd.args(base.get_args()).current_dir(&self.dir);
                        if let Some(db) = &remote {
                            db.env(&mut cmd);
                        }
                        if let Some(db) = &minio {
                            cmd.env("HG_PREFIX", &db.prefix);
                        }
                        if kind == "stream" && !matches!(name.as_str(), "blazegraph" | "oxigraph") {
                            cmd.arg("--stream");
                        }
                        let names: Vec<_> = ids.iter().chain(ids).collect();
                        for q in &names {
                            cmd.arg(format!("queries/{q}.rq"));
                        }
                        let result = self.collect(&mut cmd)?;
                        ensure!(result.samples.len() == names.len() + 1);
                        let mut runs = vec![];
                        for (q, sample) in names.iter().zip(&result.samples[1..]) {
                            let (ns, cols, rows, io) = decode(sample, name)?;
                            let answer = answer::bindings(&cols, rows)?;
                            answer::verify(&answer, &oracle[*q])?;
                            if matches!(name.as_str(), "linear" | "bushy" | "reverse") {
                                ensure!(io["calls"] == 6);
                            }
                            runs.push(json!({"query":q,"query_ms":ns as f64/1e6,"rows":answer["rows"],"sha256":answer["sha256"],"io":io,"verified":true}));
                        }
                        emit(
                            out,
                            &json!({"engine":name,"series":kind,"trial":trial,"order":names,"runs":runs,"input":pin["sha256"],"storage":storage,
                            "layout":layout["sha256"],"binary_sha256":binaries[name],
                            "open_ms":result.samples[0].as_f64().context("opening time")?/1e6,"peak_bytes":result.peak,"cpu_us":result.cpu_us,"status":0}),
                        )?;
                    }
                }
            }
            let n = order.len();
            order.rotate_left(3 % n);
        }
        if let Some(db) = remote {
            db.finish()?;
        }
        if let Some(db) = &mut minio {
            db.finish()?;
        }
        Ok(())
    }
}
fn decode(item: &Value, engine: &str) -> Result<(u64, Vec<String>, answer::Rows, Value)> {
    let (ns, cols, mut rows, io): (u64, Vec<String>, answer::Rows, Value) =
        serde_json::from_value(item.clone())?;
    if engine == "blazegraph" {
        for term in rows.iter_mut().flatten().flatten() {
            if term.contains('\\') || term.ends_with("^^<http://www.w3.org/2001/XMLSchema#string>")
            {
                let row = format!("<urn:s> <urn:p> {term} .\n");
                let quad = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples)
                    .for_reader(row.as_bytes())
                    .next()
                    .context("term")??;
                *term = quad.object.to_string();
            }
        }
    }
    Ok((ns, cols, rows, io))
}
pub fn run(mut args: Matrix) -> Result<()> {
    args.dir = args.dir.canonicalize()?;
    ensure!(
        args.writer.is_none() || args.mode == Mode::Read,
        "--writer requires read"
    );
    ensure!(
        args.mode == Mode::Planner || (!args.minio && !args.simulate),
        "--minio and --simulate only apply to planner"
    );
    ensure!(
        args.server_pid.is_none() || (args.mode == Mode::Chunks && args.arms == ["minio"]),
        "--server-pid requires chunks --arms minio"
    );
    ensure!(
        !args.paired || args.mode == Mode::Overlap,
        "--paired requires overlap"
    );
    ensure!(args.variant.is_empty() || !matches!(args.mode, Mode::Choices | Mode::Overlap));
    let mut out = create(&args.output)?;
    if args.arms.is_empty() {
        args.arms = match args.mode {
            Mode::Planner => vec!["default", "hypergraph"],
            Mode::Overlap => vec!["segment", "exact", "indexed"],
            Mode::Dkg => vec![
                "loose-text",
                "packed-text",
                "loose-prepared",
                "packed-prepared",
                "packed-split",
            ],
            _ => vec!["disk"],
        }
        .into_iter()
        .map(String::from)
        .collect();
    }
    match args.mode {
        Mode::Planner => args.planner(&mut out),
        Mode::Overlap => args.overlap(&mut out),
        Mode::Choices => args.choices(&mut out),
        _ => args.dkg(&mut out),
    }
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    ensure!(
        !src.symlink_metadata()?.is_symlink(),
        "expected disposable fixture without symlinks"
    );
    if src.is_dir() {
        fs::create_dir(dst)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_tree(&item.path(), &dst.join(item.file_name()))?;
        }
    } else {
        ensure!(src.is_file());
        fs::copy(src, dst)?;
    }
    Ok(())
}
impl Matrix {
    fn choices(&self, out: &mut File) -> Result<()> {
        let (_, oracle) = fixtures::verify_lubm(&self.dir)?;
        let tmp = TempDir::new()?;
        for name in ["snapshot", "queries", "answers.json", "input.json"] {
            std::os::unix::fs::symlink(self.dir.join(name), tmp.path().join(name))?;
        }
        let exe = self
            .worker
            .as_ref()
            .context("--worker requires the Rust lib test binary")?
            .canonicalize()?;
        let mut cmd = Command::new(exe);
        cmd.env("S3GRAPH_LUBM", tmp.path()).args([
            "--exact",
            "--ignored",
            "adaptive::choices::compare_operators",
            "--nocapture",
        ]);
        let result = self.collect(&mut cmd)?;
        let mut plans: BTreeMap<(String, String), BTreeMap<u64, u64>> = BTreeMap::new();
        for line in BufReader::new(File::open(tmp.path().join("choices.jsonl"))?).lines() {
            let v: Value = serde_json::from_str(&line?)?;
            let q = v["query"].as_str().context("query")?;
            ensure!(v["sha256"] == oracle[q]["sha256"]);
            let plan = if v["auto"] == true {
                "auto"
            } else {
                v["plan"].as_str().context("plan")?
            };
            ensure!(
                plans
                    .entry((q.into(), plan.into()))
                    .or_default()
                    .insert(
                        v["trial"].as_u64().context("trial")?,
                        v["ns"].as_u64().context("ns")?
                    )
                    .is_none()
            );
            emit(out, &v)?;
        }
        for q in oracle.as_object().unwrap().keys() {
            ensure!(plans.contains_key(&(q.clone(), "auto".into())));
        }
        for ((q, plan), values) in plans {
            ensure!(values.keys().copied().eq(0..6));
            let mut warm = values.values().skip(1).copied().collect::<Vec<_>>();
            warm.sort_unstable();
            emit(
                out,
                &json!({"query":q,"plan":plan,"median_ns":warm[2],"rss":result.peak}),
            )?;
        }
        Ok(())
    }
    fn overlap(&self, out: &mut File) -> Result<()> {
        ensure!(
            self.arms
                .iter()
                .all(|arm| matches!(arm.as_str(), "segment" | "indexed" | "exact")),
            "expected segment, indexed or exact"
        );
        let exe = if let Some(p) = &self.worker {
            p.canonicalize()?
        } else {
            bin("examples")?.join("overlap")
        };
        let inputs = self.dir.join("inputs");
        let root = TempDir::new()?;
        let run =
            |db: Option<&Store>, action: &str, path: &Path, args: &[&Path]| -> Result<Output> {
                let mut cmd = Command::new(&exe);
                cmd.current_dir(root.path())
                    .env("GRAPH_IRI", "did:dkg:context-graph:agents");
                if let Some(db) = db {
                    db.env(&mut cmd);
                    cmd.arg(format!("rustfs-{action}")).arg(&db.nonce);
                } else {
                    cmd.arg(action).arg(path);
                }
                self.collect(cmd.args(args))
            };
        let verify =
            |db: Option<&Store>, path: &Path, reference: Option<&Value>| -> Result<Value> {
                let view = run(db, "verify", path, &[])?.samples.remove(0);
                if let Some(r) = reference {
                    answer::verify(&view, r)?;
                }
                Ok(view)
            };
        let base = root.path().join("base");
        copy_tree(&self.dir.join("orig"), &base)?;
        let expected = verify(None, &base, None)?;
        let compact = |path: &Path, before: &Value| -> Result<Value> {
            let cost = run(None, "compact", path, &[])?;
            let after = verify(None, path, Some(before))?;
            ensure!(after["physical"] == before["rows"]);
            let old = run(
                None,
                "verify",
                path,
                &[Path::new(&before["version"].to_string())],
            )?;
            answer::verify(&old.samples[0], before)?;
            ensure!(
                path.starts_with(root.path())
                    && Command::new(bin("s3graph")?)
                        .arg("tx")
                        .arg(path)
                        .args(["gc", "--keep", "1"])
                        .stdout(Stdio::null())
                        .status()?
                        .success()
            );
            let current = verify(None, path, Some(before))?;
            Ok(json!({"before":before,"after":after,"retained_one":current,"cost":cost.row()}))
        };
        let cases = root.path().join("cases");
        if !self.paired && self.rustfs.is_none() {
            let item = compact(&base, &expected)?;
            emit(out, &json!({"phase":"compact-original","details":item}))?;
            if self.arms.iter().any(|a| a == "indexed") {
                run(None, "index", &base, &[])?;
            }
            run(None, "probes", &base, &[&cases])?;
        }
        let mut arms = self.arms.clone();
        let mut probe_ref = None;
        for trial in 1..=self.trials {
            if self.paired {
                ensure!(self.rustfs.is_none());
                let paths = arms
                    .iter()
                    .map(|m| root.path().join(format!("{trial}-{m}")))
                    .collect::<Vec<_>>();
                let methods = arms.join(",");
                let mut args = vec![inputs.as_path(), Path::new(&methods)];
                args.extend(paths.iter().skip(1).map(|p| p.as_path()));
                let result = run(None, "replay", &paths[0], &args)?;
                for path in &paths {
                    verify(None, path, Some(&expected))?;
                }
                emit(
                    out,
                    &json!({"phase":"paired","trial":trial,"order":arms,"result":result.row(),"after":expected}),
                )?;
            } else {
                for arm in &arms {
                    ensure!(matches!(arm.as_str(), "segment" | "indexed" | "exact"));
                    let db = self
                        .rustfs
                        .as_deref()
                        .map(|p| Store::new(Engine::Rustfs, Some(p)))
                        .transpose()?;
                    let path = root.path().join(format!("{trial}-{arm}"));
                    let result = run(db.as_ref(), "replay", &path, &[&inputs, Path::new(arm)])?;
                    let view = verify(db.as_ref(), &path, Some(&expected))?;
                    let mut record =
                        json!({"trial":trial,"method":arm,"after":view,"history":result.row()});
                    if let Some(db) = db {
                        record["cleanup"] = db.finish()?;
                    } else {
                        record["compact"] = compact(&path, &view)?;
                        let probe = TempDir::new_in(root.path())?;
                        let dest = probe.path().join("copy");
                        copy_tree(&base, &dest)?;
                        record["probes"] =
                            run(None, "replay", &dest, &[&cases, Path::new(arm)])?.row();
                        let value = verify(None, &dest, probe_ref.as_ref())?;
                        ensure!(
                            value["rows"].as_u64() == expected["rows"].as_u64().map(|x| x + 10001)
                        );
                        probe_ref = Some(value);
                    }
                    emit(out, &record)?;
                }
            }
            arms.rotate_left(1);
        }
        Ok(())
    }
}
#[path = "dkg.rs"]
mod dkg;
