//! Exercise the real blocking client and publication paths against loopback.
//! Only the test client uses HTTP and synthetic credentials.
use super::{Client, Duration, IfMatch, S3, hash};
use crate::tx::{Conflict, Database, GroupUpdate, RequestError};
use anyhow::Result;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::runtime::Runtime;

const ADD: &str = "INSERT DATA { <urn:a> <urn:p> 1 }";
const OTHER: &str = "INSERT DATA { <urn:b> <urn:p> 2 }";

#[test]
fn one_strong_validator_only() -> Result<()> {
    let default = IfMatch::parse(None)?;
    let compat = IfMatch::parse(Some("unquoted".as_ref()))?;
    assert!(IfMatch::parse(Some("auto".as_ref())).is_err());
    for tag in ["Ab3", "Ab3-17", "opaque.token_1"] {
        let quoted = format!("\"{tag}\"");
        assert_eq!(default.value(&quoted)?, quoted);
        assert_eq!(compat.value(&quoted)?, tag);
        assert_eq!(compat.value(tag)?, tag);
        assert_eq!(default.value(tag)?, tag);
    }
    for tag in [r#""*""#, r#""a,b""#, r#""""#, r#""x/y+z=""#] {
        assert_eq!(default.value(tag)?, tag);
        assert!(compat.value(tag).is_err());
    }
    for tag in [
        "",
        "*",
        "a,b",
        " * ",
        "W/\"weak\"",
        "\"a\", \"b\"",
        "\"a b\"",
        "\"a",
        "a\"",
        "\"\"a\"\"",
    ] {
        assert!(default.value(tag).is_err(), "{tag}");
        assert!(compat.value(tag).is_err(), "{tag}");
    }
    Ok(())
}

enum Fault {
    Reject(StatusCode),
    LostAck,
}

#[derive(Default)]
struct Store {
    repeat_journal_keys: bool,
    reject_delta_list: bool,
    fail_one_delete: bool,
    reject_delete_objects: bool,
    bulk_deletes: usize,
    delta_lists: Vec<String>,
    reject_directory: bool,
    lose_directory: bool,
    page_deltas: bool,
    omit_first_delta_once: bool,
    delta_gets: usize,
    tip_gets: usize,
    fenced_tip_gets: usize,
    offers_ready: Option<Arc<tokio::sync::Barrier>>,
    objects: HashMap<String, Bytes>,
    bare_only: bool,
    head_puts: Vec<String>,
    head_tags: Option<Vec<&'static str>>,
    put_tags: Option<Vec<&'static str>>,
    head_gets: usize,
    next: Option<Fault>,
    checksum: Option<&'static str>,
    immutable_puts: usize,
    reject_route: Option<String>,
    lose_pack: bool,
    lose_removal: bool,
    reject_bundle: bool,
    removal_gets: usize,
    bundle_gets: usize,
    version_gets: usize,
    reject: Option<&'static str>,
}

fn tag(body: &[u8]) -> String {
    // Synthetic multipart-shaped ETag, distinct for each HEAD body.
    format!("{}-7", &hash(body)[..32])
}

impl Store {
    fn put(&mut self, key: &str, headers: &HeaderMap, body: Bytes) -> StatusCode {
        let condition = match (
            headers.get(header::IF_MATCH),
            headers.get(header::IF_NONE_MATCH),
        ) {
            (Some(t), None) if (key == "HEAD" || key.starts_with("tx-gl-")) && t != "*" => {
                t.to_str().unwrap()
            }
            (None, Some(t)) if t == "*" => "*",
            _ => return StatusCode::BAD_REQUEST,
        };
        let mut status = StatusCode::OK;
        if key == "HEAD" {
            self.head_puts.push(condition.to_owned());
            match self.next.take() {
                Some(Fault::Reject(code)) => return code,
                Some(Fault::LostAck) => status = StatusCode::SERVICE_UNAVAILABLE,
                None => (),
            }
        }
        let matches = match self.objects.get(key) {
            None => condition == "*",
            Some(old) if key == "HEAD" || key.starts_with("tx-gl-") => {
                let etag = tag(old);
                let expected = if self.bare_only {
                    etag
                } else {
                    format!("\"{etag}\"")
                };
                condition == expected
            }
            Some(_) => false,
        };
        if !matches {
            return StatusCode::PRECONDITION_FAILED;
        }
        self.objects.insert(key.to_owned(), body);
        status
    }
}

async fn handle(
    State(store): State<Arc<Mutex<Store>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if uri.query().is_some_and(|q| q.contains("tx-pack-")) {
        let barrier = store.lock().unwrap().offers_ready.clone();
        if let Some(gate) = barrier {
            tokio::time::timeout(Duration::from_secs(3), gate.wait())
                .await
                .unwrap();
        }
    }
    let mut store = store.lock().unwrap();
    if uri.path() == "/bucket" && method == Method::GET {
        let query = uri.query().unwrap();
        let second = query.strip_prefix("continuation-token=page2&");
        let filter = second
            .unwrap_or(query)
            .strip_prefix("list-type=2&prefix=db%2F")
            .unwrap();
        if filter.starts_with("tx-gi-") {
            store.delta_lists.push(filter.to_owned());
        }
        if store.reject_delta_list && filter.starts_with("tx-gi-") {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let paged = store.page_deltas && filter.starts_with("tx-gi-");
        let first = paged && second.is_none();
        let missing = first && std::mem::take(&mut store.omit_first_delta_once);
        let mut xml = if first {
            String::from(
                "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>page2</NextContinuationToken>",
            )
        } else {
            String::from("<ListBucketResult><IsTruncated>false</IsTruncated>")
        };
        let mut keys: Vec<_> = store
            .objects
            .keys()
            .filter(|k| k.starts_with(filter))
            .collect();
        if paged {
            keys.sort_unstable();
            if first {
                // An append before the first key after page one can be missed
                // by this pass and must be caught by the second full pass.
                keys.truncate(usize::from(!missing));
            } else {
                keys.remove(0);
            }
        }
        for key in keys {
            xml.push_str(&format!("<Contents><Key>db/{key}</Key></Contents>"));
            if store.repeat_journal_keys && key.starts_with("tx-pack-") {
                xml.push_str(&format!("<Contents><Key>db/{key}</Key></Contents>"));
            }
        }
        xml.push_str("</ListBucketResult>");
        return xml.into_response();
    }
    if uri.path() == "/bucket" && method == Method::POST {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use md5::{Digest, Md5};
        assert_eq!(uri.query(), Some("delete="));
        assert_eq!(headers["content-md5"], STANDARD.encode(Md5::digest(&body)));
        #[derive(serde::Deserialize)]
        struct Batch {
            #[serde(rename = "Object")]
            entries: Vec<Item>,
        }
        #[derive(serde::Deserialize)]
        struct Item {
            #[serde(rename = "Key")]
            key: String,
        }
        let batch: Batch = quick_xml::de::from_reader(body.as_ref()).unwrap();
        assert!((1..=1000).contains(&batch.entries.len()));
        store.bulk_deletes += 1;
        if store.reject_delete_objects {
            return StatusCode::NOT_IMPLEMENTED.into_response();
        }
        let mut xml = String::from("<DeleteResult>");
        for entry in batch.entries {
            let key = entry.key.strip_prefix("db/").unwrap();
            assert!(key.starts_with("tx-") && !key.starts_with("tx-pin-"));
            if std::mem::take(&mut store.fail_one_delete) {
                xml.push_str(&format!(
                    "<Error><Key>db/{key}</Key><Code>AccessDenied</Code></Error>"
                ));
            } else {
                store.objects.remove(key);
                xml.push_str(&format!("<Deleted><Key>db/{key}</Key></Deleted>"));
            }
        }
        xml.push_str("</DeleteResult>");
        return xml.into_response();
    }
    let key = uri.path().strip_prefix("/bucket/db/").unwrap();
    match method {
        Method::PUT => {
            if store.reject.is_some_and(|prefix| {
                key.starts_with(prefix) && !(prefix == "tx-pack-" && key.len() > 40)
            }) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let Some(digest) = headers.get("x-amz-checksum-sha256") else {
                let status = store.put(key, &headers, body);
                let mut response = status.into_response();
                if key == "HEAD" && status.is_success() {
                    if let Some(tags) = &store.put_tags {
                        for tag in tags {
                            response
                                .headers_mut()
                                .append(header::ETAG, tag.parse().unwrap());
                        }
                    } else {
                        let value = format!("\"{}\"", tag(&store.objects["HEAD"]));
                        response
                            .headers_mut()
                            .insert(header::ETAG, value.parse().unwrap());
                    }
                }
                return response;
            };
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            assert!(
                key.starts_with("tx-data-")
                    || key.starts_with("tx-version-")
                    || key.starts_with("tx-pack-")
                    || [
                        "tx-gi-", "tx-ga-", "tx-gm-", "tx-gp-", "tx-gv-", "tx-gc-", "tx-gh-",
                        "tx-gf-"
                    ]
                    .iter()
                    .any(|p| key.starts_with(p))
            );
            assert!(
                headers[header::AUTHORIZATION]
                    .to_str()
                    .unwrap()
                    .contains("host;x-amz-checksum-sha256;x-amz-content-sha256;x-amz-date")
            );
            assert_eq!(digest, &STANDARD.encode(hex::decode(hash(&body)).unwrap()));
            store.immutable_puts += 1;
            if key.starts_with("tx-gi-") && matches!(key.len(), 86 | 88) {
                if store.reject_directory {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                if std::mem::take(&mut store.lose_directory) {
                    assert_eq!(store.put(key, &headers, body), StatusCode::OK);
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
            }
            if key.starts_with("tx-gm-") && store.reject_bundle {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if key.starts_with("tx-pack-")
                && store
                    .reject_route
                    .as_ref()
                    .is_some_and(|r| r == &key[key.len() - 10..key.len() - 4])
            {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if key.starts_with("tx-pack-")
                && key.len() == 40
                && std::mem::take(&mut store.lose_pack)
            {
                assert_eq!(store.put(key, &headers, body), StatusCode::OK);
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if key.starts_with("tx-gi-")
                && key.len() == 136
                && std::mem::take(&mut store.lose_removal)
            {
                assert_eq!(store.put(key, &headers, body), StatusCode::OK);
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if store.checksum == Some("unsupported") {
                return StatusCode::NOT_IMPLEMENTED.into_response();
            }
            if store.checksum == Some("bad-digest") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let mut response = store.put(key, &headers, body).into_response();
            match store.checksum {
                Some("wrong") => {
                    response
                        .headers_mut()
                        .insert("x-amz-checksum-sha256", "wrong".parse().unwrap());
                }
                Some(mode) => {
                    response
                        .headers_mut()
                        .append("x-amz-checksum-sha256", digest.clone());
                    if mode == "duplicate" {
                        response
                            .headers_mut()
                            .append("x-amz-checksum-sha256", digest.clone());
                    }
                }
                None => (),
            }
            response
        }
        Method::DELETE => {
            store.objects.remove(key);
            StatusCode::NO_CONTENT.into_response()
        }
        Method::GET => {
            if key.starts_with("tx-gi-") && matches!(key.len(), 118 | 120) {
                store.tip_gets += 1;
                if store
                    .objects
                    .get("HEAD")
                    .is_some_and(|h| h.get(32..48).is_some_and(|lock| lock != [0; 16]))
                {
                    store.fenced_tip_gets += 1;
                }
            }
            store.bundle_gets += usize::from(key.starts_with("tx-gm-"));
            store.removal_gets += usize::from(key.starts_with("tx-gi-") && key.len() == 136);
            store.version_gets += usize::from(key.starts_with("tx-version-"));
            if key.starts_with("tx-gi-") && key.len() == 134 {
                store.delta_gets += 1;
            }
            if key == "HEAD" {
                store.head_gets += 1;
            }
            let Some(data) = store.objects.get(key) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if key == "HEAD"
                && let Some(tags) = &store.head_tags
            {
                let mut response = data.clone().into_response();
                for tag in tags {
                    response
                        .headers_mut()
                        .append(header::ETAG, tag.parse().unwrap());
                }
                return response;
            }
            if let Some(range) = headers.get(header::RANGE) {
                let range = range.to_str().unwrap().strip_prefix("bytes=").unwrap();
                let (a, b) = range.split_once('-').unwrap();
                let end = b.parse::<usize>().unwrap().min(data.len() - 1);
                let bytes = data.slice(a.parse::<usize>().unwrap()..=end);
                return (
                    StatusCode::PARTIAL_CONTENT,
                    [(
                        header::CONTENT_RANGE,
                        format!("bytes {a}-{end}/{}", data.len()),
                    )],
                    bytes,
                )
                    .into_response();
            }
            ([(header::ETAG, format!("\"{}\"", tag(data)))], data.clone()).into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn database(mode: IfMatch, bare_only: bool) -> Result<(Database, Arc<Mutex<Store>>, Runtime)> {
    let store = Arc::new(Mutex::new(Store {
        bare_only,
        ..Default::default()
    }));
    let (db, runtime) = client(mode, store.clone())?;
    Ok((db, store, runtime))
}

fn client(mode: IfMatch, store: Arc<Mutex<Store>>) -> Result<(Database, Runtime)> {
    let (s3, runtime) = endpoint(mode, store)?;
    Ok((Database::s3(s3)?, runtime))
}

fn endpoint(mode: IfMatch, store: Arc<Mutex<Store>>) -> Result<(S3, Runtime)> {
    let app = Router::new().fallback(handle).with_state(store);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
    let host = listener.local_addr()?.to_string();
    runtime.spawn(async move { axum::serve(listener, app).await.unwrap() });
    Ok((connection(host, mode)?, runtime))
}
fn connection(host: String, mode: IfMatch) -> Result<S3> {
    Ok(S3 {
        endpoint: format!("http://{host}"),
        host,
        client: Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(5))
            .build()?,
        access: "test".into(),
        secret: "test".into(),
        region: "test".into(),
        bucket: "bucket".into(),
        prefix: "db/".into(),
        if_match: mode,
    })
}

#[test]
fn first_create_and_exact_replacement_in_both_modes() -> Result<()> {
    for (mode, bare) in [(IfMatch::Verbatim, false), (IfMatch::Unquoted, true)] {
        let (db, store, _server) = database(mode, bare)?;
        assert_eq!(db.update("first", ADD)?.version, 1);
        let etag = tag(&store.lock().unwrap().objects["HEAD"]);
        let expected = if bare { etag } else { format!("\"{etag}\"") };
        let second = db.update("second", OTHER)?;
        assert_eq!((second.version, second.conflicts), (2, 0));
        assert!(db.update("second", OTHER)?.replayed);
        assert!(matches!(
            db.update("second", ADD).unwrap_err().downcast_ref(),
            Some(RequestError::RequestIdMismatch)
        ));
        assert_eq!(store.lock().unwrap().head_puts, ["*", &expected]);
    }
    Ok(())
}

#[test]
fn invalid_head_tags_fail_before_staging_or_publishing() -> Result<()> {
    let (db, store, _server) = database(IfMatch::Unquoted, true)?;
    // Force the next writer to read HEAD even after a successful PUT.
    store.lock().unwrap().put_tags = Some(vec![]);
    db.update("first", ADD)?;
    for tags in [
        vec![],
        vec!["\"x\"", "\"y\""],
        vec!["\"*\""],
        vec!["W/\"x\""],
    ] {
        store.lock().unwrap().head_tags = Some(tags);
        assert!(
            db.update("second", OTHER)
                .unwrap_err()
                .to_string()
                .contains("ETag")
        );
    }
    assert_eq!(db.io().head_puts, 1);
    assert_eq!(store.lock().unwrap().head_puts, ["*"]);
    Ok(())
}

#[test]
fn gc_fence_uses_the_same_condition_and_respects_conflict() -> Result<()> {
    let (db, store, _server) = database(IfMatch::Unquoted, true)?;
    db.update("first", ADD)?;
    db.update("second", OTHER)?;
    let expected = tag(&store.lock().unwrap().objects["HEAD"]);
    store.lock().unwrap().next = Some(Fault::Reject(StatusCode::CONFLICT));
    assert!(db.gc(1).unwrap_err().is::<Conflict>());
    assert_eq!(db.snapshot(Some(1))?.version, 1);
    assert_eq!(db.gc(1)?.oldest, 2);
    assert_eq!(
        store.lock().unwrap().head_puts[2..],
        [expected.clone(), expected]
    );
    Ok(())
}

#[test]
fn precondition_failure_does_not_switch_format() -> Result<()> {
    let (db, store, _server) = database(IfMatch::Verbatim, true)?;
    db.update("first", ADD)?;
    let expected = format!("\"{}\"", tag(&store.lock().unwrap().objects["HEAD"]));
    let update = GroupUpdate::Sparql {
        id: "second",
        text: OTHER,
    };
    let err = db.begin_group()?.commit(&[update], None).unwrap_err();
    assert!(err.is::<Conflict>());
    assert_eq!(db.snapshot(None)?.version, 1);
    assert_eq!(store.lock().unwrap().head_puts, ["*", &expected]);
    Ok(())
}

#[test]
fn concurrent_groups_have_one_winner_on_create_and_replace() -> Result<()> {
    for seeded in [false, true] {
        let (db, store, _server) = database(IfMatch::Unquoted, true)?;
        if seeded {
            db.update("seed", "INSERT DATA { <urn:c> <urn:p> 3 }")?;
        }
        let left = db.begin_group()?;
        let right = db.begin_group()?;
        let (a, b) = std::thread::scope(|scope| {
            let a = scope
                .spawn(move || left.commit(&[GroupUpdate::Sparql { id: "a", text: ADD }], None));
            let b = right.commit(
                &[GroupUpdate::Sparql {
                    id: "b",
                    text: OTHER,
                }],
                None,
            );
            (a.join().unwrap(), b)
        });
        let (winner, loser, id, text) = if a.is_ok() {
            (a, b, "a", ADD)
        } else {
            (b, a, "b", OTHER)
        };
        let committed = winner?.pop().unwrap()?;
        assert_eq!(committed.version, u64::from(seeded) + 1);
        assert!(loser.unwrap_err().is::<Conflict>());
        assert!(db.update(id, text)?.replayed);
        assert_eq!(db.io().conflicts, 1);
        let store = store.lock().unwrap();
        let attempts = &store.head_puts[usize::from(seeded)..];
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0], attempts[1]);
    }
    Ok(())
}

#[test]
fn ambiguous_put_requires_a_receipt_or_the_published_group_root() -> Result<()> {
    let (db, store, _server) = database(IfMatch::Unquoted, true)?;
    db.update("first", ADD)?;
    store.lock().unwrap().next = Some(Fault::Reject(StatusCode::SERVICE_UNAVAILABLE));
    let error = db.update("second", OTHER).unwrap_err();
    assert!(error.to_string().contains("outcome uncertain"));
    assert_eq!(db.io().head_puts, 2);
    store.lock().unwrap().next = Some(Fault::LostAck);
    let second = db.update("second", OTHER)?;
    assert!(second.replayed);
    assert_eq!(second.version, 2);
    store.lock().unwrap().next = Some(Fault::LostAck);
    let third = db
        .begin_group()?
        .commit(
            &[GroupUpdate::Sparql {
                id: "third",
                text: ADD,
            }],
            None,
        )?
        .pop()
        .unwrap()?;
    assert!(third.replayed);
    assert_eq!(third.version, 3);
    assert_eq!(db.io().conflicts, 0);
    assert_eq!(store.lock().unwrap().head_puts.len(), 4);
    Ok(())
}

fn publication() -> crate::tx::PublicationOptions {
    crate::tx::PublicationOptions {
        put_checksum: true,
        parallel_uploads: true,
        writer_pin_idle: Duration::from_secs(60),
    }
}

#[test]
fn publication_opt_out_stages_immediately_and_releases_every_pin() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    let db = db.with_publication_options(crate::tx::PublicationOptions::disabled())?;
    let mut tx = db.begin("first")?;
    tx.apply(ADD)?;
    assert!(db.io().data_written_bytes > 0);
    tx.commit()?;
    let s = store.lock().unwrap();
    assert_eq!(s.immutable_puts, 0);
    assert_eq!(db.io().gets, 3);
    assert!(!s.objects.keys().any(|k| k.starts_with("tx-pin-")));
    Ok(())
}

#[test]
fn verified_upload_or_read_back_before_head() -> Result<()> {
    for mode in [
        None,
        Some("ok"),
        Some("unsupported"),
        Some("bad-digest"),
        Some("wrong"),
        Some("duplicate"),
    ] {
        let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
        store.lock().unwrap().checksum = mode;
        let result = db.update("first", ADD);
        let s = store.lock().unwrap();
        assert_eq!(s.immutable_puts, 2);
        if matches!(mode, Some("wrong" | "duplicate" | "bad-digest")) {
            assert!(result.is_err());
            assert!(!s.objects.contains_key("HEAD"));
        } else {
            assert_eq!(result?.version, 1);
            // One HEAD lookup, plus both immutable objects on missing ACK.
            assert_eq!(db.io().gets, if mode == Some("ok") { 1 } else { 3 });
            assert_eq!(
                db.io().puts,
                if mode == Some("unsupported") { 6 } else { 4 }
            );
        }
        drop(s);
        drop(db);
    }
    Ok(())
}

#[test]
fn failed_parallel_dependency_never_publishes() -> Result<()> {
    for prefix in ["tx-data-", "tx-version-"] {
        let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
        let db = db.with_publication_options(publication())?;
        store.lock().unwrap().reject = Some(prefix);
        assert!(db.update_batch("save", &[ADD, OTHER]).is_err());
        assert!(!store.lock().unwrap().objects.contains_key("HEAD"));
        store.lock().unwrap().reject = None;
        assert_eq!(db.update_batch("save", &[ADD, OTHER])?.version, 1);
        assert!(db.update_batch("save", &[ADD, OTHER])?.replayed);
        drop(db);
    }
    Ok(())
}

#[test]
fn writer_registration_keeps_gc_out_even_when_head_reuse_is_disabled() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    let db = db.with_writer_head_reuse(false)?;
    let pins = || {
        store
            .lock()
            .unwrap()
            .objects
            .iter()
            .filter(|(k, v)| k.starts_with("tx-pin-") && v.as_ref() == b"active")
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>()
    };
    let mut first = db.begin("first")?;
    first.apply(ADD)?;
    let registration = pins();
    assert_eq!(registration.len(), 1);
    let group = db.begin_group()?;
    assert_eq!(registration, pins());
    assert!(db.gc(1).is_err());
    let results = group.commit(
        &[GroupUpdate::Sparql {
            id: "other",
            text: OTHER,
        }],
        None,
    )?;
    assert_eq!(results.into_iter().next().unwrap()?.version, 1);
    assert!(db.gc(1).is_err());
    let commit = first.commit()?;
    assert_eq!((commit.version, commit.conflicts), (2, 1));
    let before = store.lock().unwrap().head_gets;
    assert_eq!(db.update("fresh", "CREATE GRAPH <urn:fresh>")?.version, 3);
    assert_eq!(store.lock().unwrap().head_gets, before + 1);
    assert_eq!(registration, pins());
    assert_eq!(db.gc(1)?.oldest, 3);
    assert!(pins().is_empty());
    let tx = db.begin("abort")?;
    assert_ne!(registration, pins());
    drop(tx);
    drop(db);
    assert!(pins().is_empty());
    Ok(())
}

#[test]
fn private_uploads_are_readable_and_dropped_parts_are_not_sent() -> Result<()> {
    use crate::query::Answer;
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let mut tx = db.begin("private")?;
    tx.apply(ADD)?;
    tx.apply(OTHER)?;
    let check = "ASK { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }";
    assert_eq!(tx.query(check)?, Answer::Ask(true));
    assert_eq!(db.io().data_written_bytes, 0);
    assert!(tx.pack(1 << 20)?);
    assert_eq!(tx.query(check)?, Answer::Ask(true));
    tx.commit()?;
    assert_eq!(db.snapshot(None)?.query(check)?, Answer::Ask(true));
    let bytes = db.io().data_written_bytes;
    db.update_batch(
        "clear",
        &["INSERT DATA { <urn:new> <urn:p> 3 }", "CLEAR DEFAULT"],
    )?;
    assert_eq!(db.io().data_written_bytes, bytes);
    assert_eq!(
        db.snapshot(None)?.query("ASK { ?s ?p ?o }")?,
        Answer::Ask(false)
    );
    drop(db);
    Ok(())
}

#[test]
fn deferred_keys_are_bounded_readable_and_survive_late_edits() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let mut tx = db.begin("many")?;
    for i in 0..10 {
        tx.apply(&format!(
            "INSERT DATA {{ GRAPH <urn:g> {{ <urn:s{i}> <urn:p> {i} }} }}"
        ))?;
    }
    let data_keys = || {
        store
            .lock()
            .unwrap()
            .objects
            .keys()
            .filter(|key| key.starts_with("tx-data-"))
            .count()
    };
    assert_eq!(data_keys(), 2);
    let query = "ASK { GRAPH <urn:g> { <urn:s0> <urn:p> 0 . <urn:s9> <urn:p> 9 } }";
    assert_eq!(tx.query(query)?, crate::query::Answer::Ask(true));
    tx.apply("DELETE DATA { GRAPH <urn:g> { <urn:s0> <urn:p> 0 } }")?;
    assert_eq!(tx.query(query)?, crate::query::Answer::Ask(false));
    tx.commit()?;
    assert_eq!(
        db.snapshot(None)?.query(query)?,
        crate::query::Answer::Ask(false)
    );
    drop(db);
    Ok(())
}

fn single(db: &Database, id: &str, text: &str) -> Result<crate::tx::Commit> {
    db.begin_group()?
        .commit(&[GroupUpdate::Sparql { id, text }], None)?
        .pop()
        .unwrap()
}

#[test]
fn writer_head_reuses_only_a_successful_put_on_the_same_registration() -> Result<()> {
    for (mode, bare) in [(IfMatch::Verbatim, false), (IfMatch::Unquoted, true)] {
        let (db, store, _runtime) = database(mode, bare)?;
        let gets = || store.lock().unwrap().head_gets;
        assert_eq!(single(&db, "first", ADD)?.version, 1);
        let first = tag(&store.lock().unwrap().objects["HEAD"]);
        let expected = if bare { first } else { format!("\"{first}\"") };
        assert_eq!(single(&db.clone(), "second", OTHER)?.version, 2);
        assert_eq!(store.lock().unwrap().head_puts, ["*", &expected]);
        assert_eq!(
            db.update_batch("batch", &["CREATE GRAPH <urn:g>"])?.version,
            3
        );
        assert_eq!(db.update("drop", "DROP GRAPH <urn:g>")?.version, 4);
        assert_eq!(gets(), 1);
        // A snapshot or an interactive transaction exposes the base to the caller.
        assert_eq!(db.begin("read")?.base_version(), 4);
        assert_eq!(gets(), 2);
        assert_eq!(db.snapshot(None)?.version, 4);
        assert!(gets() > 2);
        db.gc(1)?;
        let before = gets();
        assert_eq!(single(&db, "fenced", ADD)?.version, 5);
        assert_eq!(gets(), before + 1);
    }
    Ok(())
}

#[test]
fn only_one_overlapping_group_can_consume_a_writer_head() -> Result<()> {
    for owned in [false, true] {
        let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
        let db = db.with_pin_owner(owned)?;
        single(&db, "seed", ADD)?;
        let first = db.begin_group()?;
        assert_eq!(store.lock().unwrap().head_gets, 1);
        let other = db.begin_group()?;
        assert_eq!(store.lock().unwrap().head_gets, 2);
        let request = [GroupUpdate::Sparql {
            id: "second",
            text: OTHER,
        }];
        assert_eq!(other.commit(&request, None)?.pop().unwrap()?.version, 2);
        assert!(first.commit(&request, None).unwrap_err().is::<Conflict>());
        // The losing group cannot discard the winner's newer acknowledgement.
        assert_eq!(single(&db, "third", ADD)?.version, 3);
        assert_eq!(store.lock().unwrap().head_gets, 2);
    }
    Ok(())
}

#[test]
fn writer_head_cannot_cross_independent_pins() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    let db = db.with_publication_options(crate::tx::PublicationOptions::disabled())?;
    single(&db, "first", ADD)?;
    single(&db, "second", OTHER)?;
    assert_eq!(store.lock().unwrap().head_gets, 2);
    Ok(())
}

#[test]
fn invalid_or_missing_put_validator_does_not_retry_a_successful_cas() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    for (i, tags) in [
        vec![],
        vec!["\"x\"", "\"y\""],
        vec!["W/\"x\""],
        vec!["*"],
        vec!["\"\""],
        vec!["\"*\""],
    ]
    .into_iter()
    .enumerate()
    {
        store.lock().unwrap().put_tags = Some(tags);
        assert_eq!(single(&db, &format!("id{i}"), ADD)?.version, i as u64 + 1);
    }
    assert_eq!(single(&db, "last", OTHER)?.version, 7);
    let s = store.lock().unwrap();
    assert_eq!((s.head_gets, s.head_puts.len()), (7, 7));
    Ok(())
}

#[test]
fn stale_writer_head_cannot_publish_or_hide_a_concurrent_change() -> Result<()> {
    for owned in [false, true] {
        use crate::query::Answer;
        let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
        let db = db.with_pin_owner(owned)?;
        let (other, _server) = client(IfMatch::Verbatim, store.clone())?;
        single(&db, "seed", ADD)?;
        other.update(
            "replace",
            "CLEAR DEFAULT; INSERT DATA { <urn:a> <urn:p> 42 }",
        )?;
        let reads = store.lock().unwrap().head_gets;
        let copy = "INSERT { <urn:copy> <urn:p> ?o } WHERE { <urn:a> <urn:p> ?o }";
        assert!(single(&db, "copy", copy).unwrap_err().is::<Conflict>());
        assert_eq!(store.lock().unwrap().head_gets, reads);
        assert_eq!(single(&db, "copy", copy)?.version, 3);
        assert_eq!(store.lock().unwrap().head_gets, reads + 1);
        let current = db.snapshot(None)?;
        assert_eq!(
            current.query("ASK { <urn:copy> <urn:p> 1 }")?,
            Answer::Ask(false)
        );
        assert_eq!(
            current.query("ASK { <urn:copy> <urn:p> 42 }")?,
            Answer::Ask(true)
        );
        // Both clients use the default. The other writer's last success was v2.
        let created = other.update("create", "CREATE GRAPH <urn:g>")?;
        assert_eq!((created.version, created.conflicts), (4, 1));
        // A stale graph-dependent rejection must not escape without validation.
        assert!(
            single(&db, "drop", "DROP GRAPH <urn:g>")
                .unwrap_err()
                .is::<Conflict>()
        );
        assert_eq!(single(&db, "drop", "DROP GRAPH <urn:g>")?.version, 5);
        assert_eq!(other.update("recreate", "CREATE GRAPH <urn:g>")?.version, 6);
        assert_eq!(db.update("direct", "DROP GRAPH <urn:g>")?.version, 7);
        let gets = store.lock().unwrap().head_gets;
        assert!(single(&db, "direct", "DROP GRAPH <urn:g>")?.replayed);
        assert_eq!(store.lock().unwrap().head_gets, gets + 1);
    }
    Ok(())
}

#[test]
fn lost_ack_and_abandoned_group_discard_the_hint() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    single(&db, "seed", ADD)?;
    drop(db.begin_group()?);
    assert_eq!(store.lock().unwrap().head_gets, 1);
    single(&db, "after-drop", OTHER)?;
    assert_eq!(store.lock().unwrap().head_gets, 2);
    store.lock().unwrap().next = Some(Fault::LostAck);
    assert!(single(&db, "uncertain", ADD)?.replayed);
    let gets = store.lock().unwrap().head_gets;
    assert_eq!(single(&db, "last", OTHER)?.version, 4);
    let s = store.lock().unwrap();
    assert_eq!((s.head_gets, s.head_puts.len()), (gets + 1, 4));
    Ok(())
}

#[test]
fn optimistic_writes_cannot_weaken_remote_publication() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    assert!(!db.optimistic_write());
    assert!(db.with_optimistic_write(true).is_err());
    assert!(store.lock().unwrap().objects.is_empty());
    Ok(())
}

#[test]
fn delta_cache_and_single_page_discovery_are_independent() -> Result<()> {
    use crate::query::Answer;
    for cache in [false, true] {
        for fast in [false, true] {
            let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
            store.lock().unwrap().checksum = Some("ok");
            let db = db
                .into_graph_updates(None)?
                .with_delta_write_cache(cache)
                .with_fast_delta_discovery(fast);
            let put = |id, text| {
                db.commit(&[GroupUpdate::Sparql { id, text }], 0)
                    .pop()
                    .unwrap()
            };
            assert!(!put("first", ADD)?.replayed);
            assert_eq!(store.lock().unwrap().delta_gets, 0);
            let lists = db.database().io().lists;
            let heads = store.lock().unwrap().head_gets;
            let saved = db.snapshot()?;
            assert_eq!(db.database().io().lists - lists, if fast { 1 } else { 2 });
            assert_eq!(store.lock().unwrap().head_gets - heads, 2);
            let lists = db.database().io().lists;
            put("remove", "DELETE WHERE { ?s <urn:p> ?o }")?;
            assert_eq!(db.database().io().lists - lists, 1);
            assert_eq!(store.lock().unwrap().delta_gets, usize::from(!cache));
            let query = "ASK { <urn:a> <urn:p> 1 }";
            for cut in [None, Some(saved)] {
                assert_eq!(
                    db.prepare_query(cut, query, false)?.execute()?,
                    Answer::Ask(cut.is_some())
                );
            }
            assert!(put("first", ADD)?.replayed);
            assert!(put("first", OTHER).is_err());
            assert_eq!(store.lock().unwrap().delta_gets, usize::from(!cache));
        }
    }
    Ok(())
}

#[test]
fn delta_cache_does_not_trust_unverified_or_losing_puts() -> Result<()> {
    use crate::query::Answer;
    for mode in [None, Some("ok"), Some("wrong")] {
        let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
        store.lock().unwrap().checksum = mode;
        let writer = db.into_insert_deltas(None)?.with_delta_write_cache(true);
        let (peer, _peer_runtime) = client(IfMatch::Verbatim, store.clone())?;
        let peer = peer
            .into_insert_deltas(None)?
            .with_delta_write_cache(true)
            .with_fast_delta_discovery(true);
        let submit = |db: &crate::tx::GraphDatabase, text| {
            db.commit(&[GroupUpdate::Sparql { id: "same", text }], 0)
                .pop()
                .unwrap()
        };
        submit(&writer, ADD)?;
        let expected = usize::from(mode != Some("ok"));
        assert_eq!(store.lock().unwrap().delta_gets, expected);
        let err = submit(&peer, OTHER).unwrap_err();
        assert!(matches!(
            err.downcast_ref(),
            Some(RequestError::RequestIdMismatch)
        ));
        assert_eq!(store.lock().unwrap().delta_gets, expected + 1);
        assert!(submit(&peer, ADD)?.replayed);
        let lists = peer.database().io().lists;
        let query = "ASK { <urn:a> <urn:p> 1 FILTER NOT EXISTS { <urn:b> <urn:p> 2 } }";
        assert_eq!(
            peer.prepare_query(None, query, false)?.execute()?,
            Answer::Ask(true)
        );
        assert_eq!(peer.database().io().lists - lists, 1);
        assert_eq!(store.lock().unwrap().delta_gets, expected + 1);
    }
    Ok(())
}

#[test]
fn delta_failed_discovery_releases_fence_without_consuming_inserts() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let db = db
        .into_graph_updates(None)?
        .with_delta_write_cache(true)
        .with_fast_delta_discovery(true);
    db.commit(
        &[GroupUpdate::Sparql {
            id: "first",
            text: ADD,
        }],
        0,
    )
    .pop()
    .unwrap()?;
    store.lock().unwrap().reject_delta_list = true;
    assert!(db.compact_inserts().is_err());
    store.lock().unwrap().reject_delta_list = false;
    assert!(!db.recover()?);
    assert_eq!(db.compact_inserts()?, 1);
    assert_eq!(db.compact_inserts()?, 0);
    Ok(())
}

#[test]
fn delta_discovery_retries_changed_paged_list_and_rechecks_gate() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let db = db.into_insert_deltas(None)?.with_fast_delta_discovery(true);
    for (id, text) in [("a", ADD), ("b", OTHER)] {
        db.commit(&[GroupUpdate::Sparql { id, text }], 0)
            .pop()
            .unwrap()?;
    }
    {
        let mut s = store.lock().unwrap();
        s.page_deltas = true;
        s.omit_first_delta_once = true;
    }
    let before = db.database().io().lists;
    let snapshot = db.snapshot()?;
    assert_eq!(db.database().io().lists - before, 8);
    let q = "ASK { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }";
    for cut in [Some(snapshot), None] {
        let before = db.database().io().lists;
        assert_eq!(
            db.prepare_query(cut, q, false)?.execute()?,
            crate::query::Answer::Ask(true)
        );
        assert_eq!(
            db.database().io().lists - before,
            if cut.is_some() { 0 } else { 4 }
        );
    }
    Ok(())
}

#[test]
fn removal_recovers_lost_reply_without_removing_a_reinsert() -> Result<()> {
    use crate::query::Answer;
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let db = db.into_graph_tombstones(None)?.with_delta_write_cache(true);
    let (peer, _peer_runtime) = client(IfMatch::Verbatim, store.clone())?;
    let peer = peer
        .into_graph_tombstones(None)?
        .with_fast_delta_discovery(true);
    let submit = |db: &crate::tx::GraphDatabase, id, text| {
        db.commit(&[GroupUpdate::Sparql { id, text }], 0)
            .pop()
            .unwrap()
    };
    submit(&db, "initial", ADD)?;
    store.lock().unwrap().lose_removal = true;
    let delete = "DELETE DATA { <urn:a> <urn:p> 1 }";
    let removed = submit(&db, "remove", delete)?;
    assert!(!store.lock().unwrap().lose_removal);
    let ask = "ASK { <urn:a> <urn:p> 1 }";
    assert_eq!(
        peer.prepare_query(None, ask, false)?.execute()?,
        Answer::Ask(false)
    );
    submit(&db, "insert-again", ADD)?;
    let replay = submit(&peer, "remove", delete)?;
    assert!(replay.replayed && replay.version == removed.version);
    assert_eq!(
        peer.prepare_query(None, ask, false)?.execute()?,
        Answer::Ask(true)
    );
    assert!(submit(&peer, "remove", "DELETE WHERE { ?s ?p ?o }").is_err());
    Ok(())
}

#[test]
fn sparse_membership_merges_remote_ranges_and_survives_failed_pack_puts() -> Result<()> {
    use crate::query::Answer;
    use crate::tx::GraphDatabase;
    fn apply(db: &GraphDatabase, id: &str, text: &str) -> Result<bool> {
        Ok(db
            .commit(&[GroupUpdate::Sparql { id, text }], 0)
            .pop()
            .unwrap()?
            .replayed)
    }
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let db = db
        .into_graph_tombstones(None)?
        .with_tombstone_packs(true)
        .with_delta_write_cache(true);
    // Distribute the affected keys across multiple leaves.
    let seed: String = (0..50000)
        .map(|i| format!("<urn:s{i}> <urn:p> 1 . "))
        .collect();
    apply(&db, "seed", &format!("INSERT {{ {seed} }} WHERE {{}}"))?;
    for i in 0..64 {
        store.lock().unwrap().reject_bundle = i >= 48;
        let sql = format!("DELETE DATA {{ <urn:s{i}> <urn:p> 1 }}");
        let id = format!("d{i}");
        assert!(!apply(&db, &id, &sql)?);
        if i == 63 {
            assert!(apply(&db, &id, &sql)?);
        }
    }
    let (peer, _peer_runtime) = client(IfMatch::Verbatim, store.clone())?;
    let peer = peer
        .into_graph_tombstones(None)?
        .with_tombstone_packs(true)
        .with_incremental_membership(true);
    {
        let mut s = store.lock().unwrap();
        s.version_gets = 0;
        s.removal_gets = 0;
        s.bundle_gets = 0;
    }
    apply(&peer, "follow", "INSERT { <urn:z> <urn:p> 2 } WHERE {}")?;
    {
        let s = store.lock().unwrap();
        assert_eq!(s.bundle_gets, 3);
        assert_eq!(s.removal_gets, 16);
        assert!(
            s.version_gets < 16,
            "expected grouped membership reads, got {}",
            s.version_gets
        );
    }
    let ask = "ASK { <urn:z> <urn:p> 2 . <urn:s64> <urn:p> 1 . FILTER NOT EXISTS { <urn:s63> <urn:p> 1 } }";
    assert_eq!(
        db.prepare_query(None, ask, false)?.execute()?,
        Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn staged_insert_is_invisible_and_delete_directory_works_without_list() -> Result<()> {
    use crate::query::Answer;
    use crate::tx::GraphDatabase;
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let open = |db: Database| db.into_graph_tombstones_with_layout(None, true, true);
    let writer = open(db)?;
    let (db, _peer) = client(IfMatch::Verbatim, store.clone())?;
    let peer = open(db)?.with_shared_delete_reads(true);
    fn apply(db: &GraphDatabase, id: &str, text: &str) -> Result<bool> {
        Ok(db
            .commit(&[GroupUpdate::Sparql { id, text }], 0)
            .pop()
            .unwrap()?
            .replayed)
    }
    let ask = "ASK { <urn:a> <urn:p> 1 }";
    store.lock().unwrap().reject_directory = true;
    assert!(apply(&writer, "x", ADD).is_err());
    assert_eq!(
        peer.prepare_query(None, ask, false)?.execute()?,
        Answer::Ask(false)
    );
    let before = peer.snapshot()?;
    {
        let mut s = store.lock().unwrap();
        s.reject_directory = false;
        s.lose_directory = true;
    }
    apply(&peer, "x", ADD)?;
    assert!(apply(&writer, "x", ADD)?);
    assert!(apply(&writer, "x", OTHER).is_err());
    assert_eq!(
        peer.prepare_query(Some(before), ask, false)?.execute()?,
        Answer::Ask(false)
    );
    assert_eq!(
        writer.prepare_query(None, ask, false)?.execute()?,
        Answer::Ask(true)
    );
    apply(&writer, "slot", "INSERT { <urn:y> <urn:p> 1 } WHERE {}")?;
    apply(&writer, "z", OTHER)?;
    let before = writer.snapshot()?;
    store.lock().unwrap().reject_delta_list = true;
    let acks = peer
        .commit(
            &[
                GroupUpdate::Sparql {
                    id: "mask-1",
                    text: "DELETE DATA { <urn:a> <urn:p> 1 }",
                },
                GroupUpdate::Sparql {
                    id: "mask-2",
                    text: "DELETE DATA { <urn:b> <urn:p> 2 }",
                },
                GroupUpdate::Sparql {
                    id: "mask-3",
                    text: "DELETE DATA { <urn:y> <urn:p> 1 }",
                },
            ],
            0,
        )
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(acks.len(), 3);
    store.lock().unwrap().reject_delta_list = false;
    assert_eq!(
        writer
            .prepare_query(None, "ASK { ?s ?p ?o }", false)?
            .execute()?,
        Answer::Ask(false)
    );
    assert_eq!(
        peer.prepare_query(Some(before), ask, false)?.execute()?,
        Answer::Ask(true)
    );
    let s = store.lock().unwrap();
    assert_eq!(
        s.objects
            .keys()
            .filter(|k| k.starts_with("tx-gi-") && k.len() == 88)
            .count(),
        2
    );
    Ok(())
}

#[test]
fn shared_split_delete_batch_uses_one_scoped_list_and_one_gate_check() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    let db = db
        .into_graph_tombstones_with_layout(None, true, false)?
        .with_shared_delete_reads(true);
    db.commit(
        &[GroupUpdate::Sparql {
            id: "seed",
            text: ADD,
        }],
        0,
    )
    .pop()
    .unwrap()?;
    {
        let mut s = store.lock().unwrap();
        s.delta_lists.clear();
        s.head_gets = 0;
    }
    let ids: Vec<_> = (0..8).map(|i| format!("mask-{i}")).collect();
    let jobs: Vec<_> = ids
        .iter()
        .map(|id| GroupUpdate::Sparql {
            id,
            text: "DELETE DATA { <urn:a> <urn:p> 1 }",
        })
        .collect();
    let replies = db
        .commit(&jobs, 0)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    assert!(replies.iter().all(|r| !r.replayed));
    let s = store.lock().unwrap();
    assert_eq!(s.delta_lists.len(), 1);
    assert!(s.delta_lists[0].ends_with('a'));
    assert_eq!(s.head_gets, 1);
    Ok(())
}

#[test]
fn remote_graph_bookmarks_guard_restore_and_gc_across_clients() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    store.lock().unwrap().checksum = Some("ok");
    let db = db.into_graph_store()?;
    let (peer, _peer_runtime) = client(IfMatch::Verbatim, store)?;
    let peer = peer.into_graph_store()?;
    let put = |id, text| {
        db.apply(&[GroupUpdate::Sparql { id, text }], 16)
            .pop()
            .unwrap()
    };
    put("add", ADD)?;
    let first = peer.checkpoint()?;
    assert_eq!(db.checkpoint()?, first);
    let pin = peer.read(Some(first))?;
    put("remove", "DELETE DATA { <urn:a> <urn:p> 1 }")?;
    assert!(peer.restore("revert", first, Some(first)).is_err());
    let second = db.checkpoint()?;
    assert_eq!(second, first + 1);
    let result = peer.restore("revert", first, Some(second))?;
    assert!(db.restore("revert", first, Some(second))?.replayed);
    assert_eq!(db.diff(first, Some(result.version))?.added.len(), 0);
    assert_eq!(db.diff(second, Some(result.version))?.added.len(), 1);
    assert!(db.gc(1).is_err());
    drop(pin);
    assert_eq!(db.gc(1)?.oldest, result.version);
    assert!(peer.read(Some(first)).is_err());
    assert_eq!(
        peer.read(Some(result.version))?.query("ASK {?s ?p ?o}")?,
        crate::query::Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn partial_delete_does_not_advance_gc_and_retry_preserves_new_writes() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    let db = db.into_graph_store()?;
    for i in 1..=5 {
        db.update(
            &format!("id-{i}"),
            &format!("INSERT DATA {{ <urn:item{i}> <urn:p> 1 }}"),
        )?;
    }
    store.lock().unwrap().fail_one_delete = true;
    let e = db.gc(2).unwrap_err();
    assert!(e.to_string().contains("rejected"), "{e}");
    {
        let s = store.lock().unwrap();
        assert_eq!(s.bulk_deletes, 1);
        assert!(!s.objects.keys().any(|k| k.starts_with("tx-gp-ffffffff")));
    }
    assert!(db.read(Some(3)).is_err());
    db.update("extra", OTHER)?;
    assert_eq!(db.gc(2)?.deleted, 2);
    assert_eq!(db.gc(2)?.deleted, 0);
    assert_eq!(store.lock().unwrap().bulk_deletes, 2);
    assert_eq!(
        db.read(Some(6))?.query("ASK { <urn:b> <urn:p> 2 }")?,
        crate::query::Answer::Ask(true)
    );
    assert_eq!(
        db.read(Some(5))?.query("ASK { <urn:b> <urn:p> 2 }")?,
        crate::query::Answer::Ask(false)
    );
    Ok(())
}

#[test]
fn graph_reclamation_splits_large_batches_and_handles_unsupported_delete_objects() -> Result<()> {
    for (unsupported, count, batches) in [(false, 1002, 2), (true, 11, 1)] {
        let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
        let db = db.into_graph_store()?;
        db.update("live", ADD)?;
        {
            let mut server = store.lock().unwrap();
            server.reject_delete_objects = unsupported;
            for i in 0..count {
                server.objects.insert(
                    format!("tx-version-{i:032x}"),
                    Bytes::from_static(b"orphan"),
                );
            }
        }
        assert_eq!(db.reclaim_offline()?, count);
        assert_eq!(store.lock().unwrap().bulk_deletes, batches);
        assert_eq!(
            db.read(Some(1))?.query("ASK { <urn:a> <urn:p> 1 }")?,
            crate::query::Answer::Ask(true)
        );
        assert_eq!(db.reclaim_offline()?, 0);
    }
    Ok(())
}

#[test]
fn online_gc_retries_partial_delete_without_per_query_pins() -> Result<()> {
    for (mode, bare) in [(IfMatch::Verbatim, false), (IfMatch::Unquoted, true)] {
        let (db, store, _runtime) = database(mode, bare)?;
        let db = db.into_graph_store()?.enable_online_gc()?;
        db.update("live", ADD)?;
        let queries: Vec<_> = (0..12).map(|_| db.read(None)).collect::<Result<_>>()?;
        {
            let mut server = store.lock().unwrap();
            assert_eq!(
                server
                    .objects
                    .keys()
                    .filter(|k| k.starts_with("tx-gl-"))
                    .count(),
                1
            );
            assert!(!server.objects.keys().any(|k| k.starts_with("tx-pin-")));
            server.fail_one_delete = true;
            for i in 0..5 {
                server.objects.insert(
                    format!("tx-version-{i:032x}"),
                    Bytes::from_static(b"orphan"),
                );
            }
        }
        drop(queries);
        assert!(db.reclaim_offline().is_err());
        let err = db.reclaim_online().unwrap_err();
        assert!(err.to_string().contains("rejected"), "{err}");
        db.update("more", OTHER)?;
        assert!(db.reclaim_online()? > 0);
        assert_eq!(
            db.read(None)?
                .query("ASK { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }")?,
            crate::query::Answer::Ask(true)
        );
        assert_eq!(
            db.read(Some(1))?.query("ASK { <urn:b> <urn:p> 2 }")?,
            crate::query::Answer::Ask(false)
        );
        drop(db);
        assert!(
            !store
                .lock()
                .unwrap()
                .objects
                .keys()
                .any(|k| k.starts_with("tx-gl-") || k.starts_with("tx-pin-"))
        );
    }
    Ok(())
}

#[test]
fn online_gc_retries_gate_contention_but_not_storage_errors() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    let db = db.into_graph_store()?.enable_online_gc()?;
    db.update("live", ADD)?;
    let puts = || store.lock().unwrap().head_puts.len();
    let initial = puts();
    store.lock().unwrap().next = Some(Fault::Reject(StatusCode::PRECONDITION_FAILED));
    db.reclaim_online()?;
    assert_eq!(puts(), initial + 3);
    let before = puts();
    store.lock().unwrap().next = Some(Fault::Reject(StatusCode::SERVICE_UNAVAILABLE));
    assert!(db.reclaim_online().is_err());
    assert_eq!(puts(), before + 1);
    assert_eq!(
        db.read(None)?.query("ASK { <urn:a> <urn:p> 1 }")?,
        crate::query::Answer::Ask(true)
    );
    Ok(())
}

#[test]
fn online_gc_reads_cold_unchanged_tips_before_locking() -> Result<()> {
    let (db, store, _runtime) = database(IfMatch::Verbatim, false)?;
    let writer = db.into_graph_store()?.enable_online_gc()?;
    for i in 0..12 {
        writer.update(
            &format!("edit-{i}"),
            &format!("INSERT {{ GRAPH <urn:g{i}> {{ <urn:s> <urn:p> {i} }} }} WHERE {{}}"),
        )?;
    }
    drop(writer);
    let (db, _runtime2) = client(IfMatch::Verbatim, store.clone())?;
    let collector = db.into_graph_store()?;
    let before = store.lock().unwrap().tip_gets;
    collector.reclaim_online()?;
    {
        let counts = store.lock().unwrap();
        assert_eq!(counts.tip_gets - before, 12);
        assert_eq!(counts.fenced_tip_gets, 0);
    }
    assert_eq!(
        collector
            .read(None)?
            .query("ASK { GRAPH <urn:g11> { <urn:s> <urn:p> 11 } }")?,
        crate::query::Answer::Ask(true)
    );
    Ok(())
}
