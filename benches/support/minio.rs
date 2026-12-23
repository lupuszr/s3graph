use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use reqwest::{
    Method,
    blocking::{Body, RequestBuilder, Response},
    header,
};
use s3graph::{
    format::object,
    s3::S3,
    writer::{Anchor, load_catalog},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};
const BENCH_ENDPOINT: &str = "https://127.0.0.1:9000";
const RECEIPT: &str = "minio.receipt";
fn hash(b: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(b))
}
fn send(r: RequestBuilder) -> Result<Response> {
    r.send().map_err(|e| {
        anyhow::anyhow!(
            "S3 transport error (connect={}, timeout={})",
            e.is_connect(),
            e.is_timeout()
        )
    })
}
#[derive(Serialize, Deserialize)]
struct Receipt {
    bucket_hash: String,
    #[serde(default)]
    endpoint: Option<String>,
    nonce: String,
    count: usize,
    anchor: String,
}
pub fn backend() -> Result<&'static str> {
    let endpoint = env::var("AWS_ENDPOINT_URL_S3")?;
    if env::var_os("S3GRAPH_RUSTFS").is_some() {
        let url = reqwest::Url::parse(&endpoint)?;
        ensure!(
            url.port().is_some_and(|p| p >= 1024
                && p != 9000
                && endpoint == format!("https://127.0.0.1:{p}")),
            "RustFS must use a separate HTTPS loopback port"
        );
        Ok("rustfs")
    } else {
        ensure!(
            endpoint == BENCH_ENDPOINT,
            "only HTTPS loopback MinIO allowed"
        );
        Ok("minio")
    }
}
/// Reject mislabeled runs before the first request. The endpoint is
/// independently restricted to the corresponding HTTPS loopback address.
pub fn require_backend(requested: &str) -> Result<&'static str> {
    let actual = backend()?;
    ensure!(
        requested == actual,
        "benchmark backend and endpoint disagree"
    );
    Ok(actual)
}

pub struct LocalS3 {
    pub s3: S3,
    bucket: String,
    prefix: String,
}
impl LocalS3 {
    pub(crate) fn config(nonce: &str) -> Result<Self> {
        backend()?;
        ensure!(
            nonce.len() == 32 && nonce.bytes().all(|x| x.is_ascii_hexdigit()),
            "invalid receipt nonce"
        );
        let bucket = env::var("RFC226_BUCKET")?;
        let prefix = format!("bench/rfc226/{nonce}/s3graph/");
        Ok(Self {
            s3: S3::from_env(bucket.clone(), prefix.clone())?,
            bucket,
            prefix,
        })
    }
    pub fn open(dir: &Path) -> Result<Self> {
        let r: Receipt = serde_json::from_slice(&fs::read(dir.join(RECEIPT))?)?;
        let s = Self::config(&r.nonce)?;
        ensure!(
            r.endpoint.as_deref().unwrap_or(BENCH_ENDPOINT) == env::var("AWS_ENDPOINT_URL_S3")?
                && r.bucket_hash == hash(&s.bucket)
                && r.anchor == hash(fs::read(dir.join("pin.json"))?),
            "wrong receipt"
        );
        Ok(s)
    }
    pub(crate) fn inventory(&self) -> Result<BTreeMap<String, u64>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct List {
            #[serde(default)]
            contents: Vec<Item>,
            is_truncated: bool,
            next_continuation_token: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Item {
            key: String,
            size: u64,
        }
        let mut v = BTreeMap::new();
        let mut cont = String::new();
        for _ in 0..100 {
            let query = format!(
                "{cont}list-type=2&prefix={}",
                self.prefix.replace('/', "%2F")
            );
            let r = send(self.s3.request(Method::GET, "", &query)?)?;
            ensure!(r.status() == 200, "LIST HTTP {}", r.status());
            let list: List = quick_xml::de::from_reader(std::io::BufReader::new(r.take(4 << 20)))?;
            for item in list.contents {
                let name = item
                    .key
                    .strip_prefix(&self.prefix)
                    .context("unexpected key")?;
                ensure!(v.insert(name.to_owned(), item.size).is_none())
            }
            if !list.is_truncated {
                return Ok(v);
            }
            let token = list
                .next_continuation_token
                .context("missing continuation token")?;
            let encoded: String = token
                .bytes()
                .map(|x| {
                    if x.is_ascii_alphanumeric() || b"-._~".contains(&x) {
                        (x as char).to_string()
                    } else {
                        format!("%{x:02X}")
                    }
                })
                .collect();
            cont = format!("continuation-token={encoded}&");
        }
        anyhow::bail!("inventory too large")
    }
    pub(crate) fn unversioned(&self) -> Result<()> {
        let r = send(self.s3.request(Method::GET, "", "versioning=")?)?;
        ensure!(r.status() == 200, "versioning check HTTP {}", r.status());
        #[derive(Deserialize)]
        struct Version {
            #[serde(rename = "Status")]
            status: Option<String>,
        }
        let state: Version = quick_xml::de::from_reader(std::io::BufReader::new(r.take(1 << 16)))?;
        ensure!(
            state.status.is_none(),
            "requires a non-versioned benchmark bucket"
        );
        Ok(())
    }
}
pub fn stage(dir: &Path, cleanup: bool) -> Result<()> {
    let raw = fs::read(dir.join("pin.json"))?;
    let pin: Anchor = serde_json::from_slice(&raw)?;
    let cat = load_catalog(&fs::read(dir.join("catalog.z"))?, &pin)?;
    let mut expected: BTreeMap<_, _> = cat
        .object_sizes()
        .enumerate()
        .map(|(i, size)| (object(i), size))
        .collect();
    expected.insert("catalog.z".into(), pin.bytes);
    drop(cat);
    let receipt = dir.join(RECEIPT);
    if !cleanup {
        let nonce = hex::encode(rand::random::<[u8; 16]>());
        let s = LocalS3::config(&nonce)?;
        s.unversioned()?;
        ensure!(s.inventory()?.is_empty());
        let r = Receipt {
            nonce,
            bucket_hash: hash(&s.bucket),
            endpoint: Some(env::var("AWS_ENDPOINT_URL_S3")?),
            count: expected.len(),
            anchor: hash(&raw),
        };
        File::create_new(&receipt)?.write_all(&serde_json::to_vec(&r)?)?;
    }
    let s = LocalS3::open(dir)?;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(12).build()?;
    if cleanup {
        s.unversioned()?;
        let found = s.inventory()?;
        ensure!(
            found.iter().all(|(k, n)| expected.get(k) == Some(n)),
            "unexpected object in receipt scope"
        );
        pool.install(|| {
            found.par_iter().try_for_each(|(name, _)| -> Result<()> {
                let r = send(s.s3.request(Method::DELETE, name, "")?)?;
                ensure!(r.status() == 204, "DELETE HTTP {}", r.status());
                Ok(())
            })
        })?;
        ensure!(s.inventory()?.is_empty());
        fs::remove_file(receipt)?;
        println!(
            "{}",
            serde_json::json!({"deleted":found.len(),"remaining":0})
        );
    } else {
        let upload = |name: &str, n: u64| -> Result<()> {
            let f = File::open(dir.join(name))?;
            ensure!(f.metadata()?.len() == n);
            let r = send(
                s.s3.request(Method::PUT, name, "")?
                    .header(header::IF_NONE_MATCH, "*")
                    .body(Body::sized(f, n)),
            )?;
            ensure!(r.status() == 200, "PUT HTTP {}", r.status());
            Ok(())
        };
        pool.install(|| {
            expected
                .par_iter()
                .filter(|(k, _)| *k != "catalog.z")
                .try_for_each(|(k, n)| upload(k, *n))
        })?;
        upload("catalog.z", pin.bytes)?;
        ensure!(s.inventory()? == expected, "local S3 inventory mismatch");
        println!(
            "{}",
            serde_json::json!({"staged":expected.len(),"bytes":expected.values().sum::<u64>()})
        );
    }
    Ok(())
}
