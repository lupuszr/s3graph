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
    objects: HashMap<String, Bytes>,
    bare_only: bool,
    head_puts: Vec<String>,
    head_tags: Option<Vec<&'static str>>,
    put_tags: Option<Vec<&'static str>>,
    head_gets: usize,
    next: Option<Fault>,
    checksum: Option<&'static str>,
    immutable_puts: usize,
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
            (Some(t), None) if key == "HEAD" && t != "*" => t.to_str().unwrap(),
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
            Some(old) if key == "HEAD" => {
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
    let mut store = store.lock().unwrap();
    if uri.path() == "/bucket" && method == Method::GET {
        let filter = uri
            .query()
            .unwrap()
            .strip_prefix("list-type=2&prefix=db%2F")
            .unwrap();
        let mut xml = String::from("<ListBucketResult><IsTruncated>false</IsTruncated>");
        for key in store.objects.keys().filter(|k| k.starts_with(filter)) {
            xml.push_str(&format!("<Contents><Key>db/{key}</Key></Contents>"));
        }
        xml.push_str("</ListBucketResult>");
        return xml.into_response();
    }
    let key = uri.path().strip_prefix("/bucket/db/").unwrap();
    match method {
        Method::PUT => {
            if store.reject.is_some_and(|prefix| key.starts_with(prefix)) {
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
            assert!(key.starts_with("tx-data-") || key.starts_with("tx-version-"));
            assert!(
                headers[header::AUTHORIZATION]
                    .to_str()
                    .unwrap()
                    .contains("host;x-amz-checksum-sha256;x-amz-content-sha256;x-amz-date")
            );
            assert_eq!(digest, &STANDARD.encode(hex::decode(hash(&body)).unwrap()));
            store.immutable_puts += 1;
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
                let bytes = data.slice(a.parse::<usize>().unwrap()..=b.parse::<usize>().unwrap());
                return (
                    StatusCode::PARTIAL_CONTENT,
                    [(
                        header::CONTENT_RANGE,
                        format!("bytes {range}/{}", data.len()),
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
    let app = Router::new().fallback(handle).with_state(store);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
    let host = listener.local_addr()?.to_string();
    runtime.spawn(async move { axum::serve(listener, app).await.unwrap() });
    let db = Database::s3(S3 {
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
    })?;
    Ok((db, runtime))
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
