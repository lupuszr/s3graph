use crate::*;
use reqwest::blocking::Client;
use std::sync::{
    Barrier, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use store::{Process, Store};

#[derive(Clone)]
pub struct Job {
    pub kind: &'static str,
    pub body: Bytes,
    pub id: Option<String>,
    pub replay: bool,
}
impl Job {
    pub fn select(body: impl Into<Bytes>) -> Self {
        Self::new("sparql-query", body)
    }
    pub fn update(body: impl Into<Bytes>) -> Self {
        Self::new("sparql-update", body)
    }
    pub fn nq(body: impl Into<Bytes>) -> Self {
        Self::new("n-quads", body)
    }
    fn new(kind: &'static str, body: impl Into<Bytes>) -> Self {
        Self {
            kind,
            body: body.into(),
            id: None,
            replay: false,
        }
    }
    pub fn key(mut self, id: String) -> Self {
        self.id = Some(id);
        self
    }
    pub fn query(&self) -> bool {
        self.kind == "sparql-query"
    }
}
pub struct Reply {
    pub data: Bytes,
    pub stats: Value,
}
pub struct Connection {
    client: Client,
    url: String,
    sg: bool,
    pub(crate) timing: bool,
}
impl Connection {
    pub fn send(&self, job: &Job) -> Result<Reply> {
        self.request(job, None, false)
    }

    pub(crate) fn request(&self, job: &Job, custom: Option<&str>, reject: bool) -> Result<Reply> {
        let start = Instant::now();
        for attempt in 0..=8 {
            let route = custom.unwrap_or(if job.query() { "query" } else { "update" });
            let mut req = self
                .client
                .post(format!("{}/{route}", self.url))
                .header("Content-Type", format!("application/{}", job.kind));
            if job.query() {
                req = req.header("Accept", "application/sparql-results+json");
            }
            if let Some(id) = &job.id {
                req = req.header("Idempotency-Key", id);
            }
            let mut res = req.body(job.body.clone()).send()?;
            let status = res.status().as_u16();
            let headers = res.headers().clone();
            let (data, first_byte_us) = if self.timing && job.query() {
                let mut first = [0u8; 1];
                let n = res.read(&mut first)?;
                let first_byte_us = start.elapsed().as_micros();
                let mut data = Vec::from(&first[..n]);
                res.read_to_end(&mut data)?;
                (Bytes::from(data), Some(first_byte_us))
            } else {
                (res.bytes()?, None)
            };
            let us = start.elapsed().as_micros();
            if reject {
                ensure!(
                    status == 409 && data.starts_with(b"idempotency key already used"),
                    "expected receipt conflict, got {status}"
                );
                return Ok(Reply {
                    data,
                    stats: json!({"us":us,"status":status,"request_bytes":job.body.len(),"bytes":0}),
                });
            }
            if self.sg && status == 409 && job.id.is_some() && attempt < 8 {
                thread::sleep(Duration::from_millis(5 << attempt.min(4)));
                continue;
            }
            ensure!(
                status == if job.query() { 200 } else { 204 },
                "{route} HTTP {status}"
            );
            let mut stats = json!({"us":us,"http_409":attempt,"bytes":data.len(),"request_bytes":job.body.len()});
            if let Some(first) = first_byte_us {
                stats["ttfb_us"] = json!(first);
            }
            if let Some(key) = &job.id
                && self.sg
            {
                ensure!(
                    headers
                        .get("idempotency-key")
                        .is_some_and(|h| h == key.as_str()),
                    "wrong receipt key"
                );
                ensure!(
                    headers
                        .get("x-s3graph-replayed")
                        .is_some_and(|h| h == job.replay.to_string().as_str()),
                    "wrong replay status"
                );
                let mut receipts = [
                    ("version", "x-s3graph-version"),
                    ("delta", "x-s3graph-delta-id"),
                    ("stream", "x-s3graph-stream-version"),
                ]
                .into_iter()
                .filter_map(|(key, h)| headers.get(h).map(|v| (key, v)));
                let (kind, value) = receipts.next().context("missing receipt header")?;
                ensure!(receipts.next().is_none(), "ambiguous receipt headers");
                let number = value.to_str()?.parse::<u64>()?;
                ensure!(
                    number > 0 && ((kind == "delta") == (number >> 63 != 0)),
                    "invalid receipt ID"
                );
                stats[kind] = number.into();
                stats["retries"] = headers
                    .get("x-s3graph-retries")
                    .context("missing retry header")?
                    .to_str()?
                    .parse::<u64>()?
                    .into();
            }
            return Ok(Reply { data, stats });
        }
        bail!("exhausted retries")
    }
    pub(crate) fn checkpoint(&self) -> Result<u64> {
        let r = self
            .client
            .post(format!("{}/api/snapshot", self.url))
            .send()?
            .error_for_status()?;
        Ok(r.text()?.trim().parse()?)
    }
    pub(crate) fn flush_wal(&self) -> Result<()> {
        let data = self
            .client
            .post(format!("{}/api/wal/flush", self.url))
            .send()?
            .error_for_status()?
            .bytes()?;
        let state: Value = serde_json::from_slice(&data)?;
        ensure!(
            state["failures"] == 0
                && state["pending_bytes"] == 0
                && state["published_version"] == state["local_version"],
            "WAL backlog"
        );
        Ok(())
    }
    pub fn counters(&self) -> Result<BTreeMap<String, u64>> {
        let mut data = BTreeMap::new();
        if self.sg {
            let raw = self
                .client
                .get(format!("{}/metrics", self.url))
                .send()?
                .error_for_status()?
                .text()?;
            for line in raw.lines() {
                if let Some((key, n)) = line.split_once(' ')
                    && let Some(name) = key.strip_prefix("s3graph_")
                    && (name.ends_with("_total") || name == "workspace_peak_bytes")
                {
                    data.insert(name.to_string(), n.parse()?);
                }
            }
            ensure!(!data.is_empty(), "missing metrics");
        }
        Ok(data)
    }
    pub fn delta(&self, before: &BTreeMap<String, u64>) -> Result<Value> {
        let mut out = json!({});
        for (key, now) in self.counters()? {
            if let Some(name) = key.strip_suffix("_total") {
                out[name] = now
                    .checked_sub(*before.get(&key).context("counter missing")?)
                    .context("counter reset")?
                    .into();
            } else if key == "workspace_peak_bytes" {
                out[key] = now.into();
            }
        }
        Ok(out)
    }
}
pub struct Server {
    pub conns: Vec<Connection>,
    child: Process,
    pub pids: Vec<(&'static str, u32)>,
}
impl Server {
    pub fn start(db: &Store, opts: &Run, n: u8, group: u16, profile: &str) -> Result<Self> {
        let cmd = match db.engine {
            Engine::Oxigraph | Engine::OxigraphSerial => {
                let mut cmd = Command::new(bin("oxi-http")?);
                if db.engine == Engine::OxigraphSerial {
                    cmd.arg("--serial");
                }
                cmd
            }
            Engine::Blazegraph => {
                let jar = fixtures::jar(opts.jar.as_deref())?;
                // Source-file mode keeps javac in the measured JVM and inflates RSS.
                if !db.dir.path().join("BlazeHttp.class").exists() {
                    ensure!(
                        Command::new("javac")
                            .args(["-proc:none", "-cp"])
                            .arg(&jar)
                            .arg("-d")
                            .arg(db.dir.path())
                            .arg(repo().join("benches/full/BlazeHttp.java"))
                            .status()?
                            .success(),
                        "Blazegraph adapter compilation failed"
                    );
                }
                let mut cmd = Command::new("java");
                let counts = matches!(
                    opts.suite,
                    suites::Suite::Lubm | suites::Suite::Agents | suites::Suite::Lifecycle
                );
                cmd.args(["-Xms64m", "-Xmx1024m", "-Dsun.net.httpserver.nodelay=true"])
                    .arg(format!("-Dbench.allowFastCounts={counts}"))
                    .arg(format!(
                        "-Dlog4j.configuration=file:{}",
                        repo().join("benches/lubm/log4j.properties").display()
                    ))
                    .arg("-cp")
                    .arg(env::join_paths([db.dir.path(), jar.as_path()])?)
                    .arg("BlazeHttp");
                cmd
            }
            _ => {
                let mut cmd = Command::new(match &opts.s3graph {
                    Some(p) => p.canonicalize()?,
                    None => bin("s3graph")?,
                });
                cmd.arg("serve");
                if db.server.is_some() {
                    cmd.args([&db.vars["HG_PREFIX"], "--bucket", &db.vars["RFC226_BUCKET"]]);
                } else {
                    cmd.arg("db");
                }
                cmd.args([
                    "--bind",
                    "127.0.0.1:0",
                    "--group-commit",
                    &group.to_string(),
                ]);
                cmd.args(suites::flags(profile)?).args(&opts.server_arg);
                cmd
            }
        };
        Self::spawn(db, n, cmd)
    }
    /// Use the binary's own defaults, including cache and scheduling settings.
    pub fn local(db: &Store, binary: &Path) -> Result<Self> {
        Self::local_with_args(db, binary, &[])
    }
    pub fn local_with_args(db: &Store, binary: &Path, args: &[&str]) -> Result<Self> {
        ensure!(db.engine == Engine::Disk);
        let mut cmd = Command::new(binary.canonicalize()?);
        cmd.args(["serve", "db", "--bind", "127.0.0.1:0"])
            .args(args);
        Self::spawn(db, 1, cmd)
    }
    pub(crate) fn spawn(db: &Store, n: u8, mut cmd: Command) -> Result<Self> {
        db.env(&mut cmd);
        let mut child = Process(
            cmd.current_dir(db.workdir())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .context("benchmark server startup")?,
        );
        let stdout = child.0.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            let _ = tx.send(BufReader::new(stdout).read_line(&mut line).map(|_| line));
        });
        let line = rx.recv_timeout(Duration::from_secs(60))??;
        let port = if db.engine.sg() {
            line.trim()
                .strip_prefix("Listening on http://127.0.0.1:")
                .context("not loopback")?
        } else {
            line.trim()
        }
        .parse::<u16>()
        .context("missing server port")?;
        let url = format!("http://127.0.0.1:{port}");
        let mut conns = vec![];
        for _ in 0..n {
            let client = Client::builder()
                .http1_only()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(300))
                .build()?;
            client
                .get(format!("{url}/health"))
                .send()?
                .error_for_status()?
                .bytes()?;
            conns.push(Connection {
                client,
                url: url.clone(),
                sg: db.engine.sg(),
                timing: false,
            });
        }
        let mut pids = vec![(
            match db.engine {
                Engine::Oxigraph | Engine::OxigraphSerial => "oxigraph",
                Engine::Blazegraph => "blazegraph",
                _ => "s3graph",
            },
            child.0.id(),
        )];
        if let Some(remote) = &db.server {
            pids.push(("rustfs", remote.0.id()));
        }
        Ok(Self { conns, child, pids })
    }
    pub fn one(&self, job: &Job) -> Result<Bytes> {
        Ok(self.conns[0].send(job)?.data)
    }
    pub fn close(mut self) -> Result<()> {
        let signal = self.conns[0].sg;
        self.conns.clear();
        self.child.stop(signal)
    }
}

// Thread-local persistent clients, with barriers on every delete boundary.
// All workers stay in the barrier protocol even if one request fails.
pub fn drive(conns: &[&Connection], waves: &[Vec<Job>]) -> Result<(Vec<Reply>, Value)> {
    ensure!(!conns.is_empty() && !waves.is_empty() && waves.iter().all(|w| !w.is_empty()));
    let gate = Barrier::new(conns.len() + 1);
    let start = OnceLock::<Instant>::new();
    let next: Vec<_> = waves.iter().map(|_| AtomicUsize::new(0)).collect();
    let (mut replies, us) = thread::scope(|s| -> Result<_> {
        let workers: Vec<_> = conns
            .iter()
            .enumerate()
            .map(|(worker, conn)| {
                s.spawn({
                    let (gate, start, next) = (&gate, &start, &next);
                    move || {
                        let mut output = vec![];
                        gate.wait();
                        gate.wait();
                        let mut offset = 0;
                        for (jobs, index) in waves.iter().zip(next) {
                            loop {
                                // Equal-sized waves assign one request per client.
                                let i = if jobs.len() == conns.len() {
                                    worker
                                } else {
                                    index.fetch_add(1, Ordering::Relaxed)
                                };
                                let Some(job) = jobs.get(i) else { break };
                                let when = start.get().unwrap().elapsed().as_micros();
                                output.push((offset + i, when, conn.send(job)));
                                if jobs.len() == conns.len() {
                                    break;
                                }
                            }
                            offset += jobs.len();
                            gate.wait();
                        }
                        output
                    }
                })
            })
            .collect();
        gate.wait();
        start.set(Instant::now()).unwrap();
        gate.wait();
        for _ in waves {
            gate.wait();
        }
        let elapsed = start.get().unwrap().elapsed().as_micros();
        let mut out = vec![];
        for worker in workers {
            out.extend(worker.join().map_err(|_| anyhow!("HTTP worker panicked"))?);
        }
        Ok((out, elapsed))
    })?;
    replies.sort_unstable_by_key(|x| x.0);
    ensure!(replies.len() == waves.iter().map(Vec::len).sum::<usize>());
    let mut output = vec![];
    for (seq, when, result) in replies {
        ensure!(seq == output.len());
        let mut reply = result.with_context(|| format!("operation {}", seq + 1))?;
        reply.stats["seq"] = (seq + 1).into();
        reply.stats["start_us"] = json!(when);
        output.push(reply);
    }
    let mut times: Vec<_> = output
        .iter()
        .map(|r| r.stats["us"].as_u64().unwrap())
        .collect();
    times.sort_unstable();
    let mut summary = json!({"elapsed_us":us,"requests":output.iter().map(|r|&r.stats).collect::<Vec<_>>(),
        "ops_s":output.len() as f64*1e6/us.max(1) as f64});
    for p in [50, 95, 99] {
        summary[format!("p{p}_us")] = times[(times.len() * p).div_ceil(100) - 1].into();
    }
    Ok((output, summary))
}
