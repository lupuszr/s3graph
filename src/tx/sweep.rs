//! Idempotent physical deletion of keys already proved unreachable.
//! Logical receipt IDs, HEAD and live pin registrations are never batch targets.
use super::backend::{Backend, DATA, Medium, PACK, VERSION, valid_key};
use crate::s3::send;
use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use md5::{Digest, Md5};
use rayon::prelude::*;
use reqwest::Method;
use serde::Deserialize;
use std::{collections::HashSet, io::Read};

#[derive(Deserialize)]
struct Deleted {
    #[serde(rename = "Key")]
    key: String,
}
#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "Deleted", default)]
    deleted: Vec<Deleted>,
    #[serde(rename = "Error", default)]
    errors: Vec<serde::de::IgnoredAny>,
}

// A 200 status may still contain individual errors. Require a complete,
// unique acknowledgement, including for retries of already deleted keys.
fn verify(raw: &[u8], prefix: &str, keys: &[String]) -> Result<()> {
    let result: Reply = quick_xml::de::from_reader(raw)?;
    ensure!(
        result.errors.is_empty(),
        "S3 rejected one or more GC deletions"
    );
    let mut remaining: HashSet<_> = keys.iter().map(String::as_str).collect();
    for row in result.deleted {
        ensure!(
            row.key
                .strip_prefix(prefix)
                .is_some_and(|k| remaining.remove(k)),
            "unexpected S3 deletion acknowledgement"
        );
    }
    ensure!(
        remaining.is_empty(),
        "incomplete S3 deletion acknowledgement"
    );
    Ok(())
}

fn sweepable(k: &str) -> bool {
    valid_key(k)
        && !k.starts_with(super::graph_keys::SWEEP_PAGE)
        && ([DATA, VERSION, PACK, "tx-gc-", "tx-gp-"]
            .iter()
            .any(|p| k.starts_with(p))
            || k.strip_prefix("tx-gi-")
                .is_some_and(|suffix| matches!(suffix.len(), 112 | 114)))
}

impl Backend {
    pub(super) fn sweep(&self, keys: &[String]) -> Result<()> {
        ensure!(keys.iter().all(|k| sweepable(k)), "unsafe sweep target");
        for chunk in keys.chunks(1000) {
            self.check_epoch()?;
            if let Medium::S3(s) = &self.storage
                && chunk.len() > 1
            {
                // Prefix and wire key validation allow only XML-safe ASCII.
                let mut xml =
                    String::from("<Delete xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">");
                for key in chunk {
                    xml.push_str("<Object><Key>");
                    xml.push_str(&s.prefix);
                    xml.push_str(key);
                    xml.push_str("</Key></Object>");
                }
                xml.push_str("</Delete>");
                let md5 = STANDARD.encode(Md5::digest(xml.as_bytes()));
                let request = s
                    .request(Method::POST, "", "delete=")?
                    .header("Content-MD5", md5)
                    .header("Content-Type", "application/xml")
                    .body(xml);
                let response = send(request)?;
                match response.status().as_u16() {
                    200 => {
                        let mut raw = Vec::new();
                        response.take(4 << 20).read_to_end(&mut raw)?;
                        verify(&raw, &s.prefix, chunk)?;
                        self.count(|io| io.deletes += chunk.len() as u64);
                    }
                    405 | 501 => {
                        for batch in chunk.chunks(8) {
                            batch.par_iter().try_for_each(|k| self.remove(k))?;
                        }
                    }
                    code => anyhow::bail!("S3 DeleteObjects HTTP {code}"),
                }
            } else {
                for key in chunk {
                    self.remove(key)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_sweep_control_records_or_logical_receipts() {
        assert!(!sweepable("HEAD"));
        for (prefix, n) in [
            ("tx-pin-", 32),
            ("tx-gh-", 16),
            ("tx-gf-", 16),
            (super::super::graph_keys::SWEEP_PAGE, 16),
            ("tx-gi-", 128),
            ("tx-gi-", 130),
            ("tx-gr-", 80),
        ] {
            assert!(!sweepable(&format!("{prefix}{}", "a".repeat(n))));
        }
    }
    #[test]
    fn validates_each_delete_and_the_entire_prefix() {
        let keys = ["a".into(), "b".into()];
        let reply = |last: &str| {
            format!("<DeleteResult><Deleted><Key>db/b</Key></Deleted>{last}</DeleteResult>")
        };
        let ok = "<Deleted><Key>db/a</Key></Deleted>";
        assert!(verify(reply(ok).as_bytes(), "db/", &keys).is_ok());
        for bad in [
            String::new(),
            ok.replace("db/a", "db/b"),
            ok.replace("db/", "other/"),
            format!("{ok}<Error><Key>db/b</Key></Error>"),
        ] {
            assert!(verify(reply(&bad).as_bytes(), "db/", &keys).is_err());
        }
    }
}
