//! Compare retained snapshots and conditionally publish a reviewed restore.
use super::{
    Error, Shared, check_origin, header_value, identifier, protocol, slot, write_response,
};
use axum::{
    body::{Body, to_bytes},
    extract::{RawQuery, State},
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::atomic::Ordering::Relaxed;

fn versions(query: &str, first: &str, second: &str) -> Result<(u64, Option<u64>), Error> {
    let (mut a, mut b) = (None, None);
    for pair in protocol::fields(query) {
        let (name, value) = pair?;
        let field = match name.as_str() {
            k if k == first && a.is_none() => &mut a,
            k if k == second && b.is_none() => &mut b,
            _ => return Err(Error::bad("unexpected or duplicate parameter")),
        };
        *field = Some(protocol::version(&value)?);
    }
    Ok((a.ok_or(Error::bad("missing version parameter"))?, b))
}

pub(super) async fn diff(
    State(s): State<Shared>,
    RawQuery(query): RawQuery,
) -> Result<Response, Error> {
    let (from, to) = versions(query.as_deref().unwrap_or(""), "from", "to")?;
    let permit = slot(&s)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let diff = match to {
            Some(to) => s.db.diff(from, to),
            None => s.db.diff_to_latest(from),
        }
        .map_err(Error::database)?;
        let body = serde_json::to_vec(&diff).map_err(|_| Error::INTERNAL)?;
        Ok((
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            body,
        )
            .into_response())
    })
    .await
    .map_err(|_| Error::INTERNAL)?
}

pub(super) async fn restore(
    State(s): State<Shared>,
    req: Request<Body>,
) -> Result<Response, Error> {
    check_origin(req.headers())?;
    let id = identifier(Some(
        header_value(req.headers(), "idempotency-key")?
            .ok_or(Error::bad("restore requires Idempotency-Key"))?,
    ))?;
    let (version, expected) = versions(req.uri().query().unwrap_or(""), "version", "expected")?;
    let expected = expected.ok_or(Error::bad("restore requires the expected current version"))?;
    let deadline = tokio::time::Instant::now() + s.upload_timeout;
    let permit = tokio::time::timeout_at(deadline, s.admission.write(&s, 0))
        .await
        .map_err(|_| Error(StatusCode::REQUEST_TIMEOUT, "write admission timed out"))??;
    tokio::time::timeout_at(deadline, to_bytes(req.into_body(), 0))
        .await
        .map_err(|_| Error(StatusCode::REQUEST_TIMEOUT, "request upload timed out"))?
        .map_err(|_| Error::bad("restore expects an empty body"))?;

    // A restore cannot be grouped with, or rebased over, another write.
    let db = s.db.clone();
    let key = id.clone();
    s.metrics.updates.fetch_add(1, Relaxed);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        db.restore_if_current(&key, version, expected)
            .map(|commit| (commit, 0))
            .map_err(Error::database)
    })
    .await
    .map_err(|_| Error::INTERNAL)?;
    write_response(&s, &id, result)
}
