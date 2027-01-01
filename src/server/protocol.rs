//! Decode SPARQL protocol requests without reformatting direct POST bodies.
use super::Error;
use axum::{
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
};
use percent_encoding::percent_decode_str;
use sparesults::QueryResultsFormat;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Kind {
    Query,
    Update,
    NQuads,
    Batch,
}

const N_QUADS: [&str; 3] = ["application/n-quads", "text/n-quads", "text/x-nquads"];

pub(super) enum Snapshot {
    Version(u64),
    Time(u64),
    Revision(String, String),
}

pub(super) struct Request {
    pub kind: Kind,
    pub text: Bytes,
    pub batch: Vec<String>,
    pub upload: Option<Result<s3graph::tx::PreparedUpload, Error>>,
    pub snapshot: Option<Snapshot>,
}

pub(super) fn header_value<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|v| v.to_str().map_err(|_| Error::bad("invalid header")))
        .transpose()?;
    if values.next().is_some() {
        return Err(Error::bad("duplicate header"));
    }
    Ok(value)
}

fn decode(s: &str) -> Result<String, Error> {
    let raw = s.as_bytes();
    for (i, b) in raw.iter().enumerate() {
        if *b == b'%'
            && !raw
                .get(i + 1..i + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        {
            return Err(Error::bad("invalid percent encoding"));
        }
    }
    percent_decode_str(&s.replace('+', " "))
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| Error::bad("invalid UTF-8"))
}

pub(super) fn fields(data: &str) -> impl Iterator<Item = Result<(String, String), Error>> {
    data.split('&').filter(|s| !s.is_empty()).map(|s| {
        let (key, value) = s.split_once('=').ok_or(Error::bad("expected name=value"))?;
        Ok((decode(key)?, decode(value)?))
    })
}

pub(super) fn version(value: &str) -> Result<u64, Error> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::bad("expected an unsigned version number"));
    }
    value
        .parse()
        .map_err(|_| Error::bad("expected an unsigned version number"))
}

// Share the selector between the URL and form body so parameters cannot
// override each other. A direct POST always carries the operation in its body.
fn parameters(
    data: &str,
    snapshot: &mut Option<Snapshot>,
    url_only: bool,
) -> Result<Option<Request>, Error> {
    let mut operation = None;
    let (mut graph, mut revision) = (None, None);
    for pair in fields(data) {
        let (key, value) = pair?;
        match key.as_str() {
            "graph" if graph.is_none() => graph = Some(graph_name(value)?),
            "revision" if revision.is_none() => revision = Some(revision_id(value)?),
            "version" | "at" if snapshot.is_some() => {
                return Err(Error::bad("specify version or at only once"));
            }
            "version" => *snapshot = Some(Snapshot::Version(version(&value)?)),
            "at" => {
                *snapshot = Some(Snapshot::Time(crate::parse_timestamp(&value).map_err(
                    |_| Error::bad("expected an RFC 3339 timestamp since 1970 with a time zone"),
                )?))
            }
            "query" | "update" if !url_only && operation.is_none() => {
                let kind = if key == "query" {
                    Kind::Query
                } else {
                    Kind::Update
                };
                operation = Some(Request::bytes(kind, value.into()));
            }
            _ => return Err(Error::bad("unexpected or duplicate parameter")),
        }
    }
    match (graph, revision) {
        (None, None) => (),
        (Some(g), Some(r)) if snapshot.is_none() => *snapshot = Some(Snapshot::Revision(g, r)),
        _ => {
            return Err(Error::bad(
                "use graph and revision together without version or at",
            ));
        }
    }
    Ok(operation)
}

pub(super) fn graph_name(name: String) -> Result<String, Error> {
    if !name.is_empty() {
        oxrdf::NamedNodeRef::new(&name).map_err(|_| Error::bad("invalid graph IRI"))?;
    }
    Ok(name)
}
pub(super) fn revision_id(id: String) -> Result<String, Error> {
    if id.len() != 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Error::bad("invalid graph revision"));
    }
    Ok(id)
}

impl Request {
    pub(super) fn bytes(kind: Kind, text: Bytes) -> Self {
        Self {
            kind,
            text,
            upload: None,
            batch: Vec::new(),
            snapshot: None,
        }
    }
    pub(super) fn update<'a>(&'a self, id: &'a str) -> Result<s3graph::tx::GroupUpdate<'a>, Error> {
        use s3graph::tx::GroupUpdate;
        Ok(if let Some(data) = &self.upload {
            GroupUpdate::Upload {
                id,
                data: data.as_ref().map_err(|e| *e)?,
            }
        } else if self.kind == Kind::Batch {
            GroupUpdate::Batch {
                id,
                updates: &self.batch,
            }
        } else if self.kind == Kind::NQuads {
            GroupUpdate::NQuads {
                id,
                bytes: &self.text,
            }
        } else {
            GroupUpdate::Sparql {
                id,
                text: self.sparql()?,
            }
        })
    }

    pub async fn parse(
        parts: &Parts,
        body: Body,
        limit: usize,
        credit: Option<std::sync::Arc<tokio::sync::OwnedSemaphorePermit>>,
    ) -> Result<Self, Error> {
        let qs = parts.uri.query().unwrap_or("");
        let mut snapshot = None;
        let missing = Error::bad("expected query or update");
        let mut request = if parts.method == Method::GET {
            parameters(qs, &mut snapshot, false)?.ok_or(missing)?
        } else if parts.method == Method::POST {
            parameters(qs, &mut snapshot, true)?;
            let media = header_value(&parts.headers, "content-type")?
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if parts.headers.contains_key(header::CONTENT_ENCODING) {
                return Err(Error(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "unsupported content encoding",
                ));
            }
            let kind = match media.as_str() {
                "application/sparql-query" => Some(Kind::Query),
                "application/sparql-update" => Some(Kind::Update),
                "application/vnd.s3graph.sparql-batch+json" => Some(Kind::Batch),
                media if N_QUADS.contains(&media) => Some(Kind::NQuads),
                "application/x-www-form-urlencoded" => None,
                _ => {
                    return Err(Error(
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        "expected SPARQL, N-Quads or URL-encoded form",
                    ));
                }
            };
            let length = header_value(&parts.headers, "content-length")?
                .map(|s| {
                    s.parse::<u64>()
                        .map_err(|_| Error::bad("invalid content length"))
                })
                .transpose()?;
            if length.is_some_and(|n| n > limit as u64) {
                return Err(Error(StatusCode::PAYLOAD_TOO_LARGE, "request too large"));
            }
            if let Some(kind @ (Kind::NQuads | Kind::Update)) = kind {
                if snapshot.is_some() {
                    return Err(Error::bad("snapshot selection is for queries only"));
                }
                super::upload::receive(kind, body, length, limit, credit).await?
            } else {
                let raw = to_bytes(body, limit).await.map_err(|_| {
                    Error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "cannot read request within byte limit",
                    )
                })?;
                match kind {
                    Some(kind) => Request::bytes(kind, raw),
                    None => parameters(
                        std::str::from_utf8(&raw).map_err(|_| Error::bad("invalid UTF-8"))?,
                        &mut snapshot,
                        false,
                    )?
                    .ok_or(missing)?,
                }
            }
        } else {
            return Err(Error(
                StatusCode::METHOD_NOT_ALLOWED,
                "expected GET or POST",
            ));
        };
        if request.text.len() > limit {
            return Err(Error(StatusCode::PAYLOAD_TOO_LARGE, "request too large"));
        }
        if request.upload.is_none()
            && request.kind != Kind::NQuads
            && request.text.iter().all(u8::is_ascii_whitespace)
        {
            return Err(Error::bad("empty SPARQL operation"));
        }
        if request.kind != Kind::Query && parts.method != Method::POST {
            return Err(Error(
                StatusCode::METHOD_NOT_ALLOWED,
                "updates require POST",
            ));
        }
        if matches!(
            (parts.uri.path(), request.kind),
            ("/query", Kind::Update | Kind::NQuads | Kind::Batch) | ("/update", Kind::Query)
        ) {
            return Err(Error::bad("operation does not match endpoint"));
        }
        if snapshot.is_some() && request.kind != Kind::Query {
            return Err(Error::bad("snapshot selection is for queries only"));
        }
        if request.kind == Kind::Batch {
            request.batch = serde_json::from_slice(&request.text)
                .map_err(|_| Error::bad("expected a JSON array of SPARQL updates"))?;
            if request.batch.is_empty() || request.batch.iter().any(|s| s.trim().is_empty()) {
                return Err(Error::bad("empty SPARQL batch or document"));
            }
            request.text = Bytes::new();
        }
        request.snapshot = snapshot;
        Ok(request)
    }
    pub fn sparql(&self) -> Result<&str, Error> {
        std::str::from_utf8(&self.text).map_err(|_| Error::bad("invalid UTF-8"))
    }
}

pub(super) fn accept(headers: &HeaderMap) -> Result<String, Error> {
    let values = headers
        .get_all(header::ACCEPT)
        .iter()
        .map(|v| v.to_str().map_err(|_| Error::bad("invalid Accept")))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if values.is_empty() {
        "*/*".into()
    } else {
        values.join(",").to_ascii_lowercase()
    })
}

pub(super) fn negotiate(
    accept: &str,
    graph: bool,
) -> Result<(&'static str, Option<QueryResultsFormat>), Error> {
    use QueryResultsFormat::*;
    let formats: &[(&str, Option<QueryResultsFormat>)] = if graph {
        // A SPARQL graph result has no source graph name. Its N-Triples
        // lines are also valid N-Quads with the optional graph label absent.
        &[
            ("application/n-triples", None),
            ("text/turtle", None),
            (N_QUADS[0], None),
            (N_QUADS[1], None),
            (N_QUADS[2], None),
        ]
    } else {
        &[
            ("application/sparql-results+json", Some(Json)),
            ("application/sparql-results+xml", Some(Xml)),
            ("text/csv", Some(Csv)),
            ("text/tab-separated-values", Some(Tsv)),
            ("application/json", Some(Json)),
        ]
    };
    let mut best = None;
    for &(mime, format) in formats {
        let mut priority = None;
        for range in accept.split(',') {
            let mut params = range.split(';');
            let media = params.next().unwrap_or("").trim();
            let rank = if media == mime {
                2
            } else if media == "*/*" {
                0
            } else if media
                .strip_suffix("/*")
                .is_some_and(|family| mime.split('/').next() == Some(family))
            {
                1
            } else {
                continue;
            };
            let mut q = 1.0_f32;
            for arg in params {
                if let Some(v) = arg.trim().strip_prefix("q=") {
                    q = v
                        .parse()
                        .ok()
                        .filter(|x| (0.0..=1.0).contains(x))
                        .ok_or(Error::bad("invalid Accept quality"))?;
                }
            }
            if priority.is_none_or(|p| (rank, q) > p) {
                priority = Some((rank, q));
            }
        }
        if let Some((rank, q)) = priority
            && q > 0.
            && best.is_none_or(|(score, _)| (q, rank) > score)
        {
            best = Some(((q, rank), (mime, format)));
        }
    }
    best.map(|(_, v)| v).ok_or(Error(
        StatusCode::NOT_ACCEPTABLE,
        "no acceptable result format",
    ))
}
