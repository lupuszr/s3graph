//! One blocking producer per query. The bounded channel carries bytes only.
//! The database lease and both non-Send evaluation paths stay on the worker.
mod json;
use super::{
    Error, Shared,
    protocol::{Request, Snapshot, negotiate},
};
use axum::{
    body::Body,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use oxrdf::{Term, Variable};
use s3graph::query::QueryStream;
use s3graph::spareval::CancellationToken;
use sparesults::{QueryResultsFormat, QueryResultsSerializer};
use std::{
    cell::RefCell,
    io::{self, Write},
    sync::{Arc, atomic::Ordering::Relaxed},
};
use tokio::{
    sync::{OwnedSemaphorePermit, mpsc, watch},
    task::JoinHandle,
};

const BLOCK: usize = 16 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Stop {
    Cancelled,
    Timeout,
}
impl Stop {
    fn error(self) -> Error {
        match self {
            Self::Cancelled => Error(StatusCode::CONFLICT, "query cancelled"),
            Self::Timeout => Error(StatusCode::GATEWAY_TIMEOUT, "query deadline exceeded"),
        }
    }
}

pub(super) struct Control {
    token: CancellationToken,
    reason: watch::Sender<Option<Stop>>,
}
impl Control {
    pub(super) fn stop(&self, reason: Stop) -> bool {
        self.reason.send_if_modified(|state| {
            if state.is_some() {
                return false;
            }
            self.token.cancel();
            *state = Some(reason);
            true
        })
    }
    async fn stopped(&self) -> Stop {
        let mut rx = self.reason.subscribe();
        let reason = *rx
            .wait_for(Option::is_some)
            .await
            .expect("sender owned by control");
        reason.unwrap()
    }
}

// This guard moves from the HTTP handler into the response body. Disconnects
// before the first result and abandoned streams must both stop the producer.
struct Client(Arc<Control>);
impl Drop for Client {
    fn drop(&mut self) {
        self.0.stop(Stop::Cancelled);
    }
}

struct Active {
    state: Shared,
    id: String,
    control: Arc<Control>,
    timer: Option<JoinHandle<()>>,
    _permit: OwnedSemaphorePermit,
}
impl Drop for Active {
    fn drop(&mut self) {
        if let Some(t) = &self.timer {
            t.abort();
        }
        self.state.queries.lock().unwrap().remove(&self.id);
        let m = &self.state.metrics;
        match *self.control.reason.borrow() {
            Some(Stop::Timeout) => {
                m.timeouts.fetch_add(1, Relaxed);
            }
            Some(Stop::Cancelled) => {
                m.cancelled.fetch_add(1, Relaxed);
            }
            None => {}
        }
    }
}

struct Chunk {
    bytes: Bytes,
    mime: &'static str,
    version: u64,
    timestamp_micros: Option<u64>,
}
struct Output<'a> {
    active: &'a Active,
    mime: &'static str,
    version: u64,
    timestamp_micros: Option<u64>,
    buf: RefCell<Vec<u8>>,
    rows: std::cell::Cell<u64>,
    tx: mpsc::Sender<Chunk>,
}
impl Drop for Output<'_> {
    fn drop(&mut self) {
        if self.rows.get() > 0 {
            self.active
                .state
                .metrics
                .rows
                .fetch_add(self.rows.get(), Relaxed);
        }
    }
}
impl Output<'_> {
    fn send(&self) -> io::Result<()> {
        let bytes = Bytes::from(self.buf.take());
        let n = bytes.len() as u64;
        let chunk = Chunk {
            bytes,
            mime: self.mime,
            version: self.version,
            timestamp_micros: self.timestamp_micros,
        };
        match self.tx.try_send(chunk) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Err(mpsc::error::TrySendError::Full(chunk)) => {
                // A blocked socket may stop polling its body altogether.
                // Race channel capacity against cancellation on the worker.
                tokio::runtime::Handle::current().block_on(async {
                    tokio::select! {
                        biased;
                        _ = self.active.control.stopped() => Err(io::ErrorKind::TimedOut),
                        sent = self.tx.send(chunk) => sent.map_err(|_|io::ErrorKind::BrokenPipe),
                    }
                })?;
            }
        }
        self.active.state.metrics.bytes.fetch_add(n, Relaxed);
        Ok(())
    }
    fn row(&self, first: bool) -> io::Result<()> {
        if self.active.state.batch_rows {
            self.rows.set(self.rows.get() + 1);
        } else {
            self.active.state.metrics.rows.fetch_add(1, Relaxed);
        }
        if self.active.control.token.is_cancelled() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if first {
            self.send()?;
        }
        Ok(())
    }
}
impl Write for &Output<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = {
            let mut buf = self.buf.borrow_mut();
            if buf.capacity() == 0 {
                buf.reserve_exact(BLOCK);
            }
            let n = data.len().min(BLOCK - buf.len());
            buf.extend_from_slice(&data[..n]);
            n
        };
        if self.buf.borrow().len() == BLOCK {
            self.send()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.borrow().is_empty() {
            self.send()?;
        }
        Ok(())
    }
}

fn serialize(
    stream: QueryStream<'_, Term>,
    format: Option<QueryResultsFormat>,
    mut out: &Output<'_>,
) -> anyhow::Result<()> {
    match stream {
        QueryStream::Ask(value) => {
            QueryResultsSerializer::from_format(format.unwrap())
                .serialize_boolean_to_writer(out, value)?;
        }
        QueryStream::Select { vars, rows }
            if out.active.state.fast_json && format == Some(QueryResultsFormat::Json) =>
        {
            json::select(out, &vars, rows, |first| out.row(first))?;
        }
        QueryStream::Select { vars, rows } => {
            let variables = vars
                .into_iter()
                .map(Variable::new)
                .collect::<Result<Vec<_>, _>>()?;
            let mut serializer = QueryResultsSerializer::from_format(format.unwrap())
                .serialize_solutions_to_writer(out, variables.clone())?;
            for (i, row) in rows.enumerate() {
                let row = row?;
                serializer.serialize(
                    variables
                        .iter()
                        .zip(&row)
                        .filter_map(|(v, t)| t.as_ref().map(|t| (v, t))),
                )?;
                out.row(i == 0)?;
            }
            serializer.finish()?;
        }
        QueryStream::Graph(lines) => {
            for (i, line) in lines.enumerate() {
                writeln!(out, "{}", line?)?;
                out.row(i == 0)?;
            }
        }
    }
    // An empty graph still needs to announce its version and media type.
    out.send()?;
    Ok(())
}

impl Active {
    fn produce(&self, req: Request, accept: &str, tx: mpsc::Sender<Chunk>) -> Result<(), Error> {
        let db = &self.state.graphs;
        let text = req.sparql()?;
        let union = self.state.union;
        let mut snap = match &req.snapshot {
            None => db.query(None, None, text, union),
            Some(Snapshot::Version(v)) => db.query(Some(*v), None, text, union),
            Some(Snapshot::Time(t)) => db.query(None, Some(*t), text, union),
            Some(Snapshot::Revision(g, r)) => db.query_revision(g, r, text, union),
        }
        .map_err(Error::database)?;
        // The parsed query owns its terms. Release the potentially large
        // request before cloning the algebra and streaming results.
        drop(req.text);
        snap.set_optimizations(self.state.optimizations);
        snap.set_cancellation_token(self.control.token.clone());
        let stream = snap.execute_rdf_stream().map_err(Error::database)?;
        let (mime, format) = negotiate(accept, matches!(stream, QueryStream::Graph(_)))?;
        let out = Output {
            active: self,
            mime,
            version: snap.version,
            timestamp_micros: snap.timestamp_micros,
            buf: RefCell::default(),
            rows: Default::default(),
            tx,
        };
        serialize(stream, format, &out).map_err(Error::database)
    }
}

struct Transfer {
    client: Client,
    rx: mpsc::Receiver<Chunk>,
    worker: JoinHandle<Result<(), Error>>,
}
impl Transfer {
    async fn next(&mut self) -> Result<Option<Chunk>, Error> {
        tokio::select! {
            biased;
            stop=self.client.0.stopped()=>Err(stop.error()),
            chunk=self.rx.recv()=>match chunk{
                Some(data)=>Ok(Some(data)),
                None=>{
                    // A worker error or panic must never look like a clean EOF.
                    (&mut self.worker).await.map_err(|_|Error::INTERNAL)??;
                    Ok(None)
                }
            }
        }
    }
}

pub(super) async fn query(
    state: Shared,
    req: Request,
    id: String,
    accept: String,
    permit: OwnedSemaphorePermit,
) -> Result<Response, Error> {
    let control = Arc::new(Control {
        token: CancellationToken::new(),
        reason: watch::channel(None).0,
    });
    {
        let mut active = state.queries.lock().unwrap();
        if active.contains_key(&id) {
            return Err(Error(StatusCode::CONFLICT, "query ID already active"));
        }
        active.insert(id.clone(), control.clone());
    }
    state.metrics.queries.fetch_add(1, Relaxed);
    let timeout = state.timeout;
    let timer = (!timeout.is_zero()).then(|| {
        let control = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            control.stop(Stop::Timeout);
        })
    });
    let revision = match &req.snapshot {
        Some(Snapshot::Revision(_, id)) => Some(id.clone()),
        _ => None,
    };
    let graph_mode = state.graphs.remote() || state.graphs.graph_history() || revision.is_some();
    let active = Active {
        state,
        id: id.clone(),
        control: control.clone(),
        timer,
        _permit: permit,
    };
    let (tx, rx) = mpsc::channel(2);
    let worker = tokio::task::spawn_blocking(move || {
        let result = active.produce(req, &accept, tx);
        if result.is_err() && !active.control.token.is_cancelled() {
            active.state.metrics.errors.fetch_add(1, Relaxed);
        }
        result
    });
    let mut transfer = Transfer {
        client: Client(control),
        rx,
        worker,
    };
    let first = transfer.next().await?.ok_or(Error::INTERNAL)?;
    let timestamp = crate::timestamp(first.timestamp_micros);
    let headers = [
        ("x-query-id", id),
        ("x-s3graph-version", first.version.to_string()),
    ];
    let body = Body::from_stream(async_stream::stream! {
        yield Ok::<_,io::Error>(first.bytes);
        loop {
            match transfer.next().await {
                Ok(Some(chunk))=>yield Ok(chunk.bytes),
                Ok(None)=>break,
                Err(e)=>{yield Err(io::Error::other(e.1));break;}
            }
        }
    });
    let mut response = (
        headers,
        [
            (header::CONTENT_TYPE, first.mime),
            (header::CACHE_CONTROL, "no-store"),
            (header::VARY, "Accept"),
        ],
        body,
    )
        .into_response();
    if graph_mode && first.version == 0 {
        response.headers_mut().remove("x-s3graph-version");
    }
    if let Some(id) = revision {
        response.headers_mut().insert(
            "x-s3graph-revision",
            id.parse().map_err(|_| Error::INTERNAL)?,
        );
    }
    if let Some(timestamp) = timestamp {
        response.headers_mut().insert(
            "x-s3graph-timestamp",
            timestamp.parse().map_err(|_| Error::INTERNAL)?,
        );
    }
    Ok(response)
}
