//! One mutable key. Everything referenced from it is immutable.
use crate::{
    s3::{S3, send},
    store::{Local, Store},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use reqwest::{Method, header};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::Builder;

/// Each attempt must start at byte zero, even when an earlier HTTP request
/// returned before its body finished sending.
pub(super) trait PutBody {
    fn len(&self) -> usize;
    fn http_body(&self) -> Result<reqwest::blocking::Body>;
    fn write_to(&self, out: &mut File) -> Result<()>;
}

impl PutBody for Bytes {
    fn len(&self) -> usize {
        Bytes::len(self)
    }
    fn http_body(&self) -> Result<reqwest::blocking::Body> {
        Ok(self.clone().into())
    }
    fn write_to(&self, out: &mut File) -> Result<()> {
        Ok(out.write_all(self)?)
    }
}

pub(super) const HEAD: &str = "HEAD";
pub(super) const DATA: &str = "tx-data-";
pub(super) const PACK: &str = "tx-pack-";
pub(super) const VERSION: &str = "tx-version-";
pub(super) const PIN: &str = "tx-pin-";
pub(super) fn unique(prefix: &str) -> String {
    format!("{prefix}{:032x}", rand::random::<u128>())
}
pub(super) fn matches_key(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}
pub(crate) fn valid_key(name: &str) -> bool {
    name == HEAD
        || super::graph_keys::is_key(name)
        || [DATA, VERSION, PACK, PIN]
            .iter()
            .any(|prefix| matches_key(name, prefix))
}
pub(super) fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

#[derive(Default, Clone, Copy, Debug, Serialize)]
pub struct Io {
    pub reads: u64,
    /// Subset of reads against tx-data objects, including verification.
    pub data_reads: u64,
    pub data_read_bytes: u64,
    pub data_written_bytes: u64,
    /// Encoded bytes skipped by committed inserts reusing visible segments.
    pub deduplicated_bytes: u64,
    /// Rows removed by an exact membership check before RDF encoding.
    pub deduplicated_triples: u64,
    pub metadata_hits: u64,
    #[serde(default)]
    pub catalog_hits: u64,
    pub rdf_cache_hits: u64,
    pub rdf_coalesced: u64,
    pub writes: u64,
    pub read_bytes: u64,
    /// Logical payload bytes of acknowledged writes only.
    pub written_bytes: u64,
    /// Bodies submitted to the S3 client, including rejected conditional PUTs.
    pub put_bytes: u64,
    pub gets: u64,
    pub puts: u64,
    pub lists: u64,
    pub deletes: u64,
    pub conflicts: u64,
    /// Physical conditional HEAD writes, including lost races.
    pub head_puts: u64,
    /// Background checkpoint errors. Inline objects remain authoritative.
    #[serde(default)]
    pub checkpoint_failures: u64,
}
pub(super) enum Medium {
    Disk(PathBuf),
    S3(S3),
}
pub(super) struct Backend {
    shared: Arc<Shared>,
    pub stage: Option<Mutex<super::head_log::Tail>>,
    pub(super) branch: Option<super::graph_mvcc::View>,
}
impl std::ops::Deref for Backend {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.shared
    }
}
impl Backend {
    pub(super) fn new(shared: Shared) -> Self {
        Self {
            shared: Arc::new(shared),
            stage: None,
            branch: None,
        }
    }
    pub(super) fn configure(db: &mut Arc<Self>) -> Result<&mut Shared> {
        let backend = Arc::get_mut(db).context("database already shared")?;
        Arc::get_mut(&mut backend.shared).context("database already shared")
    }
}
pub(super) struct Shared {
    pub log: super::head_log::Log,
    pub storage: Medium,
    pub models: std::collections::BTreeMap<String, Arc<dyn super::projection::Embedder>>,
    pub io: Arc<Mutex<Io>>,
    pub cache: Mutex<super::cache::Shared>,
    pub prepared: super::history::PreparedCache,
    pub options: super::Options,
    pub writes: super::WriteOptions,
    pub prune_missing_graphs: bool,
    pub publication: super::PublicationOptions,
    pub reuse_writer_head: bool,
    pub pin_owner: bool,
    pub optimistic_write: bool,
    pub rdf: super::reads::Reads,
    pub reuse: super::reuse::Reuse,
}
impl Lease {
    // Graph MVCC keys are append-only. They never participate in ordered GC.
    pub(super) fn branch(db: &Backend, view: super::graph_mvcc::View, write: bool) -> Arc<Self> {
        Arc::new(Self {
            backend: Arc::new(Backend {
                shared: db.shared.clone(),
                branch: Some(view),
                stage: write.then(Mutex::default),
            }),
            _registration: None,
            reader_lock: None,
            pin: None,
        })
    }
    pub(super) fn pinned(self: Arc<Self>, pin: Option<Arc<Self>>) -> Arc<Self> {
        if pin.is_none() {
            return self;
        }
        Arc::new(Self {
            backend: self.backend.clone(),
            _registration: pin,
            reader_lock: None,
            pin: None,
        })
    }
    /// Every writer gets private staging, even when its physical pin is pooled.
    pub(super) fn writer(self: Arc<Self>) -> Arc<Self> {
        if self.backend.log.limit == 0 {
            return self;
        }
        Arc::new(Self {
            backend: Arc::new(Backend {
                shared: self.backend.shared.clone(),
                stage: Some(Mutex::default()),
                branch: None,
            }),
            _registration: Some(self),
            reader_lock: None,
            pin: None,
        })
    }
}
pub(super) struct Lease {
    _registration: Option<Arc<Lease>>,
    pub backend: Arc<Backend>,
    reader_lock: Option<File>,
    pin: Option<String>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(file) = &self.reader_lock {
            // Release this lease at the last Arc drop, even if a concurrent
            // child launch still holds a duplicate of the file descriptor.
            // Other leases lock independent open file descriptions.
            let _ = file.unlock();
        }
        if let Some(pin) = self.pin.take() {
            // Failure only postpones reclamation. Never expire an active reader.
            let _ = self.backend.remove(&pin);
        }
    }
}

pub(super) fn lock_file(dir: &Path, name: &str) -> Result<File> {
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?)
}
fn disk_read(path: &Path, limit: usize) -> Result<Option<Bytes>> {
    let f = match File::open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        f => f?,
    };
    let mut buf = Vec::new();
    f.take(limit as u64 + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() <= limit, "object exceeds read budget");
    Ok(Some(buf.into()))
}

pub(super) type Tagged = (Bytes, String);

/// One ListObjectsV2 response. A truncated response supplies cost hints only.
#[derive(Default)]
pub(super) struct RevisionPage {
    pub tag: String,
    pub bytes: usize,
    pub keys: usize,
    pub graph_keys: usize,
    pub latency: Duration,
    pub transfer_and_decode: Duration,
    pub names: Option<Vec<String>>,
    max_keys: Option<usize>,
}

#[derive(Default)]
pub(super) struct PutOutcome {
    pub written: bool,
    pub verified: bool,
    pub head_tag: Option<String>,
}

fn head_tag(client: &S3, headers: &header::HeaderMap) -> Result<String> {
    let mut tags = headers.get_all(header::ETAG).iter();
    let tag = tags.next().context("missing ETag")?.to_str()?;
    ensure!(tags.next().is_none(), "multiple HEAD ETags");
    Ok(client.if_match.value(tag)?.to_owned())
}

impl Backend {
    pub(super) fn configure_reader(&self, reader: &mut crate::reader::Reader) {
        self.rdf.configure(reader);
        reader.shared_roots = self.reuse.roots.clone();
    }

    pub fn count(&self, f: impl FnOnce(&mut Io)) {
        f(&mut self.io.lock().unwrap())
    }
    pub fn lease(self: &Arc<Self>) -> Result<Arc<Lease>> {
        self.register(Bytes::from_static(b"active"))
    }
    pub(super) fn reader_lease(self: &Arc<Self>, version: u64) -> Result<Arc<Lease>> {
        self.register(super::query_pin::encode(version))
    }
    fn register(self: &Arc<Self>, body: Bytes) -> Result<Arc<Lease>> {
        let mut guard = Lease {
            backend: self.clone(),
            _registration: None,
            reader_lock: None,
            pin: None,
        };
        match &self.storage {
            Medium::Disk(dir) => {
                let file = lock_file(dir, ".tx-readers")?;
                file.lock_shared()?;
                guard.reader_lock = Some(file);
            }
            Medium::S3(_) => {
                let pin = unique(PIN);
                ensure!(self.put(&pin, body, None)?, "pin already exists");
                guard.pin = Some(pin);
            }
        }
        Ok(Arc::new(guard))
    }
    pub fn exclusive(&self) -> Result<Option<File>> {
        match &self.storage {
            Medium::Disk(dir) => {
                let f = lock_file(dir, ".tx-readers")?;
                match f.try_lock() {
                    Ok(()) => Ok(Some(f)),
                    Err(std::fs::TryLockError::WouldBlock) => bail!("active reader or transaction"),
                    Err(e) => Err(e.into()),
                }
            }
            Medium::S3(_) => Ok(None),
        }
    }
    pub fn read(&self, key: &str, limit: usize) -> Result<Option<Tagged>> {
        ensure!(valid_key(key));
        use super::head_log::Source;
        let body = match self.resolve(key)? {
            Source::Standalone => return self.read_physical(key, limit),
            Source::Inline(b) => b,
            Source::Packed(p) => {
                ensure!(p.size <= limit, "packed object exceeds read budget");
                self.physical_range(&p.name, p.start, p.size, p.total, key.starts_with(DATA))?
            }
        };
        ensure!(body.len() <= limit, "inline object exceeds read budget");
        let tag = sha(&body);
        Ok(Some((body, tag)))
    }
    pub(super) fn read_physical(&self, key: &str, limit: usize) -> Result<Option<Tagged>> {
        ensure!(valid_key(key));
        self.count(|s| {
            s.reads += 1;
            s.data_reads += u64::from(key.starts_with(DATA));
            s.gets += u64::from(self.remote())
        });
        let data = match &self.storage {
            Medium::Disk(dir) => disk_read(&dir.join(key), limit)?.map(|b| {
                let tag = sha(&b);
                (b, tag)
            }),
            Medium::S3(s) => {
                let r = send(s.request(Method::GET, key, "")?)?;
                if r.status() == 404 {
                    return Ok(None);
                }
                ensure!(r.status() == 200, "GET HTTP {}", r.status());
                let n = r.content_length().context("missing length")?;
                ensure!(n <= limit as u64, "object exceeds read budget");
                let tag = if key == HEAD || super::graph_mvcc::is_route(key) {
                    head_tag(s, r.headers())?
                } else {
                    let tag = r
                        .headers()
                        .get(header::ETAG)
                        .context("missing ETag")?
                        .to_str()?;
                    ensure!(!tag.is_empty() && tag != "*", "invalid ETag");
                    tag.to_owned()
                };
                let b = r.bytes().map_err(|_| anyhow::anyhow!("short S3 read"))?;
                ensure!(b.len() == n as usize);
                Some((b, tag))
            }
        };
        if let Some((b, _)) = &data {
            self.count(|s| {
                s.read_bytes += b.len() as u64;
                if key.starts_with(DATA) {
                    s.data_read_bytes += b.len() as u64;
                }
            })
        }
        Ok(data)
    }
    /// Read a bounded prefix of an immutable physical object without a HEAD
    /// request. Accept a shorter range only when it ends at the object's EOF.
    pub(super) fn physical_prefix(
        &self,
        key: &str,
        len: usize,
        limit: usize,
    ) -> Result<Option<(Bytes, usize)>> {
        ensure!(valid_key(key) && (1..=limit).contains(&len));
        self.count(|s| {
            s.reads += 1;
            s.gets += u64::from(self.remote());
        });
        let (bytes, total) = match &self.storage {
            Medium::Disk(dir) => {
                let mut f = match File::open(dir.join(key)) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    opened => opened?,
                };
                let total = usize::try_from(f.metadata()?.len())?;
                ensure!((1..=limit).contains(&total), "invalid insert object size");
                let mut data = vec![0; len.min(total)];
                f.read_exact(&mut data)?;
                (Bytes::from(data), total)
            }
            Medium::S3(s) => {
                let r = send(
                    s.request(Method::GET, key, "")?
                        .header(header::RANGE, format!("bytes=0-{}", len - 1)),
                )?;
                if r.status() == 404 {
                    return Ok(None);
                }
                ensure!(r.status() == 206, "prefix GET HTTP {}", r.status());
                let range = r
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .context("missing prefix range")?
                    .to_str()?;
                let total = range
                    .split_once('/')
                    .context("invalid prefix range")?
                    .1
                    .parse::<usize>()?;
                ensure!((1..=limit).contains(&total), "invalid insert object size");
                let n = len.min(total);
                ensure!(
                    range == format!("bytes 0-{}/{total}", n - 1)
                        && r.content_length() == Some(n as u64),
                    "unexpected prefix range"
                );
                let bytes = r
                    .bytes()
                    .map_err(|_| anyhow::anyhow!("short prefix read"))?;
                ensure!(bytes.len() == n, "short prefix read");
                (bytes, total)
            }
        };
        self.count(|s| s.read_bytes += bytes.len() as u64);
        Ok(Some((bytes, total)))
    }
    pub fn range(&self, key: &str, start: u64, len: usize, total: u64) -> Result<Bytes> {
        ensure!(matches_key(key, DATA) || matches_key(key, VERSION));
        use super::head_log::Source;
        match self.resolve(key)? {
            Source::Standalone => (),
            Source::Inline(body) => {
                ensure!(body.len() as u64 == total, "bad inline object length");
                crate::store::validate(start, len, total)?;
                let start = usize::try_from(start)?;
                return Ok(body.slice(start..start + len));
            }
            Source::Packed(p) => {
                ensure!(p.size as u64 == total, "bad packed object length");
                crate::store::validate(start, len, total)?;
                return self.physical_range(
                    &p.name,
                    p.start + start,
                    len,
                    p.total,
                    key.starts_with(DATA),
                );
            }
        }
        self.physical_range(key, start, len, total, key.starts_with(DATA))
    }
    pub(super) fn physical_range(
        &self,
        key: &str,
        start: u64,
        len: usize,
        total: u64,
        rdf: bool,
    ) -> Result<Bytes> {
        ensure!(valid_key(key));
        self.count(|s| {
            s.reads += 1;
            s.data_reads += u64::from(rdf);
            s.gets += u64::from(self.remote())
        });
        let data = match &self.storage {
            Medium::Disk(dir) => Local(dir.clone()).get(key, start, len, total)?,
            Medium::S3(s) => s.get(key, start, len, total)?,
        };
        self.count(|s| {
            s.read_bytes += data.len() as u64;
            if rdf {
                s.data_read_bytes += data.len() as u64;
            }
        });
        Ok(data)
    }
    // None always means create-only. Never implement S3 CAS as GET + unconditional PUT.
    pub fn put(&self, key: &str, bytes: Bytes, expected: Option<&str>) -> Result<bool> {
        // GC must sync the fence before it can sweep old objects.
        Ok(self.put_inner(key, &bytes, expected, None, true)?.written)
    }

    pub(super) fn put_route(
        &self,
        key: &str,
        bytes: Bytes,
        expected: Option<&str>,
    ) -> Result<PutOutcome> {
        ensure!(super::graph_mvcc::is_route(key));
        self.put_inner(key, &bytes, expected, None, true)
    }

    pub(super) fn put_head(&self, bytes: Bytes, expected: Option<&str>) -> Result<PutOutcome> {
        self.put_inner(HEAD, &bytes, expected, None, !self.optimistic_write)
    }

    /// Returns true only for an acknowledged full-object checksum. A missing
    /// acknowledgement requires the original read-back before publication.
    pub(super) fn put_immutable(&self, blob: &super::manifest::Blob, data: Bytes) -> Result<bool> {
        ensure!(blob.bytes == data.len() as u64);
        if let Some(stage) = &self.stage
            && stage
                .lock()
                .unwrap()
                .try_stage(blob, &data, self.log.limit)?
        {
            return Ok(true);
        }
        let put = self.upload(blob, data)?;
        ensure!(put.written, "immutable key collision");
        Ok(put.verified)
    }

    pub(super) fn replicate_immutable(
        &self,
        blob: &super::manifest::Blob,
        data: Bytes,
    ) -> Result<bool> {
        let put = self.upload(blob, data)?;
        Ok(put.written && put.verified)
    }

    pub(super) fn upload(&self, blob: &super::manifest::Blob, data: Bytes) -> Result<PutOutcome> {
        self.upload_body(blob, &data)
    }

    pub(super) fn upload_body(
        &self,
        blob: &super::manifest::Blob,
        data: &impl PutBody,
    ) -> Result<PutOutcome> {
        ensure!(blob.bytes == data.len() as u64, "incorrect upload length");
        let checksum = if self.publication.put_checksum && self.remote() {
            Some(STANDARD.encode(super::wire::raw::<32>(&blob.digest)?))
        } else {
            None
        };
        self.put_inner(
            &blob.name,
            data,
            None,
            checksum.as_deref(),
            !self.optimistic_write,
        )
    }

    fn put_inner(
        &self,
        key: &str,
        bytes: &impl PutBody,
        expected: Option<&str>,
        checksum: Option<&str>,
        sync_local: bool,
    ) -> Result<PutOutcome> {
        let route = super::graph_mvcc::is_route(key);
        let mutable = key == HEAD || route;
        ensure!(valid_key(key) && (mutable || expected.is_none()));
        if mutable {
            ensure!(
                expected.is_none_or(|tag| !tag.starts_with('\0')),
                "invalid HEAD validator"
            );
        }
        let mut outcome = PutOutcome::default();
        let len = bytes.len() as u64;
        self.count(|s| {
            s.writes += 1;
            s.head_puts += u64::from(key == HEAD);
            if self.remote() {
                s.puts += 1;
                s.put_bytes += len;
            }
        });
        let ok = match &self.storage {
            Medium::Disk(dir) => {
                let mut file = Builder::new()
                    .prefix(".tx-stage-")
                    .rand_bytes(16)
                    .tempfile_in(dir)?;
                bytes.write_to(file.as_file_mut())?;
                if sync_local {
                    file.as_file().sync_all()?;
                }
                if mutable {
                    let lock = lock_file(dir, ".tx-publish")?;
                    lock.lock()?;
                    let old = disk_read(
                        &dir.join(key),
                        if route {
                            super::graph_mvcc::ROUTE_LIMIT
                        } else {
                            4096
                        },
                    )?
                    .map(|b| sha(&b));
                    if old.as_deref() != expected {
                        return Ok(outcome);
                    }
                    file.persist(dir.join(key))?;
                    if sync_local {
                        File::open(dir)?.sync_all()?;
                    }
                } else {
                    match file.persist_noclobber(dir.join(key)) {
                        Err(e)
                            if (super::graph_keys::is_key(key) || matches_key(key, DATA))
                                && e.error.kind() == std::io::ErrorKind::AlreadyExists =>
                        {
                            return Ok(outcome);
                        }
                        result => {
                            result?;
                        }
                    }
                    if sync_local {
                        File::open(dir)?.sync_all()?;
                    }
                }
                true
            }
            Medium::S3(s) => {
                let builder = s.signed_request(Method::PUT, key, "", checksum)?;
                let builder = if let Some(etag) = expected {
                    builder.header(header::IF_MATCH, etag)
                } else {
                    builder.header(header::IF_NONE_MATCH, "*")
                };
                // Only a create-only immutable upload can retry an explicit
                // Not Implemented. Never weaken or repeat a HEAD write.
                let r = send(builder.body(bytes.http_body()?))?;
                match r.status().as_u16() {
                    200 | 201 | 204 => {
                        if let Some(want) = checksum {
                            let mut values = r.headers().get_all("x-amz-checksum-sha256").iter();
                            if let Some(got) = values.next() {
                                ensure!(
                                    got.as_bytes() == want.as_bytes() && values.next().is_none(),
                                    "invalid S3 checksum acknowledgement"
                                );
                                outcome.verified = true;
                            }
                        }
                        // A successful PUT needs no second acknowledgement.
                        // A missing or unusable validator just prevents reuse.
                        if route || (key == HEAD && self.reuse_writer_head) {
                            outcome.head_tag = head_tag(s, r.headers()).ok().filter(|tag| {
                                !matches!(tag.as_str(), "\"\"" | "\"*\"")
                                    && Some(tag.as_str()) != expected
                            });
                        }
                        true
                    }
                    501 if expected.is_none() && key != HEAD && checksum.is_some() => {
                        drop(r);
                        return self.put_inner(key, bytes, None, None, sync_local);
                    }
                    409 | 412 => false,
                    status => bail!("conditional PUT HTTP {status}"),
                }
            }
        };
        if ok {
            self.count(|s| {
                s.written_bytes += len;
                if key.starts_with(DATA) {
                    s.data_written_bytes += len;
                }
            })
        }
        outcome.written = ok;
        Ok(outcome)
    }
    pub fn remove(&self, key: &str) -> Result<()> {
        ensure!(valid_key(key));
        match &self.storage {
            Medium::Disk(dir) => match fs::remove_file(dir.join(key)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                v => v?,
            },
            Medium::S3(s) => {
                let r = send(s.request(Method::DELETE, key, "")?)?;
                ensure!(
                    r.status() == 204 || r.status() == 200,
                    "DELETE HTTP {}",
                    r.status()
                );
            }
        }
        self.count(|s| s.deletes += 1);
        Ok(())
    }
    pub fn list(&self, filter: &str) -> Result<Vec<String>> {
        let mut names = Vec::new();
        self.inventory(filter, false, |k, _, _| names.push(k.to_owned()))?;
        Ok(names)
    }

    // A single S3 ListObjectsV2 response is one observation. A paged
    // traversal or readdir is not. For append-only keys compare two passes.
    pub(super) fn observed_keys(&self, filter: &str) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let single =
            self.inventory_pass(filter, false, None, |k, _, _| names.push(k.to_owned()))?;
        if !single {
            let mut again = self.list(filter)?;
            names.sort_unstable();
            again.sort_unstable();
            ensure!(names == again, super::Conflict);
        }
        Ok(names)
    }

    /// GC only needs names. Dashboard inventory also uses size and mtime
    /// returned by LIST, without issuing a HEAD request per object.
    pub(super) fn inventory(
        &self,
        filter: &str,
        details: bool,
        visit: impl FnMut(&str, u64, i64),
    ) -> Result<()> {
        self.inventory_pass(filter, details, None, visit)
            .map(|_| ())
    }

    // A single ListObjectsV2 page can validate the cached HEAD and
    // discover immutable keys in one observation. Never use a partial page.
    pub(super) fn revision_page(
        &self,
        prefix: &str,
        max_keys: Option<usize>,
    ) -> Result<RevisionPage> {
        let mut page = RevisionPage {
            max_keys,
            ..Default::default()
        };
        let mut names = Vec::new();
        if self.inventory_pass(prefix, false, Some(&mut page), |name, _, _| {
            names.push(name.to_owned())
        })? {
            page.names = Some(names);
        }
        Ok(page)
    }
    fn inventory_pass(
        &self,
        filter: &str,
        details: bool,
        mut revision: Option<&mut RevisionPage>,
        mut visit: impl FnMut(&str, u64, i64),
    ) -> Result<bool> {
        match &self.storage {
            Medium::Disk(dir) => {
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    if let Some(k) = name
                        .to_str()
                        .filter(|k| k.starts_with(filter) && valid_key(k))
                    {
                        if details {
                            let meta = match entry.metadata() {
                                Ok(m) => m,
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                                Err(e) => return Err(e.into()),
                            };
                            visit(
                                k,
                                meta.len(),
                                chrono::DateTime::<chrono::Utc>::from(meta.modified()?)
                                    .timestamp_millis(),
                            );
                        } else {
                            visit(k, 0, 0)
                        }
                    }
                }
                Ok(false)
            }
            Medium::S3(s) => {
                #[derive(Deserialize)]
                #[serde(rename_all = "PascalCase")]
                struct Page {
                    #[serde(default)]
                    contents: Vec<Item>,
                    is_truncated: bool,
                    next_continuation_token: Option<String>,
                }
                #[derive(Deserialize)]
                struct Item {
                    #[serde(rename = "Key")]
                    key: String,
                    #[serde(rename = "Size")]
                    size: Option<u64>,
                    #[serde(rename = "ETag")]
                    etag: Option<String>,
                    #[serde(rename = "LastModified")]
                    modified: Option<String>,
                }
                let mut next = String::new();
                let limit = revision
                    .as_ref()
                    .and_then(|r| r.max_keys)
                    .map(|n| format!("max-keys={n}&"))
                    .unwrap_or_default();
                for _ in 0..1000 {
                    let q = format!(
                        "{next}list-type=2&{limit}prefix={}{}",
                        s.prefix.replace('/', "%2F"),
                        filter
                    );
                    self.count(|io| {
                        io.lists += 1;
                        io.gets += 1
                    });
                    let request = s.request(Method::GET, "", &q)?;
                    let start = revision.as_ref().map(|_| Instant::now());
                    let r = send(request)?;
                    let headers = start.map(|t| (t.elapsed(), Instant::now()));
                    ensure!(r.status() == 200, "LIST HTTP {}", r.status());
                    let mut body = Vec::new();
                    r.take(4 << 20).read_to_end(&mut body)?;
                    self.count(|io| io.read_bytes += body.len() as u64);
                    let page: Page = quick_xml::de::from_reader(body.as_slice())?;
                    if let (Some(stats), Some((latency, since_headers))) =
                        (revision.as_mut(), headers)
                    {
                        stats.latency = latency;
                        stats.transfer_and_decode = since_headers.elapsed();
                        stats.bytes = body.len();
                        stats.keys = page.contents.len();
                        stats.graph_keys = page
                            .contents
                            .iter()
                            .filter(|item| {
                                item.key
                                    .strip_prefix(&s.prefix)
                                    .is_some_and(|k| k.starts_with("tx-g"))
                            })
                            .count();
                        if page.is_truncated {
                            return Ok(false);
                        }
                    }
                    for item in page.contents {
                        let key = item.key.strip_prefix(&s.prefix).context("unexpected key")?;
                        if key == HEAD
                            && let Some(stats) = revision.as_mut()
                            && let Some(value) = item.etag.as_deref()
                        {
                            ensure!(stats.tag.is_empty(), "duplicate HEAD in inventory");
                            if let Ok(parsed) = s.if_match.value(value) {
                                stats.tag = parsed.to_owned();
                            }
                        }
                        ensure!(key.starts_with(filter));
                        if valid_key(key) {
                            if details {
                                let time = chrono::DateTime::parse_from_rfc3339(
                                    &item.modified.context("missing object time")?,
                                )?;
                                visit(
                                    key,
                                    item.size.context("missing size")?,
                                    time.timestamp_millis(),
                                )
                            } else {
                                visit(key, 0, 0)
                            }
                        }
                    }
                    if !page.is_truncated {
                        return Ok(next.is_empty());
                    }
                    let token = page
                        .next_continuation_token
                        .context("missing continuation token")?;
                    let encoded: String = token
                        .bytes()
                        .map(|b| {
                            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                                (b as char).to_string()
                            } else {
                                format!("%{b:02X}")
                            }
                        })
                        .collect();
                    next = format!("continuation-token={encoded}&");
                }
                bail!("inventory too large")
            }
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn only_live_leases_block_gc_with_duplicate_descriptors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = super::Database::local(dir.path())?;
    db.update("base", "INSERT DATA { <urn:s> <urn:p> 1 }")?;
    let first = db.0.lease()?;
    // A concurrent process launch can temporarily duplicate the open file.
    let duplicate = first.reader_lock.as_ref().unwrap().try_clone()?;
    let second = db.snapshot(None)?;
    assert!(db.gc(1).is_err());
    drop(first);
    assert!(db.gc(1).is_err());
    drop(second);
    db.gc(1)?;
    drop(duplicate);
    Ok(())
}

impl Shared {
    pub fn remote(&self) -> bool {
        matches!(self.storage, Medium::S3(_))
    }
}
