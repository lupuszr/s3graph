use super::*;
use std::process::ChildStdout;

// A local TLS observer counts requests outside the engine, including retries
// and LIST. A pipe controls the delay so fixture and cleanup calls are fast.
struct Observer {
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
        db.vars.insert(
            "AWS_ENDPOINT_URL_S3".into(),
            format!("https://127.0.0.1:{port}"),
        );
        Ok(Self { child, reader })
    }
    fn command(&mut self, ms: u32) -> Result<BTreeMap<String, u64>> {
        writeln!(self.child.0.stdin.as_mut().unwrap(), "{ms}")?;
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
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
    pub fn create(opts: &Options, exe: &Path, flags: &[String]) -> Result<Self> {
        let remote = opts.storage != "disk";
        ensure!(remote || opts.latency_ms == 0, "latency requires S3");
        let minio = opts.storage == "minio";
        let mut db = Store::disposable(
            if remote { Engine::Rustfs } else { Engine::Disk },
            opts.s3_bin.as_deref(),
            minio,
        )?;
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
    pub fn finish(self) -> Result<()> {
        self.store.finish()?;
        Ok(())
    }
}
