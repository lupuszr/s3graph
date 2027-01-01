//! Replayable HTTP ingestion. Neither the parser nor the upload thread owns
//! a database lease. Only a complete, validated document can enter a commit.
use super::{
    InsertFilter, RequestError, Transaction, batch::Batch, manifest::Dedup, update::MAX_CHANGES,
};
use crate::format::Row;
use crate::insert_parser::{InsertStream, InsertTerm};
use anyhow::{Context, Result, bail, ensure};
use oxrdf::{BlankNode, Term};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    sync::Mutex,
};
use tempfile::{SpooledTempFile, spooled_tempfile};

const BATCH: usize = 8 << 20;
const SPOOL: usize = 2 << 20;
const CHUNK: usize = 64 << 10;
const MAX_TAIL: usize = 256 << 10;
type Encoder = zstd::stream::write::Encoder<'static, SpooledTempFile>;
type Group = (String, Vec<String>, Vec<Row>);

fn encoder() -> Result<Encoder> {
    Ok(Encoder::new(spooled_tempfile(SPOOL), 1)?)
}

// A digest includes the original byte length before the request bytes. Tee
// chunked inputs for a second hashing pass. SPARQL also needs a replay until
// EOF in case an ordinary update follows an apparent INSERT DATA.
struct Input<R> {
    src: R,
    copy: Option<Encoder>,
    intent: Sha256,
    // Independent receipts identify the original SPARQL document even
    // when the HTTP framing or the staging batch boundaries change.
    document: Option<Sha256>,
    length: Option<u64>,
    seen: u64,
}

impl<R: Read> Input<R> {
    fn new(src: R, length: Option<u64>, sparql: bool) -> Result<Self> {
        let mut intent = Sha256::new();
        intent.update(if sparql { b"update" } else { b"nquads" });
        if let Some(n) = length {
            intent.update(n.to_le_bytes());
        }
        Ok(Self {
            src,
            length,
            intent,
            document: sparql.then(Sha256::new),
            copy: (sparql || length.is_none()).then(encoder).transpose()?,
            seen: 0,
        })
    }
    fn finish(mut self, general: bool) -> Result<(Sha256, Option<Vec<u8>>)> {
        ensure!(
            self.length.is_none_or(|n| n == self.seen),
            "upload length mismatch"
        );
        if general || self.length.is_none() {
            let mut raw = self.copy.take().context("missing replay")?.finish()?;
            raw.rewind()?;
            let mut reader = zstd::stream::read::Decoder::new(raw)?;
            if general {
                let mut text = Vec::new();
                reader.read_to_end(&mut text)?;
                ensure!(text.len() as u64 == self.seen);
                return Ok((self.intent, Some(text)));
            }
            self.intent.update(self.seen.to_le_bytes());
            ensure!(io::copy(&mut reader, &mut self.intent)? == self.seen);
        }
        Ok((self.intent, None))
    }
}
impl<R: Read> Read for Input<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.src.read(b)?;
        self.seen += n as u64;
        if let Some(digest) = &mut self.document {
            digest.update(&b[..n]);
        }
        if self.length.is_some() {
            self.intent.update(&b[..n]);
        }
        if let Some(copy) = &mut self.copy {
            copy.write_all(&b[..n])?;
        }
        Ok(n)
    }
}

/// Validated insert sections. Reuse after definite conflicts while checking
/// membership again against the new snapshot. The scratch file, if any, is
/// anonymous and is released with the last owner of this request.
pub struct PreparedUpload {
    pub(super) source_bytes: u64,
    pub(super) graphs: Option<BTreeSet<String>>,
    pub(super) sparql_digest: Option<[u8; 32]>,

    data: Mutex<SpooledTempFile>,
    groups: usize,
    intent: Box<Sha256>,
}

/// A general update still requires the complete SPARQL grammar.
pub enum ParsedUpload {
    Insert(PreparedUpload),
    General(Vec<u8>),
}

struct Stager {
    graphs: Option<BTreeSet<String>>,
    batches: BTreeMap<String, Batch<String>>,
    out: BufWriter<Encoder>,
    count: usize,
    bytes: usize,
    groups: usize,
}
impl Stager {
    fn new() -> Result<Self> {
        Ok(Self {
            graphs: Some(BTreeSet::new()),
            batches: BTreeMap::new(),
            out: BufWriter::with_capacity(CHUNK, encoder()?),
            count: 0,
            bytes: 0,
            groups: 0,
        })
    }
    fn push(&mut self, graph: &str, words: [Cow<'_, str>; 3]) -> Result<()> {
        // Preserve the exact write scope across flushes. Losing this when
        // the second graph arrives would materialize the whole seed.
        if let Some(names) = &mut self.graphs
            && !names.contains(graph)
        {
            if names.len() == 64 {
                self.graphs = None;
            } else {
                names.insert(graph.to_owned());
            }
        }
        self.count += 1;
        ensure!(self.count <= MAX_CHANGES, RequestError::TooManyChanges);
        let batch = match self.batches.get_mut(graph) {
            Some(batch) => batch,
            None => {
                ensure!(graph.len() <= u16::MAX as usize, RequestError::TermTooLong);
                self.bytes += graph.len() + 128;
                self.batches.entry(graph.to_owned()).or_default()
            }
        };
        self.bytes += batch.push_tokens(words)?;
        if self.bytes >= BATCH {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        for (name, batch) in std::mem::take(&mut self.batches) {
            let (terms, rows) = batch.finish();
            for n in [name.len(), terms.len(), rows.len()] {
                self.out.write_all(&u32::try_from(n)?.to_le_bytes())?;
            }
            self.out.write_all(name.as_bytes())?;
            for word in terms {
                self.out
                    .write_all(&u16::try_from(word.len())?.to_le_bytes())?;
                self.out.write_all(word.as_bytes())?;
            }
            for row in rows {
                crate::prepare::write_row(&mut self.out, row)?;
            }
            self.groups += 1;
        }
        self.bytes = 0;
        Ok(())
    }
    fn finish(mut self, source_bytes: u64, intent: Sha256) -> Result<PreparedUpload> {
        self.flush()?;
        let data = self
            .out
            .into_inner()
            .map_err(|e| e.into_error())?
            .finish()?;
        Ok(PreparedUpload {
            source_bytes,
            graphs: self.graphs,
            sparql_digest: None,

            data: Mutex::new(data),
            groups: self.groups,
            intent: Box::new(intent),
        })
    }
}

// Private format: graph length, term count, row count (u32 LE), graph,
// length-prefixed dictionary (u16 LE), then sorted 3 x u32 LE SPO rows.
fn read_group(r: &mut impl io::BufRead) -> Result<Group> {
    fn take<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        r.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    fn string(r: &mut impl Read, n: usize) -> Result<String> {
        let mut bytes = vec![0; n];
        r.read_exact(&mut bytes)?;
        Ok(String::from_utf8(bytes)?)
    }
    let name = u32::from_le_bytes(take(r)?) as usize;
    let terms = u32::from_le_bytes(take(r)?) as usize;
    let count = u32::from_le_bytes(take(r)?) as usize;
    ensure!(count <= MAX_CHANGES && terms <= 3 * count && name <= u16::MAX as usize);
    let graph = string(r, name)?;
    let mut dict = Vec::with_capacity(terms);
    for _ in 0..terms {
        let len = u16::from_le_bytes(take(r)?) as usize;
        dict.push(string(r, len)?);
    }
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let row = crate::prepare::read_row(r)?.context("short upload rows")?;
        ensure!(row.iter().all(|&i| (i as usize) < terms));
        rows.push(row);
    }
    Ok((graph, dict, rows))
}

impl PreparedUpload {
    pub(super) fn intent_digest(&self) -> [u8; 32] {
        (*self.intent).clone().finalize().into()
    }

    pub(super) fn with_groups<T>(
        &self,
        f: impl FnOnce(&mut dyn ExactSizeIterator<Item = Result<Group>>) -> Result<T>,
    ) -> Result<T> {
        let mut file = self
            .data
            .lock()
            .map_err(|_| anyhow::anyhow!("upload lock poisoned"))?;
        file.rewind()?;
        let mut reader =
            BufReader::with_capacity(CHUNK, zstd::stream::read::Decoder::new(&mut *file)?);
        let mut groups = (0..self.groups).map(|_| read_group(&mut reader));
        let result = f(&mut groups)?;
        ensure!(reader.read(&mut [0; 1])? == 0, "trailing upload data");
        Ok(result)
    }

    /// Parse one N-Quads document, preserving blank identity across flushes.
    pub fn nquads(source: impl Read, length: Option<u64>) -> Result<Self> {
        let mut input = Input::new(source, length, false)?;
        let mut stage = Stager::new()?;
        let parser =
            oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads).rename_blank_nodes();
        for quad in parser.for_reader(&mut input) {
            let q = quad.map_err(|e| match e {
                oxrdfio::RdfParseError::Io(e) => anyhow::Error::from(e),
                _ => RequestError::InvalidNQuads.into(),
            })?;
            let graph = match &q.graph_name {
                oxrdf::GraphName::DefaultGraph => "",
                oxrdf::GraphName::NamedNode(n) => n.as_str(),
                oxrdf::GraphName::BlankNode(_) => bail!(RequestError::BlankGraphName),
            };
            stage.push(
                graph,
                [
                    q.subject.to_string(),
                    q.predicate.to_string(),
                    q.object.to_string(),
                ]
                .map(Cow::Owned),
            )?;
        }

        stage.finish(input.seen, input.finish(false)?.0)
    }

    /// Incremental fast path for INSERT DATA. Preserve the original source
    /// for the full parser when the incremental grammar cannot decide.
    pub fn sparql(source: impl Read, length: Option<u64>) -> Result<ParsedUpload> {
        let mut input = Input::new(source, length, true)?;
        let mut stage = Stager::new()?;
        let mut parser = InsertStream::default();
        let mut blanks = HashMap::<BlankNode, BlankNode>::new();
        let mut tail = Vec::with_capacity(CHUNK * 2);
        let mut chunk = vec![0; CHUNK];
        let complete = loop {
            let mut n = 0;
            while n < chunk.len() {
                let len = input.read(&mut chunk[n..])?;
                if len == 0 {
                    break;
                }
                n += len;
            }
            tail.extend_from_slice(&chunk[..n]);
            let text = match std::str::from_utf8(&tail) {
                Ok(text) => text,
                Err(e) if e.error_len().is_none() => std::str::from_utf8(&tail[..e.valid_up_to()])?,
                Err(_) => break false,
            };
            // Prefer a line ending near the end of a full chunk. This avoids
            // speculative parses of long unfinished literals in line-oriented
            // exports. Only the grammar can accept a row or advance the cursor.
            let window = if n == CHUNK
                && let Some(pos) = text.rfind('\n')
                && pos >= text.len() / 2
            {
                &text[..=pos]
            } else {
                text
            };
            let Some(used) = parser.consume(window, |graph, words| {
                let graph = graph.map_or("", |g| g.as_str());
                stage.push(
                    graph,
                    words.map(|word| match word {
                        InsertTerm::Verbatim(s) => Cow::Borrowed(s),
                        InsertTerm::Parsed(Term::BlankNode(b)) => {
                            Cow::Owned(blanks.entry(b).or_default().to_string())
                        }
                        InsertTerm::Parsed(t) => Cow::Owned(t.to_string()),
                    }),
                )
            })?
            else {
                break false;
            };
            if n < chunk.len() {
                break text.len() == tail.len() && parser.finish(&text[used..]);
            }
            tail.drain(..used);
            if tail.len() > MAX_TAIL {
                break false;
            }
        };
        if !complete {
            drop(stage);
            io::copy(&mut input, &mut io::sink())?;
            return Ok(ParsedUpload::General(input.finish(true)?.1.unwrap()));
        }
        let digest = input.document.take().map(|s| s.finalize().into());

        let mut upload = stage.finish(input.seen, input.finish(false)?.0)?;
        upload.sparql_digest = digest;
        Ok(ParsedUpload::Insert(upload))
    }
}

impl Transaction {
    /// A prehashed upload must be the first operation on this transaction.
    pub fn apply_upload(
        &mut self,
        upload: &PreparedUpload,
        filter: Option<&mut InsertFilter>,
    ) -> Result<()> {
        ensure!(
            !self.failed && !self.recorded,
            "upload requires a fresh transaction"
        );
        self.recorded = true;
        self.intent = (*upload.intent).clone();
        if self.replay() {
            return Ok(());
        }
        self.append_upload(upload, filter)
    }

    // Grouped commits record the original upload digest in a separate receipt.
    pub(super) fn append_upload(
        &mut self,
        upload: &PreparedUpload,
        mut filter: Option<&mut InsertFilter>,
    ) -> Result<()> {
        ensure!(!self.failed, "transaction is aborted");
        self.failed = true;
        self.pending.begin_operation();
        upload.with_groups(|groups| {
            if filter.is_none() && (self.state.indexed() || self.head.version == 0) {
                let (bytes, triples) = self.work.append_sorted(
                    &self.lease.backend,
                    groups,
                    super::DEFAULT_OBJECT_BYTES,
                    Dedup::Indexed(&mut self.state),
                    &mut self.pending,
                )?;
                self.skipped_bytes += bytes;
                self.skipped_triples += triples;
            } else {
                for group in groups {
                    let (name, terms, rows) = group?;
                    let groups = BTreeMap::from([(name, Batch::from_sorted(terms, rows))]);
                    if let Some(f) = filter.as_deref_mut() {
                        f.append(self, groups)?;
                    } else {
                        self.append(groups)?;
                    }
                }
            }
            Ok(())
        })?;
        self.failed = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::{Conflict, Database, GroupUpdate};
    use spargebra::{GraphUpdateOperation, SparqlParser};

    #[test]
    fn every_token_boundary_matches_the_standard_parser() -> Result<()> {
        let text = r#"# sample
            PREFIX ex: <urn:example:>
            INSERT DATA {
                <urn:s> ex:lang "ž. # }"@SR . # ignore } .
                GRAPH ex:g {
                    ex:s a <urn:Type> ; ex:c 42, -20 .
                    ex:s ex:p "lit\"eral"^^ex:t .
                    _:blank ex:q 12.34
                } .
                GRAPH <urn:g> { _:blank ex:q true }
            }; # end"#;
        let parsed = SparqlParser::new().parse_update(text)?;
        let [GraphUpdateOperation::InsertData { data }] = parsed.operations.as_slice() else {
            panic!()
        };
        let expected: Vec<_> = data.iter().map(|q| q.to_string()).collect();
        for i in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let mut parser = InsertStream::default();
            let mut rows = Vec::new();
            let mut start = 0;
            for end in [i, text.len()] {
                start += parser
                    .consume(&text[start..end], |graph, row| -> Result<()> {
                        let words = row.map(|t| match t {
                            InsertTerm::Verbatim(s) => s.to_owned(),
                            InsertTerm::Parsed(t) => t.to_string(),
                        });
                        let mut s = words.join(" ");
                        if let Some(graph) = graph {
                            s.push(' ');
                            s.push_str(&graph.to_string());
                        }
                        rows.push(s);
                        Ok(())
                    })?
                    .expect("incremental insert");
            }
            assert!(parser.finish(&text[start..]), "split {i}");
            assert_eq!(rows, expected, "split {i}");
        }
        Ok(())
    }

    #[test]
    fn partial_grammar_replays_original_source_without_losing_the_prefix() -> Result<()> {
        for suffix in [
            "; CLEAR ALL",
            " trailing garbage",
            "; INSERT DATA { _:b <urn:p> 1 }",
        ] {
            let text = format!("INSERT DATA {{ _:b <urn:s> <urn:o> . }}{suffix}");
            let ParsedUpload::General(original) = PreparedUpload::sparql(text.as_bytes(), None)?
            else {
                panic!()
            };
            assert_eq!(original, text.as_bytes());
        }
        Ok(())
    }

    #[test]
    fn staged_groups_survive_conflict_and_recheck_membership() -> Result<()> {
        use std::fmt::Write;
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let seed = "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }";
        db.update("seed", seed)?;
        let mut body =
            String::from("INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 . _:b <urn:flag> 1 .\n");
        let value = "a".repeat(36_000);
        for i in 0..235 {
            writeln!(body, "_:b <urn:p> \"{value}{i}\" .")?;
        }
        body.push_str("_:b <urn:flag> 1 . } }");
        let ParsedUpload::Insert(data) = PreparedUpload::sparql(body.as_bytes(), None)? else {
            panic!()
        };
        assert!(data.groups > 1);
        let batch = [GroupUpdate::Upload {
            id: "big",
            data: &data,
        }];
        let stale = db.begin_group()?;
        db.update("erase", &seed.replace("INSERT", "DELETE"))?;
        assert!(stale.commit(&batch, None).unwrap_err().is::<Conflict>());
        let r = db.begin_group()?.commit(&batch, None)?.pop().unwrap()?;
        assert_eq!(r.version, 3);
        assert!(db.update("big", &body)?.replayed);
        assert_eq!(db.activity(10)?.graphs["urn:g"].quads, Some(237));
        Ok(())
    }

    #[test]
    fn spilled_nquads_and_length_checks_preserve_receipts_and_blank_scope() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let mut input = String::new();
        let mut state = 1_u32;
        for _ in 0..90 {
            let value: String = (0..55_000)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (b'A' + (state % 26) as u8) as char
                })
                .collect();
            input.push_str(&format!("_:x <urn:p> \"{value}\" <urn:g> .\n"));
        }
        let upload = PreparedUpload::nquads(input.as_bytes(), None)?;
        assert!(upload.data.lock().unwrap().is_rolled());
        let mut tx = db.begin("first")?;
        tx.apply_upload(&upload, None)?;
        tx.commit()?;
        let mut tx = db.begin("first")?;
        tx.insert_nquads(input.as_bytes())?;
        assert!(tx.commit()?.replayed);
        let mut tx = db.begin("second")?;
        let second = PreparedUpload::nquads(input.as_bytes(), Some(input.len() as u64))?;
        tx.apply_upload(&second, None)?;
        tx.commit()?;
        assert_eq!(db.activity(10)?.graphs["urn:g"].quads, Some(180));
        assert!(PreparedUpload::nquads(&b""[..], Some(1)).is_err());
        Ok(())
    }
}
