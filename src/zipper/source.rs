//! Explicit sources only. RDF links never authorize a network request.
use super::*;
use crate::{reader::Reader, spareval::QueryableDataset};
use reqwest::blocking::Client;
use sparesults::{QueryResultsFormat, QueryResultsParser, ReaderQueryResultsParserOutput};
use std::io::Read;

#[derive(Clone, Copy)]
pub(crate) struct Gate {
    deadline: Instant,
    stopped: Option<Stop>,
    reads: u64,
    bytes: u64,
}
impl Gate {
    fn stop(mut self, rd: &Reader, reason: Stop) -> Result<()> {
        self.stopped = Some(reason);
        rd.traversal.set(Some(self));
        Err(reason.into())
    }
    pub(crate) fn time(self, rd: &Reader) -> Result<()> {
        if Instant::now() >= self.deadline {
            return self.stop(rd, Stop::Time);
        }
        Ok(())
    }
    pub(crate) fn check(self, rd: &Reader, reads: u64, bytes: u64, n: u64) -> Result<()> {
        self.time(rd)?;
        if reads >= self.reads {
            return self.stop(rd, Stop::Requests);
        }
        if n > self.bytes.saturating_sub(bytes) {
            return self.stop(rd, Stop::Bytes);
        }
        Ok(())
    }
}
struct Guard<'a>(&'a Reader);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.traversal.set(None);
    }
}
pub(super) fn local<T>(
    rd: &Reader,
    clock: Instant,
    limits: &SearchBudget,
    cost: &mut Cost,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let [reads, gets, bytes, decoded] = rd.traversal_io();
    let gate = Gate {
        deadline: clock,
        stopped: None,
        reads: if rd.source.remote() {
            reads.saturating_add(limits.max_gets.saturating_sub(cost.requests()))
        } else {
            u64::MAX
        },
        bytes: bytes.saturating_add(limits.max_bytes.saturating_sub(cost.bytes)),
    };
    ensure!(rd.traversal.get().is_none(), "nested traversal");
    rd.traversal.set(Some(gate));
    let _guard = Guard(rd);
    let result = f();
    let [new_reads, new_gets, new_bytes, new_decoded] = rd.traversal_io();
    cost.reads += new_reads - reads;
    cost.gets += new_gets - gets;
    cost.bytes += new_bytes - bytes;
    cost.decoded += new_decoded - decoded;
    // The evaluator can wrap a read error in io::Error, losing the concrete type.
    if let Some(reason) = rd.traversal.get().and_then(|g| g.stopped) {
        return Err(reason.into());
    }
    result
}

// Keep only the last suspended local scan. Switching branches releases its
// index page and deduplication state. A saved offset still works on return.
type RowStream<'a> =
    Box<dyn Iterator<Item = std::io::Result<crate::spareval::InternalQuad<Term>>> + 'a>;
struct Scan<'a> {
    key: Key,
    offset: usize,
    next: (Term, Term),
    rows: RowStream<'a>,
}
enum Backend<'a> {
    Reader(&'a Reader),
    Http(Client, reqwest::Url, u64),
}
/// Each source is fixed for the life of a cursor. HTTP versions must be retained
/// by the server. An expired version is an error, never a fallback to HEAD.
pub struct Source<'a> {
    pub(super) graph: NamedNode,
    backend: Backend<'a>,
    scan: Option<Box<Scan<'a>>>,
    pub(super) estimate_us: f64,
}
impl<'a> Source<'a> {
    pub fn local(rd: &'a Reader, graph: &str) -> Result<Self> {
        Ok(Self {
            graph: NamedNode::new(graph)?,
            scan: None,
            backend: Backend::Reader(rd),
            estimate_us: if rd.source.remote() { 10_000. } else { 100. },
        })
    }
    pub fn http(endpoint: &str, version: u64, graph: &str) -> Result<Self> {
        let mut url = reqwest::Url::parse(endpoint)?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "expected an explicit SPARQL endpoint"
        );
        url.query_pairs_mut()
            .append_pair("version", &version.to_string());
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            graph: NamedNode::new(graph)?,
            scan: None,
            backend: Backend::Http(client, url, version),
            estimate_us: 15_000.,
        })
    }
    pub(super) fn reader(&self) -> Option<&'a Reader> {
        if let Backend::Reader(rd) = &self.backend {
            Some(rd)
        } else {
            None
        }
    }
    pub(super) fn http_source(&self) -> bool {
        matches!(self.backend, Backend::Http(..))
    }
    fn post(
        &self,
        query: &str,
        deadline: Instant,
        b: &SearchBudget,
        c: &mut Cost,
    ) -> Result<Vec<u8>> {
        let Backend::Http(client, url, version) = &self.backend else {
            unreachable!()
        };
        ensure!(c.requests() < b.max_gets, Stop::Requests);
        let remaining = b.max_bytes.saturating_sub(c.bytes);
        ensure!(remaining > 0, Stop::Bytes);
        let timeout = deadline.saturating_duration_since(Instant::now());
        ensure!(!timeout.is_zero(), Stop::Time);
        c.http += 1;
        let response = client
            .post(url.clone())
            .timeout(timeout)
            .header("Content-Type", "application/sparql-query")
            .header("Accept", "application/sparql-results+json")
            .body(query.to_owned())
            .send()?
            .error_for_status()?;
        ensure!(response.status().is_success(), "unexpected HTTP status");
        ensure!(
            response
                .headers()
                .get("x-s3graph-version")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                == Some(*version),
            "HTTP snapshot mismatch"
        );
        let cap = remaining.min(b.max_memory.saturating_sub(c.retained) as u64);
        let overflow = if cap < remaining {
            Stop::Memory
        } else {
            Stop::Bytes
        };
        ensure!(cap > 0, overflow);
        let size = response.content_length();
        ensure!(size.is_none_or(|n| n <= cap), overflow);
        let mut data = vec![];
        let outcome = response.take(cap).read_to_end(&mut data);
        c.bytes += data.len() as u64;
        outcome?;
        ensure!(size.is_some() || (data.len() as u64) < cap, overflow);
        Ok(data)
    }
    pub(super) fn verify(
        &self,
        query: &str,
        deadline: Instant,
        limits: &SearchBudget,
        cost: &mut Cost,
    ) -> Result<Vec<Term>> {
        use crate::spareval::{QueryEvaluator, QueryResults};
        use oxrdf::Literal;
        use spargebra::SparqlParser;
        let mut values = Vec::new();
        let available = limits.max_memory.saturating_sub(cost.retained);
        let mut bytes = 0usize;
        let mut push = |t: &Term| -> Result<()> {
            bytes = bytes
                .saturating_add(std::mem::size_of::<Term>())
                .saturating_add(t.to_string().len());
            ensure!(bytes <= available, Stop::Memory);
            values.push(t.clone());
            Ok(())
        };
        if let Some(rd) = self.reader() {
            local(rd, deadline, limits, cost, || {
                let plan = SparqlParser::new().parse_query(query)?;
                let mut eval = QueryEvaluator::new();
                if let Some(token) = &rd.cancellation {
                    eval = eval.with_cancellation_token(token.clone());
                }
                match eval.prepare(&plan).execute(rd)? {
                    QueryResults::Boolean(v) => push(&Literal::from(v).into())?,
                    QueryResults::Solutions(rows) => {
                        for row in rows.take(agent::MAX_VALUES + 1) {
                            rd.check_cancelled()?;
                            push(row?.get("answer").context("missing answer binding")?)?;
                        }
                    }
                    _ => anyhow::bail!("invalid verification query"),
                }
                Ok(())
            })?;
        } else {
            let data = self.post(query, deadline, limits, cost)?;
            match QueryResultsParser::from_format(QueryResultsFormat::Json).for_reader(&data[..])? {
                ReaderQueryResultsParserOutput::Boolean(v) => push(&Literal::from(v).into())?,
                ReaderQueryResultsParserOutput::Solutions(rows) => {
                    for row in rows.take(agent::MAX_VALUES + 1) {
                        push(row?.get("answer").context("missing answer binding")?)?;
                    }
                }
            }
        }
        Ok(values)
    }
    pub(super) fn predicates(
        &self,
        node: &NamedNode,
        inverse: bool,
        deadline: Instant,
        b: &SearchBudget,
        c: &mut Cost,
    ) -> Result<Vec<NamedNode>> {
        let (mut names, _) = self.predicate_prefix(node, &[inverse], deadline, b, c, None)?;
        Ok(std::mem::take(&mut names[inverse as usize])
            .into_iter()
            .collect())
    }

    pub(super) fn predicate_prefix(
        &self,
        node: &NamedNode,
        sides: &[bool],
        deadline: Instant,
        b: &SearchBudget,
        c: &mut Cost,
        allowance: Option<u64>,
    ) -> Result<([std::collections::BTreeSet<NamedNode>; 2], bool)> {
        let mut partial = false;
        let mut names: [std::collections::BTreeSet<NamedNode>; 2] = Default::default();
        let mut remaining = b.max_memory.saturating_sub(c.retained);
        let mut emit = |inverse: bool, p: NamedNode| -> Result<()> {
            let names = &mut names[inverse as usize];
            ensure!(Instant::now() < deadline, Stop::Time);
            if !names.contains(&p) {
                remaining = remaining
                    .checked_sub(std::mem::size_of::<NamedNode>() + p.as_str().len())
                    .context(Stop::Memory)?;
                names.insert(p);
            }
            Ok(())
        };
        if let Some(rd) = self.reader() {
            local(rd, deadline, b, c, || {
                let mut scan =
                    || rd.adjacent_predicates(self.graph.as_str(), node, sides, &mut emit);
                if let Some(n) = allowance {
                    partial = probes::explore(rd, n, scan)?;
                    Ok(())
                } else {
                    scan()
                }
            })?;
        } else {
            let &[inverse] = sides else {
                anyhow::bail!("HTTP inventories require a single direction")
            };
            let body = if inverse {
                format!("?v ?p {node}")
            } else {
                format!("{node} ?p ?v")
            };
            let query = format!(
                "SELECT DISTINCT ?p WHERE {{ GRAPH {} {{ {body} }} }}",
                self.graph
            );
            let data = self.post(&query, deadline, b, c)?;
            let ReaderQueryResultsParserOutput::Solutions(rows) =
                QueryResultsParser::from_format(QueryResultsFormat::Json).for_reader(&data[..])?
            else {
                anyhow::bail!("expected predicate list")
            };
            for row in rows {
                let row = row?;
                let Some(Term::NamedNode(p)) = row.get("p") else {
                    anyhow::bail!("missing predicate IRI")
                };
                emit(inverse, p.clone())?;
            }
        }
        Ok((names, partial))
    }

    pub(super) fn edges(
        &mut self,
        key: &Key,
        offset: Option<usize>,
        deadline: Instant,
        b: &SearchBudget,
        c: &mut Cost,
    ) -> Result<Vec<Edge>> {
        let focus = Term::from(key.focus.clone());
        let graph = Term::from(self.graph.clone());
        let mut rows = vec![];
        let available = b.max_memory.saturating_sub(c.retained);
        let mut payload = 0usize;
        let mut add = |predicate: Term, target: Term| -> Result<()> {
            let Term::NamedNode(predicate) = predicate else {
                anyhow::bail!("non-IRI predicate")
            };
            ensure!(
                key.predicate.as_ref().is_none_or(|n| n == &predicate),
                "unexpected predicate"
            );
            let (subject, object) = if key.inverse {
                (target, focus.clone())
            } else {
                (focus.clone(), target)
            };
            ensure!(!matches!(subject, Term::Literal(_)), "invalid RDF subject");
            let edge = Edge {
                source: key.source,
                graph: self.graph.clone(),
                inverse: key.inverse,
                statement: Statement {
                    subject,
                    predicate,
                    object,
                },
            };
            payload = payload.saturating_add(edge.bytes());
            ensure!(payload <= available, Stop::Memory);
            rows.push(edge);
            Ok(())
        };
        let take = b.fanout + 1;
        match &self.backend {
            Backend::Reader(rd) => local(rd, deadline, b, c, || {
                let (s, o) = if key.inverse {
                    (None, Some(&focus))
                } else {
                    (Some(&focus), None)
                };
                let p = key.predicate.as_ref().map(|n| Term::NamedNode(n.clone()));
                let open =
                    || (*rd).internal_quads_for_pattern(s, p.as_ref(), o, Some(Some(&graph)));
                let Some(offset) = offset else {
                    for item in open().take(take) {
                        let q = item?;
                        add(q.predicate, if key.inverse { q.subject } else { q.object })?;
                    }
                    return Ok(());
                };
                let saved = self
                    .scan
                    .take()
                    .filter(|scan| scan.key == *key && scan.offset == offset);
                let (mut iter, start): (RowStream<'a>, usize) = if let Some(scan) = saved {
                    add(scan.next.0, scan.next.1)?;
                    (scan.rows, 1)
                } else {
                    let mut iter = open();
                    for item in iter.by_ref().take(offset) {
                        item?;
                        rd.check_cancelled()?;
                    }
                    (Box::new(iter), 0)
                };
                for pos in start..take {
                    let Some(row) = iter.next() else { break };
                    let q = row?;
                    let target = if key.inverse { q.subject } else { q.object };
                    if pos == b.fanout {
                        add(q.predicate.clone(), target.clone())?;
                        self.scan = Some(Box::new(Scan {
                            key: key.clone(),
                            offset: offset.checked_add(pos).context("page overflow")?,
                            next: (q.predicate, target),
                            rows: iter,
                        }));
                        break;
                    }
                    add(q.predicate, target)?;
                }
                Ok(())
            })?,
            Backend::Http(..) => {
                let pattern = if key.inverse {
                    format!("?next ?p {focus}")
                } else {
                    format!("{focus} ?p ?next")
                };
                let bound = key
                    .predicate
                    .as_ref()
                    .map_or_else(String::new, |n| format!("VALUES ?p {{ {n} }} "));
                let tail = offset.map_or_else(||format!("LIMIT {take}"),|n|
                    format!("ORDER BY ?p ?next STR(?next) LANG(?next) DATATYPE(?next) LIMIT {take} OFFSET {n}"));
                let query = format!(
                    "SELECT ?p ?next WHERE {{ {bound}GRAPH {graph} {{ {pattern} }} }} {tail}"
                );
                let data = self.post(&query, deadline, b, c)?;
                let ReaderQueryResultsParserOutput::Solutions(stream) =
                    QueryResultsParser::from_format(QueryResultsFormat::Json)
                        .for_reader(&data[..])?
                else {
                    anyhow::bail!("expected SPARQL results")
                };
                for (pos, row) in stream.enumerate() {
                    ensure!(pos < take, "server exceeded LIMIT");
                    let row = row?;
                    add(
                        row.get("p").context("missing predicate")?.clone(),
                        row.get("next").context("missing endpoint")?.clone(),
                    )?;
                }
            }
        }
        // The extra row is a lookahead. For a continuation it must remain
        // last, otherwise sorting across the page boundary loses an edge.
        if offset.is_none() {
            rows.sort_by_cached_key(|e| (e.statement.predicate.clone(), e.end().to_string()));
        }
        Ok(rows)
    }
}
