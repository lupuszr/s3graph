//! Serial single-client S3 requests on private, synthetic fixtures.
//! The eight operations inside a round approximate a small publication.
//! No database is opened and no actual HEAD is replaced.
use super::minio::{self, LocalS3};
use anyhow::{Context, Result, ensure};
use reqwest::{
    Method,
    blocking::{RequestBuilder, Response},
    header,
};
use s3graph::{s3::S3, store::Store};
use serde_json::json;
use std::time::Instant;

fn send(request: RequestBuilder) -> Result<Response> {
    let response = request
        .send()
        .map_err(|_| anyhow::anyhow!("S3 probe transport error"))?;
    ensure!(
        response.status().is_success(),
        "probe HTTP {}",
        response.status()
    );
    Ok(response)
}
fn create(s: &S3, key: &str, body: &[u8]) -> Result<()> {
    send(
        s.request(Method::PUT, key, "")?
            .header(header::IF_NONE_MATCH, "*")
            .body(body.to_owned()),
    )?;
    Ok(())
}
fn get(s: &S3, key: &str, expected: &[u8]) -> Result<header::HeaderValue> {
    let response = send(s.request(Method::GET, key, "")?)?;
    let tag = response
        .headers()
        .get(header::ETAG)
        .context("missing ETag")?
        .clone();
    let body = response
        .bytes()
        .map_err(|_| anyhow::anyhow!("short response"))?;
    ensure!(expected == body.as_ref());
    Ok(tag)
}
fn remove(s: &S3, key: &str) -> Result<()> {
    send(s.request(Method::DELETE, key, "")?)?;
    Ok(())
}
fn roundtrip(backend: &str, s: &S3) -> Result<()> {
    let mut head = [0u8; 96];
    create(s, "HEAD", &head)?;
    let large = format!("tx-data-{:032x}", 0);
    let buf = vec![71u8; 128 << 10];
    create(s, &large, &buf)?;
    for i in 1..=28u8 {
        let pin = format!("tx-pin-{i:032x}");
        let data = format!("tx-data-{i:032x}");
        let version = format!("tx-version-{i:032x}");
        let control = format!("tx-data-{:032x}", u16::from(i) + 256);
        let payload = [i; 668];
        let pack = vec![i; 23_200];
        let mut us = serde_json::Map::new();
        let mut mark = |label: &str, start: Instant| {
            us.insert(label.to_owned(), json!(start.elapsed().as_micros()));
        };
        let sequence = Instant::now();
        create(s, &pin, b"active")?;
        mark("pin_put", sequence);
        let t = Instant::now();
        let etag = get(s, "HEAD", &head)?;
        mark("head_get", t);
        let t = Instant::now();
        create(s, &data, &payload)?;
        mark("data_put", t);
        let t = Instant::now();
        get(s, &data, &payload)?;
        mark("data_get", t);
        let t = Instant::now();
        create(s, &version, &pack)?;
        mark("version_put", t);
        let t = Instant::now();
        get(s, &version, &pack)?;
        mark("version_get", t);
        head[0] = i;
        let t = Instant::now();
        send(
            s.request(Method::PUT, "HEAD", "")?
                .header(header::IF_MATCH, etag)
                .body(head.to_vec()),
        )?;
        mark("head_replace", t);
        let t = Instant::now();
        remove(s, &pin)?;
        mark("pin_delete", t);
        let total = sequence.elapsed().as_micros();

        // Same payload on a distinct synthetic key with no precondition.
        let t = Instant::now();
        send(s.request(Method::PUT, &control, "")?.body(payload.to_vec()))?;
        mark("plain_put", t);
        get(s, &control, &payload)?;
        let t = Instant::now();
        let slice = s.get(&large, 1024, 16384, buf.len() as u64)?;
        mark("range_get", t);
        ensure!(slice.as_ref() == &buf[1024..1024 + 16384]);
        if i > 3 {
            println!(
                "{}",
                json!({"backend":backend,"trial":i-3,"sequence_us":total,"us":us})
            );
        }
    }
    get(s, "HEAD", &head)?;
    Ok(())
}
/// Hold the number of keys constant when increasing the transfer 100x.
/// Alternate the order in each pair and verify every byte outside PUT timing.
fn sizes(backend: &str, s: &S3) -> Result<()> {
    use rand::{RngCore, SeedableRng};
    const SMALL: usize = 16_273;
    let mut body = vec![0; 100 * SMALL];
    rand::rngs::StdRng::seed_from_u64(226).fill_bytes(&mut body);
    for i in 0..28 {
        let mut lengths = [SMALL, body.len()];
        if i % 2 != 0 {
            lengths.reverse();
        }
        for len in lengths {
            let key = format!("tx-data-{:032x}", i * 2 + usize::from(len == SMALL));
            let payload = &body[..len];
            let t = Instant::now();
            create(s, &key, payload)?;
            let put = t.elapsed().as_micros();
            let t = Instant::now();
            get(s, &key, payload)?;
            let read = t.elapsed().as_micros();
            if i >= 3 {
                println!(
                    "{}",
                    json!({"backend":backend,"trial":i-2,"bytes":len,"put_us":put,"get_us":read})
                );
            }
        }
    }
    Ok(())
}

pub fn run(requested: &str, size_probe: bool) -> Result<()> {
    let backend = minio::require_backend(requested)?;
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let admin = LocalS3::config(&nonce)?;
    admin.unversioned()?;
    ensure!(admin.inventory()?.is_empty());
    let result = if size_probe {
        sizes(backend, &admin.s3)
    } else {
        roundtrip(backend, &admin.s3)
    };
    for key in admin.inventory()?.keys() {
        ensure!(key == "HEAD" || key.starts_with("tx-"));
        remove(&admin.s3, key)?;
    }
    ensure!(admin.inventory()?.is_empty());
    eprintln!("probe: verified empty");
    result
}
