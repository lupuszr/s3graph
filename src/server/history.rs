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
        let diff = s.graphs.diff(from, to).map_err(Error::database)?;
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
    let (version, expected) = versions(req.uri().query().unwrap_or(""), "version", "expected")?;
    let expected = expected.ok_or(Error::bad("restore requires the expected current version"))?;
    restore_with(s, req, move |db, id| {
        db.restore(id, version, Some(expected))
    })
    .await
}

pub(super) async fn revisions(
    State(s): State<Shared>,
    RawQuery(query): RawQuery,
) -> Result<Response, Error> {
    let mut fields = protocol::fields(query.as_deref().unwrap_or(""));
    let (k, v) = fields.next().ok_or(Error::bad("missing graph"))??;
    if k != "graph" || fields.next().is_some() {
        return Err(Error::bad("expected only graph"));
    }
    let graph = protocol::graph_name(v)?;
    let permit = slot(&s)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let revisions = s.graphs.graph_revisions(&graph).map_err(Error::database)?;
        let body = serde_json::to_vec(&revisions).map_err(|_| Error::INTERNAL)?;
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

pub(super) async fn restore_graph(
    State(s): State<Shared>,
    req: Request<Body>,
) -> Result<Response, Error> {
    let (mut graph, mut revision, mut expected) = (None, None, None);
    for pair in protocol::fields(req.uri().query().unwrap_or("")) {
        let (k, v) = pair?;
        match k.as_str() {
            "graph" if graph.is_none() => graph = Some(protocol::graph_name(v)?),
            "revision" if revision.is_none() => revision = Some(protocol::revision_id(v)?),
            "expected" if expected.is_none() => expected = Some(protocol::revision_id(v)?),
            _ => return Err(Error::bad("unexpected or duplicate parameter")),
        }
    }
    let (Some(graph), Some(revision), Some(expected)) = (graph, revision, expected) else {
        return Err(Error::bad("expected graph, revision and expected"));
    };
    restore_with(s, req, move |db, id| {
        db.restore_graph(id, &graph, &revision, &expected)
    })
    .await
}

async fn restore_with(
    s: Shared,
    req: Request<Body>,
    restore: impl FnOnce(&s3graph::tx::GraphDatabase, &str) -> anyhow::Result<s3graph::tx::Commit>
    + Send
    + 'static,
) -> Result<Response, Error> {
    check_origin(req.headers())?;
    let id = identifier(Some(
        header_value(req.headers(), "idempotency-key")?
            .ok_or(Error::bad("restore requires Idempotency-Key"))?,
    ))?;
    let deadline = tokio::time::Instant::now() + s.upload_timeout;
    let permit = tokio::time::timeout_at(deadline, s.admission.write(&s, 0))
        .await
        .map_err(|_| Error(StatusCode::REQUEST_TIMEOUT, "write admission timed out"))??;
    tokio::time::timeout_at(deadline, to_bytes(req.into_body(), 0))
        .await
        .map_err(|_| Error(StatusCode::REQUEST_TIMEOUT, "request upload timed out"))?
        .map_err(|_| Error::bad("restore expects an empty body"))?;

    // A restore cannot be grouped with, or rebased over, another write.
    let db = s.graphs.clone();
    let key = id.clone();
    s.metrics.updates.fetch_add(1, Relaxed);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        restore(&db, &key)
            .map(|commit| (commit, 0))
            .map_err(Error::database)
    })
    .await
    .map_err(|_| Error::INTERNAL)?;
    write_response(&s, &id, true, result)
}
