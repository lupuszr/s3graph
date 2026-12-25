//! Loopback-only HTTP control. One persistent Store and one transaction per update.
use anyhow::{Result, bail};
use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use bytes::Bytes;
use http_body_util::BodyExt;
use oxigraph::{
    io::RdfFormat,
    sparql::{QueryResults, SparqlEvaluator},
    store::Store,
};
use sparesults::{QueryResultsFormat, QueryResultsSerializer};
use std::{
    io::{self, BufWriter, Read, Write},
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

#[derive(Clone)]
struct App {
    store: Store,
    serial: Option<Arc<Mutex<()>>>,
}

// Oxigraph's N-Quads loader consumes a blocking reader. Poll the next HTTP
// frame only when that parser needs it, propagating disconnects as errors.
struct Input(Body, Bytes);
impl Read for Input {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        while self.1.is_empty() {
            let Some(frame) = tokio::runtime::Handle::current().block_on(self.0.frame()) else {
                return Ok(0);
            };
            if let Ok(data) = frame.map_err(io::Error::other)?.into_data() {
                self.1 = data;
            }
        }
        let n = output.len().min(self.1.len());
        output[..n].copy_from_slice(&self.1.split_to(n));
        Ok(n)
    }
}
async fn update(State(app): State<App>, headers: HeaderMap, body: Body) -> StatusCode {
    let kind = headers.get(header::CONTENT_TYPE).cloned();
    let result = tokio::task::spawn_blocking(move || -> Result<()> {
        let _lock = app.serial.as_ref().map(|m| m.lock().unwrap());
        let mut input = Input(body, Bytes::new());
        match kind.as_ref().and_then(|v| v.to_str().ok()) {
            Some("application/n-quads") => app.store.load_from_reader(RdfFormat::NQuads, input)?,
            Some("application/sparql-update") => {
                let mut text = String::new();
                input.read_to_string(&mut text)?;
                SparqlEvaluator::new()
                    .parse_update(&text)?
                    .on_store(&app.store)
                    .execute()?
            }
            _ => bail!("unsupported Content-Type"),
        }
        Ok(())
    })
    .await;
    if matches!(result, Ok(Ok(()))) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

// Backpressure also bounds memory when a client stops reading.
struct Chunks(mpsc::Sender<Bytes>);
impl Write for Chunks {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Bytes::copy_from_slice(bytes))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
async fn query(State(app): State<App>, body: Bytes) -> Response {
    let (tx, mut rx) = mpsc::channel(2);
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let QueryResults::Solutions(rows) = SparqlEvaluator::new()
            .parse_query(std::str::from_utf8(&body)?)?
            .on_store(&app.store)
            .execute()?
        else {
            bail!("expected SELECT")
        };
        let mut out = QueryResultsSerializer::from_format(QueryResultsFormat::Json)
            .serialize_solutions_to_writer(
                BufWriter::with_capacity(65536, Chunks(tx)),
                rows.variables().to_vec(),
            )?;
        for row in rows {
            out.serialize(&row?)?;
        }
        out.finish()?.flush()?;
        Ok(())
    });
    let stream = async_stream::stream! {
        while let Some(chunk) = rx.recv().await {yield Ok::<_,io::Error>(chunk);}
        if !matches!(worker.await, Ok(Ok(()))) {
            yield Err(io::Error::other("Oxigraph SELECT failed"));
        }
    };
    (
        [(header::CONTENT_TYPE, "application/sparql-results+json")],
        Body::from_stream(stream),
    )
        .into_response()
}

#[tokio::main]
async fn main() -> Result<()> {
    let store = Store::open("rocks")?;
    if std::env::args().any(|a| a == "--optimize") {
        store.optimize()?;
        store.flush()?;
        return Ok(());
    }
    let serial = std::env::args()
        .any(|a| a == "--serial")
        .then(|| Arc::new(Mutex::new(())));
    let router = Router::new()
        .route("/health", get(|| async { "ok\n" }))
        .route("/update", post(update))
        .route("/query", post(query))
        .layer(DefaultBodyLimit::disable())
        .with_state(App {
            store: store.clone(),
            serial,
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("{}", listener.local_addr()?.port());
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::task::spawn_blocking(|| io::stdin().read_exact(&mut [0])).await;
        })
        .await?;
    store.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn framed_nquads_and_streamed_results() -> Result<()> {
        let app = App {
            store: Store::new()?,
            serial: None,
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/n-quads".parse()?);
        let data = Body::from_stream(async_stream::stream! {
            for byte in "<urn:a> <urn:p> \"č\"@sr <urn:g> .\n".bytes() {
                yield Ok::<_,io::Error>(Bytes::from(vec![byte]));
            }
        });
        assert_eq!(
            update(State(app.clone()), headers.clone(), data).await,
            StatusCode::NO_CONTENT
        );
        let truncated = Body::from_stream(async_stream::stream! {
            yield Ok(Bytes::from_static(b"<urn:new> <urn:p> <urn:b> <urn:g> .\n"));
            yield Err(io::Error::other("disconnected"));
        });
        assert_eq!(
            update(State(app.clone()), headers, truncated).await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(app.store.len()?, 1);
        let reply = query(
            State(app),
            Bytes::from_static(b"SELECT ?o WHERE { GRAPH <urn:g> { ?s ?p ?o }}"),
        )
        .await;
        let bytes = reply.into_body().collect().await?.to_bytes();
        assert!(std::str::from_utf8(&bytes)?.contains("č"));
        Ok(())
    }
}
