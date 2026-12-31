use super::*;
use std::process::ChildStdout;

// A local TLS observer counts requests outside the engine, including retries
// and LIST. A pipe controls the delay so fixture and cleanup calls are fast.
struct Observer {
    endpoint: String,
    child: store::Process,
    reader: BufReader<ChildStdout>,
}
impl Observer {
    fn new(db: &mut Store, minio: bool) -> Result<Self> {
        let mut cmd = Command::new("node");
        cmd.current_dir(db.dir.path())
            .arg(repo().join("benches/native/s3-observer.mjs"))
            .arg(&db.vars["AWS_ENDPOINT_URL_S3"])
            .arg(if minio { "minio" } else { "rustfs" })
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = store::Process(cmd.spawn()?);
        let mut reader = BufReader::new(child.0.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let port: u16 = line.trim().parse().context("observer startup")?;
        ensure!(port > 1024 && port != 9000);
        let endpoint = db
            .vars
            .insert(
                "AWS_ENDPOINT_URL_S3".into(),
                format!("https://127.0.0.1:{port}"),
            )
            .context("missing local storage endpoint")?;
        Ok(Self {
            endpoint,
            child,
            reader,
        })
    }
    fn command(&mut self, ms: u32) -> Result<BTreeMap<String, u64>> {
        writeln!(self.child.0.stdin.as_mut().unwrap(), "{ms}")?;
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }
}

/// One job owns the process. A trial borrows it exclusively and cannot
/// return it to the next trial until the bucket has been verified and deleted.
pub(super) struct Session {
    pub shared: bool,
    idle: Option<Store>,
    buckets: HashSet<String>,
    pub starts: usize,
    pub cleaned: usize,
}
impl Session {
    pub fn new(shared: bool) -> Self {
        Self {
            shared,
            idle: None,
            buckets: HashSet::new(),
            starts: 0,
            cleaned: 0,
        }
    }
    pub fn finish(self) -> Result<()> {
        if let Some(db) = self.idle {
            db.shutdown()?;
        }
        if self.shared {
            ensure!(self.starts == 1, "expected one RustFS process");
            ensure!(
                self.cleaned == self.buckets.len(),
                "not all trial buckets were cleaned"
            );
        }
        Ok(())
    }
}

pub(super) struct TrialStore {
    pub store: Store,
    pub exe: PathBuf,
    pub location: String,
    pub flags: Vec<String>,
    pub instances: usize,
    pub backend: &'static str,
    observer: Option<std::cell::RefCell<Observer>>,
    delay: u32,
}
impl TrialStore {
    pub fn create(
        opts: &Options,
        exe: &Path,
        flags: &[String],
        session: &mut Session,
    ) -> Result<Self> {
        let remote = opts.storage != "disk";
        ensure!(remote || opts.latency_ms == 0, "latency requires S3");
        let minio = opts.storage == "minio";
        let mut db = match session.idle.take() {
            Some(db) => db,
            None => {
                let db = Store::disposable(
                    if remote { Engine::Rustfs } else { Engine::Disk },
                    opts.s3_bin.as_deref(),
                    minio,
                )?;
                session.starts += usize::from(remote);
                db
            }
        };
        if session.shared {
            db.begin_shared_trial()?;
            ensure!(
                session.buckets.insert(db.vars["RFC226_BUCKET"].clone()),
                "reused trial bucket"
            );
        }
        let observer = remote
            .then(|| Observer::new(&mut db, minio))
            .transpose()?
            .map(std::cell::RefCell::new);
        let location = if remote {
            db.vars["HG_PREFIX"].clone()
        } else {
            "db".into()
        };
        Ok(Self {
            store: db,
            exe: exe.to_owned(),
            location,
            flags: flags.to_vec(),
            instances: opts.instances.into(),
            backend: if minio { "minio" } else { "rustfs" },
            observer,
            delay: opts.latency_ms,
        })
    }
    fn command(&self, ms: u32) -> Result<BTreeMap<String, u64>> {
        match &self.observer {
            Some(p) => p.borrow_mut().command(ms),
            None => Ok(BTreeMap::new()),
        }
    }
    pub fn start_io(&self) -> Result<BTreeMap<String, u64>> {
        self.command(self.delay)
    }
    pub fn end_io(&self, before: BTreeMap<String, u64>) -> Result<BTreeMap<String, u64>> {
        let mut net = self.command(0)?;
        for (k, v) in before {
            *net.get_mut(&k).context("missing wire counter")? -= v;
        }
        Ok(net)
    }
    pub fn finish(mut self, session: &mut Session) -> Result<()> {
        if session.shared {
            // Keep cleanup on the same path for shared and isolated measurements.
            self.command(0)?;
            self.store.clean_bucket()?;
            // Never share observer counts, delayed requests or the upstream HTTP pool.
            let observer = self
                .observer
                .context("missing RustFS observer")?
                .into_inner();
            self.store
                .vars
                .insert("AWS_ENDPOINT_URL_S3".into(), observer.endpoint);
            drop(observer.child);
            session.idle = Some(self.store);
            session.cleaned += 1;
        } else {
            let remote = self.store.server.is_some();
            self.store.finish()?;
            session.cleaned += usize::from(remote);
        }
        Ok(())
    }
}
