//! Configurable path-style HTTPS S3 client.
use crate::store::{self, Store};
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::{
    Method,
    blocking::{Client, RequestBuilder, Response},
    header,
};
use sha2::{Digest, Sha256};
use std::{env, ffi::OsStr, fs, time::Duration};

#[derive(Clone, Copy)]
pub(crate) enum IfMatch {
    Verbatim,
    Unquoted,
}
impl IfMatch {
    fn parse(value: Option<&OsStr>) -> Result<Self> {
        match value {
            None => Ok(Self::Verbatim),
            Some(v) if v == "verbatim" => Ok(Self::Verbatim),
            Some(v) if v == "unquoted" => Ok(Self::Unquoted),
            _ => bail!("S3GRAPH_S3_IF_MATCH must be verbatim or unquoted"),
        }
    }

    /// A single validator for replacing HEAD. Some Ceph RGW versions compare
    /// If-Match literally against the stored bare tag. Never infer this from
    /// a failed precondition or turn a quoted opaque value into a wildcard/list.
    pub(crate) fn value(self, etag: &str) -> Result<&str> {
        let quoted = etag.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
        if let (Self::Verbatim, Some(inner)) = (self, quoted) {
            ensure!(
                inner.bytes().all(|b| b.is_ascii_graphic() && b != b'"'),
                "invalid HEAD ETag"
            );
            return Ok(etag);
        }
        // Preserve case and the full multipart suffix. Only a single safe
        // token may travel without quotes, including tags already sent bare.
        let bare = quoted.unwrap_or(etag);
        ensure!(
            !bare.is_empty()
                && bare
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)),
            "unsafe unquoted HEAD ETag"
        );
        Ok(bare)
    }
}

fn hash(b: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(b))
}
fn mac(key: &[u8], s: &str) -> Vec<u8> {
    let mut h = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    h.update(s.as_bytes());
    h.finalize().into_bytes().to_vec()
}
pub(crate) fn send(r: RequestBuilder) -> Result<Response> {
    r.send().map_err(|e| {
        anyhow::anyhow!(
            "S3 transport error (connect={}, timeout={})",
            e.is_connect(),
            e.is_timeout()
        )
    })
}
#[derive(Clone)]
pub struct S3 {
    host: String,
    endpoint: String,
    client: Client,
    access: String,
    secret: String,
    region: String,
    bucket: String,
    pub(crate) prefix: String,
    pub(crate) if_match: IfMatch,
}
impl S3 {
    /// Read the HTTPS S3 configuration. Transactional HEAD replacements use
    /// the GET ETag verbatim unless S3GRAPH_S3_IF_MATCH=unquoted is set.
    pub fn from_env(bucket: String, prefix: String) -> Result<Self> {
        let endpoint = env::var("AWS_ENDPOINT_URL_S3")?;
        let if_match = IfMatch::parse(env::var_os("S3GRAPH_S3_IF_MATCH").as_deref())?;
        let uri = reqwest::Url::parse(&endpoint)?;
        ensure!(
            uri.scheme() == "https"
                && uri.path() == "/"
                && uri.username().is_empty()
                && uri.password().is_none()
                && uri.query().is_none()
                && uri.fragment().is_none(),
            "expected HTTPS origin"
        );
        let endpoint = uri.origin().ascii_serialization();
        let host = endpoint
            .strip_prefix("https://")
            .context("invalid HTTPS authority")?
            .to_owned();
        ensure!(
            prefix.is_empty()
                || (prefix.ends_with('/')
                    && prefix
                        .bytes()
                        .all(|x| x.is_ascii_alphanumeric() || b"-._~/".contains(&x))
                    && prefix.split('/').all(|s| !matches!(s, "." | "..")))
        );
        ensure!(
            !bucket.is_empty()
                && bucket
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
                && !matches!(bucket.as_str(), "." | "..")
        );

        let client = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(90));
        let client = if let Some(path) = env::var_os("AWS_CA_BUNDLE") {
            client.tls_certs_only(reqwest::Certificate::from_pem_bundle(&fs::read(path)?)?)
        } else {
            client
        }
        .build()?;
        Ok(Self {
            host,
            endpoint,
            client,
            access: env::var("AWS_ACCESS_KEY_ID")?,
            secret: env::var("AWS_SECRET_ACCESS_KEY")?,
            region: env::var("AWS_DEFAULT_REGION")?,
            bucket,
            prefix,
            if_match,
        })
    }
    pub fn request(&self, method: Method, name: &str, query: &str) -> Result<RequestBuilder> {
        self.signed_request(method, name, query, None)
    }
    pub(crate) fn signed_request(
        &self,
        method: Method,
        name: &str,
        query: &str,
        checksum: Option<&str>,
    ) -> Result<RequestBuilder> {
        ensure!(
            name.is_empty()
                || name == "catalog.z"
                || name == crate::reader::persistent::OBJECT
                || crate::tx::valid_key(name)
                || name
                    .strip_suffix(".bin")
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|x| x.is_ascii_digit()))
        );
        let now = Utc::now();
        let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = &stamp[..8];
        let mut uri = format!("/{}", self.bucket);
        if !name.is_empty() {
            uri.push('/');
            uri.push_str(&self.prefix);
            uri.push_str(name)
        }
        let body = if method == Method::PUT || method == Method::POST {
            "UNSIGNED-PAYLOAD".to_owned()
        } else {
            hash([])
        };
        let (signed, checksum_header) = if let Some(value) = checksum {
            ensure!(method == Method::PUT);
            (
                "host;x-amz-checksum-sha256;x-amz-content-sha256;x-amz-date",
                format!("x-amz-checksum-sha256:{value}\n"),
            )
        } else {
            ("host;x-amz-content-sha256;x-amz-date", String::new())
        };
        let host = &self.host;
        let req = format!(
            "{method}\n{uri}\n{query}\nhost:{host}\n{checksum_header}x-amz-content-sha256:{body}\nx-amz-date:{stamp}\n\n{signed}\n{body}"
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let msg = format!("AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}", hash(req));
        let k = mac(format!("AWS4{}", self.secret).as_bytes(), date);
        let k = mac(&mac(&mac(&k, &self.region), "s3"), "aws4_request");
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
            self.access,
            hex::encode(mac(&k, &msg))
        );
        let mut value = header::HeaderValue::from_str(&auth)?;
        value.set_sensitive(true);
        let mut url = format!("{}{uri}", self.endpoint);
        if !query.is_empty() {
            url.push('?');
            url.push_str(query)
        }
        let req = self
            .client
            .request(method, url)
            .header("x-amz-date", stamp)
            .header("x-amz-content-sha256", body)
            .header(header::AUTHORIZATION, value);
        Ok(if let Some(value) = checksum {
            req.header("x-amz-checksum-sha256", value)
        } else {
            req
        })
    }
}
impl Store for S3 {
    fn remote(&self) -> bool {
        true
    }
    fn get(&self, name: &str, off: u64, n: usize, total: u64) -> Result<Bytes> {
        store::validate(off, n, total)?;
        let interval = format!("{off}-{}", off + n as u64 - 1);
        let r = send(
            self.request(Method::GET, name, "")?
                .header(header::RANGE, format!("bytes={interval}")),
        )?;
        validate_response(
            r.status().as_u16(),
            r.content_length(),
            r.headers()
                .get(header::CONTENT_RANGE)
                .and_then(|h| h.to_str().ok()),
            &interval,
            n,
            total,
        )?;
        let b = r.bytes().map_err(|_| anyhow::anyhow!("short S3 read"))?;
        ensure!(b.len() == n);
        Ok(b)
    }
}

fn validate_response(
    status: u16,
    length: Option<u64>,
    range: Option<&str>,
    interval: &str,
    n: usize,
    total: u64,
) -> Result<()> {
    ensure!(
        status == 206
            && length == Some(n as u64)
            && range.is_some_and(|h| h == format!("bytes {interval}/{total}")),
        "unexpected S3 range HTTP {status}"
    );
    Ok(())
}
#[cfg(test)]
mod conditional_tests;

#[cfg(test)]
mod tests {
    use super::validate_response;
    #[test]
    fn exact_response_required() {
        let check = |status, len, range| validate_response(status, len, range, "7-10", 4, 100);
        assert!(check(206, Some(4), Some("bytes 7-10/100")).is_ok());
        for (status, len, range) in [
            (200, Some(4), Some("bytes 7-10/100")),
            (206, Some(5), Some("bytes 7-10/100")),
            (206, None, Some("bytes 7-10/100")),
            (206, Some(4), None),
            (206, Some(4), Some("bytes 8-11/100")),
            (206, Some(4), Some("bytes 7-10/101")),
        ] {
            assert!(check(status, len, range).is_err());
        }
    }
}
