//! Bounded handoff from asynchronous HTTP frames to a blocking RDF parser.
use super::{
    Error,
    protocol::{Kind, Request},
};
use axum::{
    body::{Body, Bytes, to_bytes},
    http::StatusCode,
};
use bytes::{Buf, BytesMut};
use http_body_util::BodyExt;
use s3graph::tx::{ParsedUpload, PreparedUpload};
use std::io::{self, Read};
use tokio::sync::mpsc;

const SMALL: usize = 512 << 10;
const FRAME: usize = 64 << 10;
const TOO_LARGE: Error = Error(StatusCode::PAYLOAD_TOO_LARGE, "request too large");

struct Frames {
    current: Bytes,
    rx: mpsc::Receiver<Option<Bytes>>,
    eof: bool,
}

impl Read for Frames {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() || self.eof {
            return Ok(0);
        }
        while self.current.is_empty() {
            match self.rx.blocking_recv() {
                Some(Some(data)) => self.current = data,
                Some(None) => {
                    self.eof = true;
                    return Ok(0);
                }
                None => return Err(io::ErrorKind::UnexpectedEof.into()),
            }
        }
        let n = dst.len().min(self.current.len());
        self.current.copy_to_slice(&mut dst[..n]);
        Ok(n)
    }
}

pub(super) async fn receive(
    kind: Kind,
    mut body: Body,
    length: Option<u64>,
    limit: usize,
    credit: Option<std::sync::Arc<tokio::sync::OwnedSemaphorePermit>>,
) -> Result<Request, Error> {
    if let Some(n) = length.filter(|&n| n <= SMALL as u64) {
        let bytes = to_bytes(body, SMALL.min(limit))
            .await
            .map_err(|_| Error::bad("incomplete request body"))?;
        if bytes.len() as u64 != n {
            return Err(Error::bad("incomplete request body"));
        }
        return Ok(Request::bytes(kind, bytes));
    }

    let mut seen = 0usize;
    // With chunked transfer, wait for the threshold before starting a worker.
    let mut initial = BytesMut::new();
    let mut worker = None;
    while let Some(frame) = body.frame().await {
        let Ok(mut data) = frame
            .map_err(|_| Error::bad("incomplete request body"))?
            .into_data()
        else {
            continue;
        };
        seen = seen
            .checked_add(data.len())
            .filter(|n| *n <= limit)
            .ok_or(TOO_LARGE)?;
        if length.is_none() && seen <= SMALL {
            initial.extend_from_slice(&data);
            continue;
        }
        let (tx, _) = worker.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel(2);
            let src = Frames {
                current: initial.split().freeze(),
                rx,
                eof: false,
            };
            let credit = credit.clone();
            let task = tokio::task::spawn_blocking(move || {
                let _credit = credit;
                if kind == Kind::NQuads {
                    PreparedUpload::nquads(src, length).map(ParsedUpload::Insert)
                } else {
                    PreparedUpload::sparql(src, length)
                }
            });
            (tx, task)
        });
        // A parser that has already rejected the input can close its end.
        // Drain the request under the same timeout and byte limit.
        while !data.is_empty() && !tx.is_closed() {
            let _ = tx.send(Some(data.split_to(FRAME.min(data.len())))).await;
        }
    }
    if length.is_some_and(|n| n != seen as u64) {
        return Err(Error::bad("incomplete request body"));
    }
    let Some((tx, worker)) = worker else {
        return Ok(Request::bytes(kind, initial.freeze()));
    };
    let _ = tx.send(None).await;
    let result = worker
        .await
        .map_err(|_| Error::INTERNAL)?
        .map_err(Error::database)?;
    Ok(match result {
        ParsedUpload::Insert(data) => Request {
            upload: Some(data),
            ..Request::bytes(kind, Bytes::new())
        },
        ParsedUpload::General(bytes) => Request::bytes(kind, bytes.into()),
    })
}
