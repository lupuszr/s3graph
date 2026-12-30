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
    next: Option<Fault>,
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
        Method::PUT => store.put(key, &headers, body).into_response(),
        Method::DELETE => {
            store.objects.remove(key);
            StatusCode::NO_CONTENT.into_response()
        }
        Method::GET => {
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
    let app = Router::new().fallback(handle).with_state(store.clone());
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
    Ok((db, store, runtime))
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
