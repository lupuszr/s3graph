//! R226TRP1 (f32) and R226TRQ1 (signed int8). Packed little-endian fields, a projection-local RDF dictionary,
//! verified vector pages and a digest over the complete object.
use super::*;
use crate::{
    format::{cell, put_cell, take},
    tx::wire::raw,
};
use std::str::from_utf8;
const MAGIC: &[u8; 8] = b"R226TRP1";
const QUANTIZED: &[u8; 8] = b"R226TRQ1";
const GROUNDED: &[u8; 8] = b"R226TGP1";
const GROUNDED_INT8: &[u8; 8] = b"R226TGQ1";
const RANGE: usize = 2 << 20;
const PAGE: usize = 64;

fn count(b: &mut Vec<u8>, n: usize) -> Result<()> {
    b.extend(u32::try_from(n)?.to_le_bytes());
    Ok(())
}
fn text(b: &mut Vec<u8>, v: &str) -> Result<()> {
    count(b, v.len())?;
    b.extend(v.as_bytes());
    Ok(())
}
fn ids(b: &mut Vec<u8>, v: &[u32]) -> Result<()> {
    count(b, v.len())?;
    for i in v {
        b.extend(i.to_le_bytes());
    }
    Ok(())
}
fn binding(b: &mut Vec<u8>, p: &Projection) -> Result<()> {
    b.extend(match (p.encoding, p.grounded) {
        (VectorEncoding::F32, false) => MAGIC,
        (VectorEncoding::Int8, false) => QUANTIZED,
        (VectorEncoding::F32, true) => GROUNDED,
        (VectorEncoding::Int8, true) => GROUNDED_INT8,
    });
    for s in [&p.graph, &p.ontology, &p.model] {
        put_cell(b, s.as_bytes())?;
    }
    b.extend(p.ontology_version.to_le_bytes());
    b.extend(u16::try_from(p.dimensions)?.to_le_bytes());
    count(b, p.triples)?;
    count(b, p.vectors)?;
    if p.grounded {
        count(b, p.concepts)?;
    }
    Ok(())
}
pub(super) fn encode(p: &Projection) -> Result<Bytes> {
    let mut b = Vec::new();
    binding(&mut b, p)?;
    b.extend(raw::<16>(
        p.object.strip_prefix(DATA).context("bad object")?,
    )?);
    b.extend(p.bytes.to_le_bytes());
    b.extend(raw::<32>(&p.sha256)?);
    Ok(b.into())
}
pub(super) fn decode(key: &[u8], mut b: &[u8]) -> Result<Projection> {
    let (encoding, grounded) = match &take::<8>(&mut b)? {
        MAGIC => (VectorEncoding::F32, false),
        QUANTIZED => (VectorEncoding::Int8, false),
        GROUNDED => (VectorEncoding::F32, true),
        GROUNDED_INT8 => (VectorEncoding::Int8, true),
        _ => bail!("unknown projection format"),
    };
    let name = from_utf8(key)?;
    let graph = from_utf8(cell(&mut b)?)?;
    let ontology = from_utf8(cell(&mut b)?)?;
    let model = from_utf8(cell(&mut b)?)?;
    for iri in [name, graph, ontology] {
        NamedNodeRef::new(iri)?;
    }
    let ontology_version = u64::from_le_bytes(take(&mut b)?);
    let dimensions = u16::from_le_bytes(take(&mut b)?) as usize;
    provider::validate_model(model, dimensions)?;
    let triples = u32::from_le_bytes(take(&mut b)?) as usize;
    let vectors = u32::from_le_bytes(take(&mut b)?) as usize;
    let concepts = if grounded {
        u32::from_le_bytes(take(&mut b)?) as usize
    } else {
        0
    };
    let object = format!("{DATA}{}", hex::encode(take::<16>(&mut b)?));
    let bytes = u64::from_le_bytes(take(&mut b)?);
    let sha256 = hex::encode(take::<32>(&mut b)?);
    ensure!(
        b.is_empty()
            && ontology_version > 0
            && vectors <= triples
            && (vectors == 0) == (triples == 0)
            && bytes
                >= 32
                    + 16 * triples as u64
                    + encoding.width(dimensions) as u64 * (vectors as u64 + concepts as u64)
                    + 4 * concepts as u64,
        "invalid projection definition"
    );
    Ok(Projection {
        name: name.into(),
        graph: graph.into(),
        ontology: ontology.into(),
        model: model.into(),
        ontology_version,
        dimensions,
        encoding,
        triples,
        vectors,
        concepts,
        grounded,
        object,
        bytes,
        sha256,
    })
}

pub(super) fn encode_index(index: &Index, p: &Projection) -> Result<Bytes> {
    let mut b = Vec::new();
    binding(&mut b, p)?;
    b.extend(index.source);
    let data = &index.data;
    let mut dict = BTreeMap::new();
    for fact in data.schema.iter().chain(&data.facts) {
        for term in fact.key() {
            dict.insert(term, 0u32);
        }
    }
    count(&mut b, dict.len())?;
    for (i, (term, id)) in dict.iter_mut().enumerate() {
        text(&mut b, term)?;
        *id = i as u32;
    }
    count(&mut b, data.schema.len())?;
    for fact in data.schema.iter().chain(&data.facts) {
        for t in fact.key() {
            b.extend(dict[&t].to_le_bytes());
        }
    }
    for refs in &data.dependencies {
        ids(&mut b, refs)?;
    }
    for d in &data.documents {
        text(&mut b, &d.text)?;
        ids(&mut b, &d.owners)?;
    }
    for page in index.vectors.chunks(PAGE) {
        let start = b.len();
        for row in page {
            b.extend_from_slice(row);
        }
        b.extend(Sha256::digest(&b[start..]));
    }
    ensure!(
        index.concepts.len() == p.concepts,
        "incorrect concept count"
    );
    let mut concept_start = b.len();
    for (i, (iri, row)) in index.concepts.iter().enumerate() {
        if i % PAGE == 0 {
            // Use dictionary IDs, never serialized Rust structs.
            concept_start = b.len();
        }
        let id = dict
            .get(&format!("<{iri}>"))
            .context("unknown ontology concept")?;
        b.extend(id.to_le_bytes());
        b.extend_from_slice(row);
        if (i + 1) % PAGE == 0 || i + 1 == p.concepts {
            b.extend(Sha256::digest(&b[concept_start..]));
        }
    }
    Ok(b.into())
}

/// Read consecutive pages together. Only a field straddling two requests
/// requires stitching. Bytes returned within one request share its allocation.
struct Scan<'a> {
    db: &'a Backend,
    p: &'a Projection,
    offset: u64,
    buf: Bytes,
    hash: Sha256,
}
impl<'a> Scan<'a> {
    fn open(db: &'a Backend, p: &'a Projection) -> Self {
        Self {
            db,
            p,
            offset: 0,
            buf: Bytes::new(),
            hash: Sha256::new(),
        }
    }
    fn finish(self) -> Result<()> {
        ensure!(
            self.offset == self.p.bytes
                && self.buf.is_empty()
                && self.hash.finalize()[..] == raw::<32>(&self.p.sha256)?,
            "vector object digest mismatch"
        );
        Ok(())
    }
    fn next(&mut self, n: usize) -> Result<Bytes> {
        if self.buf.len() >= n {
            return Ok(self.buf.split_to(n));
        }
        let remaining = self.p.bytes - self.offset;
        ensure!(
            n <= RANGE && (n - self.buf.len()) as u64 <= remaining,
            "truncated vector object"
        );
        let len = remaining.min(RANGE as u64) as usize;
        let mut block = self
            .db
            .rdf_range(&self.p.object, self.offset, len, self.p.bytes)?
            .into_bytes();
        ensure!(block.len() == len, "short vector range");
        self.offset += len as u64;
        self.hash.update(&block);
        let result = if self.buf.is_empty() {
            block.split_to(n)
        } else {
            let mut out = Vec::with_capacity(n);
            out.extend_from_slice(&self.buf);
            out.extend_from_slice(&block.split_to(n - self.buf.len()));
            out.into()
        };
        self.buf = block;
        Ok(result)
    }
}

impl Scan<'_> {
    fn number(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.next(4)?.as_ref().try_into()?))
    }
    fn text(&mut self) -> Result<String> {
        let mut remaining = self.number()? as usize;
        let mut b = Vec::new();
        while remaining > 0 {
            let n = remaining.min(RANGE);
            b.extend_from_slice(&self.next(n)?);
            remaining -= n;
        }
        Ok(String::from_utf8(b)?)
    }
    fn ids(&mut self) -> Result<Vec<u32>> {
        let count = self.number()? as usize;
        ensure!(count <= self.p.triples, "oversized reference list");
        let mut out = Vec::new();
        for _ in 0..count {
            let n = self.number()?;
            ensure!(
                (n as usize) < self.p.triples && out.last().is_none_or(|v| *v < n),
                "invalid statement reference"
            );
            out.push(n);
        }
        Ok(out)
    }
    fn facts(&mut self, terms: &[Term], n: usize, token: Token<'_>) -> Result<Vec<Statement>> {
        let mut rows = Vec::new();
        let mut prev = None;
        for _ in 0..n {
            check(token)?;
            let [s, p, o] = [self.number()?, self.number()?, self.number()?];
            ensure!(
                prev.is_none_or(|v| v < [s, p, o]),
                "invalid statement order"
            );
            prev = Some([s, p, o]);
            let get = |i: u32| terms.get(i as usize).context("invalid term reference");
            let subject = get(s)?.clone();
            ensure!(!matches!(subject, Term::Literal(_)), "literal subject");
            let Term::NamedNode(predicate) = get(p)? else {
                bail!("invalid predicate")
            };
            rows.push(Statement {
                subject,
                predicate: predicate.clone(),
                object: get(o)?.clone(),
            });
        }
        Ok(rows)
    }
}
pub(super) fn read(db: &Backend, p: &Projection, token: Token<'_>) -> Result<Index> {
    let mut input = Scan::open(db, p);
    let mut expected = vec![];
    binding(&mut expected, p)?;
    ensure!(
        input.next(expected.len())? == expected,
        "incorrect projection header"
    );
    let source = input.next(32)?.as_ref().try_into()?;
    let mut terms = vec![];
    let mut previous = String::new();
    for _ in 0..input.number()? {
        check(token)?;
        let word = input.text()?;
        ensure!(word > previous, "unsorted dictionary");
        let term = word.parse::<Term>()?;
        ensure!(term.to_string() == word, "noncanonical RDF term");
        terms.push(term);
        previous = word;
    }
    let n = input.number()? as usize;
    ensure!(n > 0, "missing ontology");
    let schema = input.facts(&terms, n, token)?;
    let facts = input.facts(&terms, p.triples, token)?;
    let mut dependencies = Vec::new();
    for i in 0..p.triples {
        check(token)?;
        let refs = input.ids()?;
        ensure!(refs.binary_search(&(i as u32)).is_err(), "self dependency");
        dependencies.push(refs);
    }
    let mut seen = vec![false; facts.len()];
    let mut documents = Vec::new();
    for _ in 0..p.vectors {
        check(token)?;
        let text = input.text()?;
        let owners = input.ids()?;
        ensure!(
            !text.is_empty() && !owners.is_empty(),
            "invalid vector posting"
        );
        for &id in &owners {
            ensure!(
                !std::mem::replace(&mut seen[id as usize], true),
                "duplicate anchor"
            );
        }
        documents.push(Document { text, owners });
    }
    ensure!(seen.iter().all(|&x| x), "missing anchor");
    let mut vectors = Vec::new();
    let width = p.encoding.width(p.dimensions);
    for start in (0..p.vectors).step_by(PAGE) {
        let n = (p.vectors - start).min(PAGE);
        let mut hash = Sha256::new();
        for _ in 0..n {
            check(token)?;
            let row = input.next(width)?;
            hash.update(&row);
            p.encoding.validate(&row)?;
            vectors.push(row);
        }
        ensure!(
            &hash.finalize()[..] == input.next(32)?.as_ref(),
            "projection page digest mismatch"
        );
    }
    let mut concepts = BTreeMap::new();
    for start in (0..p.concepts).step_by(PAGE) {
        let mut hash = Sha256::new();
        for _ in 0..(p.concepts - start).min(PAGE) {
            check(token)?;
            let id = input.number()?;
            let Some(Term::NamedNode(iri)) = terms.get(id as usize) else {
                bail!("invalid ontology concept reference")
            };
            ensure!(
                concepts
                    .last_key_value()
                    .is_none_or(|(prev, _): (&String, _)| prev.as_str() < iri.as_str()),
                "unordered ontology concepts"
            );
            let row = input.next(width)?;
            p.encoding.validate(&row)?;
            hash.update(id.to_le_bytes());
            hash.update(&row);
            concepts.insert(iri.as_str().to_owned(), row);
        }
        ensure!(
            &hash.finalize()[..] == input.next(32)?.as_ref(),
            "ontology page digest mismatch"
        );
    }
    input.finish()?;
    Ok(Index {
        source,
        concepts,
        links: Default::default(),
        paths: Default::default(),
        data: Documents {
            schema,
            facts,
            dependencies,
            documents,
        },
        vectors,
    })
}
