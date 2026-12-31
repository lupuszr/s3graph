//! Bounded handoff from asynchronous HTTP frames to a blocking RDF parser.
use super::{
    Error,
    protocol::{Kind, Request},
};
use axum::{
    body::{Body, Bytes},
    http::StatusCode,
};
use bytes::Buf;
use http_body_util::BodyExt;
use s3graph::tx::{ParsedUpload, PreparedUpload};
use std::io::{self, Read};
use tokio::sync::mpsc;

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
    let mut seen = 0usize;
    // Start only when data arrives. A slow client that has only sent
    // headers must not occupy a blocking parser thread.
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
        if data.is_empty() {
            continue;
        }
        let (tx, _) = worker.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel(2);
            let src = Frames {
                current: Bytes::new(),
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
        return Ok(Request::bytes(kind, Bytes::new()));
    };
    let _ = tx.send(None).await;
    // Preserve a document rejection until the HTTP layer has checked the
    // endpoint, origin and request ID. Transport errors still stop here.
    let upload = match worker.await.map_err(|_| Error::INTERNAL)? {
        Ok(ParsedUpload::Insert(data)) => Ok(data),
        Ok(ParsedUpload::General(bytes)) => return Ok(Request::bytes(kind, bytes.into())),
        Err(e) => Err(Error::database(e)),
    };
    Ok(Request {
        upload: Some(upload),
        ..Request::bytes(kind, Bytes::new())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_writes_stream_even_one_triple_regardless_of_framing() {
        for (kind, doc) in [
            (Kind::Update, "INSERT DATA { <urn:s> <urn:p> 1 }"),
            (Kind::NQuads, "<urn:s> <urn:p> <urn:o> ."),
        ] {
            for len in [Some(doc.len() as u64), None] {
                let request = receive(kind, Body::from(doc), len, doc.len(), None)
                    .await
                    .unwrap();
                assert!(matches!(request.upload, Some(Ok(_))) && request.text.is_empty());
            }
        }
        let edit = "CLEAR GRAPH <urn:g>";
        let request = receive(Kind::Update, Body::from(edit), None, edit.len(), None)
            .await
            .unwrap();
        assert!(request.upload.is_none());
        assert_eq!(request.sparql().unwrap(), edit);
    }
}
