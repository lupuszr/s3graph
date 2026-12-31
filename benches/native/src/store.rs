use crate::*;
use reqwest::Method;
use std::net::TcpListener;
use std::process::Child;

#[allow(dead_code)]
#[path = "../../support/minio.rs"]
mod local_s3;

/// A copy with an independent receipt, so opening a fixture never writes to it.
pub struct Staged {
    dir: Option<TempDir>,
    pub prefix: String,
}
impl Staged {
    pub fn new(path: &Path) -> Result<Self> {
        local_s3::require_backend("minio")?;
        let dir = TempDir::new()?;
        for entry in fs::read_dir(path)? {
            let file = entry?.path();
            if file.extension().is_some_and(|ext| ext == "bin")
                || file
                    .file_name()
                    .is_some_and(|n| n == "catalog.z" || n == "pin.json")
            {
                std::os::unix::fs::symlink(&file, dir.path().join(file.file_name().unwrap()))?;
            }
        }
        let mut staged = Self {
            dir: Some(dir),
            prefix: String::new(),
        };
        let dir = staged.dir.as_ref().unwrap().path();
        local_s3::stage(dir, false)?;
        let receipt = json_file(&dir.join("minio.receipt"))?;
        let nonce = receipt["nonce"].as_str().context("nonce")?;
        let client = local_s3::LocalS3::open(dir)?;
        for key in client.inventory()?.keys() {
            let bytes = client
                .s3
                .request(Method::GET, key, "")?
                .send()?
                .error_for_status()?
                .bytes()?;
            ensure!(
                sha(bytes) == checksum(&dir.join(key))?,
                "MinIO readback mismatch"
            );
        }
        staged.prefix = format!("bench/rfc226/{nonce}/s3graph/");
        Ok(staged)
    }
    pub fn finish(&mut self) -> Result<()> {
        if let Some(dir) = self.dir.take()
            && dir.path().join("minio.receipt").exists()
            && let Err(err) = local_s3::stage(dir.path(), true)
        {
            bail!(
                "MinIO cleanup failed, retained receipt at {}: {err}",
                dir.keep().display()
            )
        }
        Ok(())
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        if let Err(err) = self.finish() {
            eprintln!("{err:#}");
        }
    }
}

// A disposable storage process owns its directory, TLS trust root and account.
// Credentials are passed only to children, never in the command line or evidence.
pub struct Process(pub Child);
impl Process {
    pub fn stop(&mut self, signal: bool) -> Result<()> {
        if signal && self.0.try_wait()?.is_none() {
            // SAFETY: this unreaped process is our own child.
            unsafe {
                libc::kill(self.0.id() as _, libc::SIGTERM);
            }
        }
        self.0.stdin.take();
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait()? {
                ensure!(
                    status.success()
                        || (signal
                            && std::os::unix::process::ExitStatusExt::signal(&status)
                                == Some(libc::SIGTERM)),
                    "child failed: {status}"
                );
                return Ok(());
            }
            ensure!(
                start.elapsed() < Duration::from_secs(45),
                "shutdown timeout"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
pub struct Store {
    pub server: Option<Process>,
    pub dir: TempDir,
    // The RustFS data and CA live in dir. Never carry a local WAL between trials.
    workspace: Option<TempDir>,
    pub engine: Engine,
    pub nonce: String,
    pub vars: BTreeMap<String, String>,
}
impl Store {
    pub fn new(engine: Engine, binary: Option<&Path>) -> Result<Self> {
        Self::disposable(engine, binary, false)
    }
    pub(crate) fn disposable(engine: Engine, binary: Option<&Path>, minio: bool) -> Result<Self> {
        let mut db = Self {
            server: None,
            dir: TempDir::new()?,
            workspace: None,
            engine,
            nonce: hex::encode(rand::random::<[u8; 16]>()),
            vars: BTreeMap::new(),
        };
        if engine != Engine::Rustfs {
            return Ok(db);
        }
        let root = db.dir.path();
        let binary = binary.context("--rustfs is required")?.canonicalize()?;
        fs::create_dir(root.join("data"))?;
        fs::create_dir(root.join("tls"))?;
        let ssl = |args: &str| -> Result<()> {
            let result = Command::new("openssl")
                .args(args.split_whitespace())
                .current_dir(root)
                .output()?;
            ensure!(
                result.status.success(),
                "cannot create disposable TLS certificate"
            );
            Ok(())
        };
        ssl(
            "req -new -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=TemporaryCA -keyout ca.key -out ca.crt",
        )?;
        ssl(
            "req -new -newkey rsa:2048 -nodes -subj /CN=127.0.0.1 -keyout tls/rustfs_key.pem -out cert.csr",
        )?;
        fs::write(
            root.join("ext"),
            "subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n",
        )?;
        ssl(
            "x509 -req -in cert.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 1 -out tls/rustfs_cert.pem -extfile ext",
        )?;
        let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        ensure!(addr.port() > 1024 && addr.port() != 9000);
        let access = hex::encode(rand::random::<[u8; 9]>());
        let secret = hex::encode(rand::random::<[u8; 24]>());
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("HOME", root);
        if minio {
            fs::rename(
                root.join("tls/rustfs_key.pem"),
                root.join("tls/private.key"),
            )?;
            fs::rename(
                root.join("tls/rustfs_cert.pem"),
                root.join("tls/public.crt"),
            )?;
            cmd.args([
                "server",
                "--address",
                &addr.to_string(),
                "--certs-dir",
                "tls",
            ])
            .env("MINIO_BROWSER", "off")
            .env("MINIO_ROOT_USER", &access)
            .env("MINIO_ROOT_PASSWORD", &secret)
            .env("MINIO_UPDATE", "off");
        } else {
            cmd.args(["server", "--address", &addr.to_string()])
                .env("RUSTFS_ACCESS_KEY", &access)
                .env("RUSTFS_SECRET_KEY", &secret)
                .env("RUSTFS_CONSOLE_ENABLE", "false")
                .env("RUSTFS_REGION", "us-east-1")
                .env("RUSTFS_TLS_PATH", root.join("tls"));
        }
        db.server = Some(Process(
            cmd.arg(root.join("data"))
                .current_dir(root)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        ));
        for (key, v) in [
            ("AWS_ACCESS_KEY_ID", access),
            ("AWS_SECRET_ACCESS_KEY", secret),
            ("AWS_DEFAULT_REGION", "us-east-1".into()),
            ("AWS_CA_BUNDLE", root.join("ca.crt").display().to_string()),
            ("AWS_ENDPOINT_URL_S3", format!("https://{addr}")),
            ("S3GRAPH_RUSTFS", "1".into()),
        ] {
            db.vars.insert(key.to_owned(), v);
        }
        for _ in 0..150 {
            ensure!(
                db.server.as_mut().unwrap().0.try_wait()?.is_none(),
                "RustFS exited early"
            );
            if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(150));
        }
        db.init_bucket()?;
        Ok(db)
    }
    fn init_bucket(&mut self) -> Result<()> {
        self.vars.insert(
            "RFC226_BUCKET".into(),
            format!("trial-{}", &self.nonce[..20]),
        );
        self.vars.insert(
            "HG_PREFIX".into(),
            format!("bench/rfc226/{}/s3graph/", self.nonce),
        );
        self.admin("init")?;
        Ok(())
    }
    pub fn workdir(&self) -> &Path {
        self.workspace.as_ref().unwrap_or(&self.dir).path()
    }
    pub fn begin_shared_trial(&mut self) -> Result<()> {
        ensure!(
            self.server
                .as_mut()
                .context("missing RustFS")?
                .0
                .try_wait()?
                .is_none(),
            "RustFS exited between trials"
        );
        if let Some(previous) = self.workspace.take() {
            previous.close()?;
            self.nonce = hex::encode(rand::random::<[u8; 16]>());
            self.init_bucket()?;
        }
        self.workspace = Some(TempDir::new_in(self.dir.path())?);
        Ok(())
    }
    pub fn clean_bucket(&self) -> Result<Value> {
        let result = self.admin("clean")?;
        ensure!(result["remaining"] == 0, "trial bucket cleanup failed");
        Ok(result)
    }
    pub fn env(&self, cmd: &mut Command) {
        for (key, _) in env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("AWS_")
                || name.starts_with("RFC226_")
                || name.starts_with("RUSTFS_")
                || name == "S3GRAPH_RUSTFS"
            {
                cmd.env_remove(key);
            }
        }
        cmd.envs(&self.vars);
    }
    pub fn stage(&self, path: &Path) -> Result<Value> {
        self.admin(&format!("stage={}", path.canonicalize()?.display()))
    }
    fn admin(&self, action: &str) -> Result<Value> {
        let mut cmd = Command::new(env::current_exe()?);
        self.env(&mut cmd);
        let output = cmd
            .args(["bucket", action])
            .current_dir(self.dir.path())
            .output()?;
        ensure!(
            output.status.success(),
            "isolated bucket {action} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
    pub fn disk(&self) -> Result<Value> {
        let name = match self.engine {
            Engine::Disk => "db",
            Engine::Rustfs => "data",
            Engine::Blazegraph => "db.jnl",
            _ => "rocks",
        };
        let mut dir = self.dir.path().join(name);
        if self.workspace.is_some() {
            // A shared data root also contains server metadata and pending reclamation.
            dir.push(&self.vars["RFC226_BUCKET"]);
        }
        let mut data = measure::disk(&dir)?;
        if self.workspace.is_some() {
            data["scope"] = json!("bucket");
        }
        if self.server.is_some() {
            data["s3"] = self.admin("inventory")?;
        }
        if name == "rocks" {
            for ext in ["sst", "log"] {
                let mut n = 0;
                for file in fs::read_dir(&dir)? {
                    let path = file?.path();
                    if path.extension().is_some_and(|e| e == ext) {
                        n += measure::disk(&path)?["allocated"].as_u64().unwrap();
                    }
                }
                data[ext] = n.into();
            }
        }
        Ok(data)
    }
    pub fn finish(self) -> Result<Value> {
        let result = if self.server.is_some() {
            self.clean_bucket()?
        } else {
            Value::Null
        };
        self.shutdown()?;
        Ok(result)
    }
    pub fn shutdown(mut self) -> Result<()> {
        if let Some(mut server) = self.server.take() {
            server.stop(true)?;
        }
        if let Some(workspace) = self.workspace.take() {
            workspace.close()?;
        }
        self.dir.close()?;
        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Page {
    #[serde(default)]
    contents: Vec<Object>,
    is_truncated: bool,
    next_continuation_token: Option<String>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Object {
    key: String,
    size: u64,
}

// Subprocess keeps from_env isolated without mutating a multithreaded environment.
pub fn bucket(action: &str) -> Result<()> {
    let endpoint = env::var("AWS_ENDPOINT_URL_S3")?;
    let port = endpoint
        .strip_prefix("https://127.0.0.1:")
        .context("local HTTPS only")?
        .parse::<u16>()?;
    ensure!(port > 1024 && port != 9000);
    let name = env::var("RFC226_BUCKET")?;
    let prefix = env::var("HG_PREFIX")?;
    let nonce = prefix
        .strip_prefix("bench/rfc226/")
        .and_then(|p| p.strip_suffix("/s3graph/"))
        .context("unexpected prefix")?;
    ensure!(
        nonce.len() == 32
            && nonce.bytes().all(|b| b.is_ascii_hexdigit())
            && name == format!("trial-{}", &nonce[..20])
    );
    ensure!(
        fs::canonicalize(env::var("AWS_CA_BUNDLE")?)? == env::current_dir()?.join("ca.crt")
            && Path::new("data").is_dir()
    );
    let client = s3graph::s3::S3::from_env(name, prefix.clone())?;
    let objects = || -> Result<Vec<Object>> {
        let mut all = vec![];
        let mut query = "list-type=2".to_string();
        loop {
            let body = client
                .request(Method::GET, "", &query)?
                .send()?
                .error_for_status()?
                .text()?;
            let page: Page = quick_xml::de::from_str(&body)?;
            ensure!(
                page.contents.iter().all(|o| o.key.starts_with(&prefix)),
                "unexpected key outside trial"
            );
            all.extend(page.contents);
            if !page.is_truncated {
                break;
            }
            let token = page.next_continuation_token.context("missing token")?;
            let enc: String = token
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect();
            query = format!("continuation-token={enc}&list-type=2");
        }
        Ok(all)
    };
    if let Some(path) = action.strip_prefix("stage=") {
        ensure!(objects()?.is_empty());
        let root = Path::new(path);
        for f in fs::read_dir(root)? {
            let p = f?.path();
            if p.file_name().is_some_and(|n| n == "catalog.z")
                || p.extension().is_some_and(|e| e == "bin")
            {
                let key = p.file_name().unwrap().to_str().context("file name")?;
                // A shared IBF can be much larger than the reader's cache.
                // Stream both directions, including the independent readback.
                let file = File::open(&p)?;
                let size = file.metadata()?.len();
                let digest = checksum(&p)?;
                client
                    .request(Method::PUT, key, "")?
                    .timeout(Duration::from_secs(1800))
                    .body(reqwest::blocking::Body::sized(file, size))
                    .send()?
                    .error_for_status()?;
                let mut response = client
                    .request(Method::GET, key, "")?
                    .timeout(Duration::from_secs(1800))
                    .send()?
                    .error_for_status()?;
                let mut readback = Sha256::new();
                ensure!(
                    std::io::copy(&mut response, &mut readback)? == size
                        && hex::encode(readback.finalize()) == digest,
                    "stage mismatch for {key}"
                );
            }
        }
    }
    if action == "init" {
        client
            .request(Method::PUT, "", "")?
            .body(Vec::new())
            .send()?
            .error_for_status()?;
    }
    let list = objects()?;
    if action == "init" {
        ensure!(list.is_empty());
    }
    let mut result =
        json!({"objects":list.len(),"payload":list.iter().map(|o|o.size).sum::<u64>()});
    if action == "clean" {
        for obj in &list {
            client
                .request(Method::DELETE, &obj.key[prefix.len()..], "")?
                .send()?
                .error_for_status()?;
        }
        ensure!(objects()?.is_empty(), "trial bucket not empty");
        client
            .request(Method::DELETE, "", "")?
            .send()?
            .error_for_status()?;
        result["remaining"] = 0.into();
    }
    println!("{result}");
    Ok(())
}
