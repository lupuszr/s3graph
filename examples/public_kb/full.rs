//! Resumable, question-independent index of the entire English release.
//! Each source has its own blank-node scope. All sections form one RDF graph.
use super::*;
use bzip2::read::MultiBzDecoder;
use oxrdfio::{RdfFormat, RdfParser};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use s3graph::{
    format::{Catalog, Row, Section, Segment, object},
    predicates::{PredicateIndex, PredicateMode},
    writer::{self, Options, Sizes, Writer},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
};

pub(super) const GRAPH: &str = "urn:dbpedia:facts";
const BATCH: usize = 1_000_000;

#[derive(Default)]
struct Batch {
    rows: Vec<Row>,
    terms: FxHashMap<String, u32>,
    bytes: usize,
    large: usize,
}

impl Batch {
    fn full(&self) -> bool {
        self.rows.len() >= BATCH || self.bytes >= 128 << 20 || self.large >= 16 << 20
    }

    fn insert(&mut self, q: oxrdf::Quad, scope: usize) {
        let row = [
            q.subject.to_string(),
            q.predicate.to_string(),
            q.object.to_string(),
        ]
        .map(|mut word| {
            if let Some(id) = word.strip_prefix("_:") {
                word = format!("_:s{scope}b{id}");
            }
            let id = self.terms.len() as u32;
            *self.terms.entry(word).or_insert_with_key(|term| {
                self.bytes += term.len();
                self.large += term.len().saturating_sub(16 << 10);
                id
            })
        });
        self.rows.push(row);
    }

    fn write(mut self, dir: &Path, part: usize) -> Result<Part> {
        let mut terms: Vec<_> = self.terms.into_iter().collect();
        terms.sort_unstable();
        let mut remap = vec![0; terms.len()];
        let terms: Vec<_> = terms
            .into_iter()
            .enumerate()
            .map(|(i, (t, id))| {
                remap[id as usize] = i as u32;
                t
            })
            .collect();
        for row in &mut self.rows {
            *row = row.map(|id| remap[id as usize]);
        }
        self.rows.sort_unstable();
        self.rows.dedup();
        let mut predicates = BTreeSet::new();
        for row in &self.rows {
            predicates.insert(row[1]);
        }
        let ids: Vec<_> = predicates
            .into_iter()
            .map(|id| (terms[id as usize].clone(), id))
            .collect();
        let bounds =
            [self.rows[0], *self.rows.last().unwrap()].map(|r| terms[r[0] as usize].clone());
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        let mut writer = Writer::new(BufWriter::new(tmp.as_file()), Options::default());
        let mut section = writer.memory(GRAPH, &terms, &mut self.rows)?;
        section.subjects = Some(bounds);
        if ids.len() <= 16 {
            section.predicates = ids.iter().map(|(t, _)| t.clone()).collect();
        }
        let sizes = writer.finish()?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join(object(part)))?;
        let max_term = terms.iter().map(String::len).max().unwrap();
        Ok(Part {
            section,
            sizes,
            ids,
            max_term,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Part {
    section: Section,
    sizes: Sizes,
    ids: Vec<(String, u32)>,
    max_term: usize,
}

#[derive(Default, Serialize, Deserialize)]
struct Source {
    name: String,
    hash: String,
    records: u64,
    rejected: u64,
    parts: usize,
}

fn checkpoint(dir: &Path, name: &str, data: &impl Serialize) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(name))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn ingest(path: &Path, hash: &str, dir: &Path, scope: usize) -> Result<Source> {
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .unwrap()
        .to_str()
        .context("source name")?
        .to_owned();
    if dir.join("done.json").is_file() {
        let s: Source = serde_json::from_slice(&fs::read(dir.join("done.json"))?)?;
        ensure!(s.name == name && s.hash == hash);
        return Ok(s);
    }
    ensure!(
        s3graph::prepare::digest(path)? == hash,
        "checksum mismatch for {name}"
    );
    let mut s = Source {
        name,
        hash: hash.to_string(),
        ..Default::default()
    };
    let mut input = BufReader::with_capacity(
        256 << 10,
        MultiBzDecoder::new(BufReader::new(File::open(path)?)),
    );
    let mut rejects = BufWriter::new(File::create(dir.join("rejected.tsv"))?);
    let parser = RdfParser::from_format(RdfFormat::NTriples);
    let mut line = Vec::new();
    let mut line_no = 0u64;
    let mut batch = Batch::default();
    loop {
        line.clear();
        let eof = input.read_until(b'\n', &mut line)? == 0;
        if !eof {
            line_no += 1;
            let mut records = parser.clone().for_slice(&line);
            let Some(result) = records.next() else {
                continue;
            };
            s.records += 1;
            match result {
                Ok(q) => {
                    ensure!(
                        records.next().is_none(),
                        "multiple statements at line {line_no}"
                    );
                    batch.insert(q, scope);
                }
                Err(err) => {
                    s.rejected += 1;
                    // Record the physical line for exact recovery from the pinned input.
                    writeln!(
                        rejects,
                        "{line_no}\t{}",
                        err.to_string().chars().take(200).collect::<String>()
                    )?;
                }
            }
        }
        if !batch.rows.is_empty() && (batch.full() || eof) {
            let p = std::mem::take(&mut batch)
                .write(dir, s.parts)
                .with_context(|| format!("{} part {} at line {line_no}", s.name, s.parts))?;
            checkpoint(dir, &format!("{}.json", s.parts), &p)?;
            s.parts += 1;
            eprintln!(
                "index {} {} {} {} {} {}",
                s.name, s.parts, s.records, s.rejected, p.sizes.objects_bytes, p.max_term
            );
        }
        if eof {
            break;
        }
    }
    rejects.flush()?;
    rejects.get_ref().sync_all()?;
    checkpoint(dir, "done.json", &s)?;
    eprintln!("done {} {} {}", s.name, s.records, s.rejected);
    Ok(s)
}

fn publish(root: &Path, sources: &[Source]) -> Result<()> {
    let opts = Options::default();
    let mut catalog = Catalog::new(opts.codec, opts.aligned);
    catalog.graphs.push(GRAPH.to_owned());
    let mut sizes = Sizes::default();
    let mut postings: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let stage = tempfile::tempdir_in(root)?;
    let mut max_term = 0;
    for (scope, source) in sources.iter().enumerate() {
        let dir = root.join(scope.to_string());
        for part in 0..source.parts {
            let p: Part = serde_json::from_slice(&fs::read(dir.join(format!("{part}.json")))?)?;
            let ordinal = catalog.segments.len();
            let file = dir.join(object(part));
            ensure!(fs::metadata(&file)?.len() == p.sizes.objects_bytes);
            fs::hard_link(&file, stage.path().join(object(ordinal)))?;
            for (key, id) in p.ids {
                postings
                    .entry(key)
                    .or_default()
                    .extend([ordinal.try_into()?, id]);
            }
            max_term = max_term.max(p.max_term);
            sizes.add(&p.sizes);
            catalog.segments.push(Segment {
                placement: None,
                graph_id: Some(0),
                bytes: p.sizes.objects_bytes,
                sections: vec![p.section],
            });
        }
    }
    // Frequent mode safely falls back to a section lookup for every omitted
    // predicate. Store all occurrences of each selected key or none at all.
    let mut entries: Vec<_> = postings
        .into_iter()
        .filter(|(_, ids)| ids.len() >= 8)
        .collect();
    entries.sort_by_key(|(_, ids)| std::cmp::Reverse(ids.len()));
    let mut remaining = 16usize << 20;
    entries.retain(|(key, ids)| {
        let n = key.len() + 32 + ids.len() * 4;
        if n > remaining {
            return false;
        }
        remaining -= n;
        true
    });
    entries.sort_unstable();
    if !entries.is_empty() {
        catalog.predicate_index = Some(PredicateIndex {
            mode: PredicateMode::Frequent,
            entries,
            rare: None,
            frequencies: Default::default(),
            values: vec![],
        });
    }
    let sizes = writer::save(stage.path(), &catalog, sizes)?;
    let pin = serde_json::from_slice(&fs::read(stage.path().join("pin.json"))?)?;
    let roundtrip = writer::load_catalog(&fs::read(stage.path().join("catalog.z"))?, &pin)?;
    ensure!(roundtrip.segments.len() == catalog.segments.len());
    let report = serde_json::json!({"sources":sources,"records":sources.iter().map(|s|s.records).sum::<u64>(),
        "rejected":sources.iter().map(|s|s.rejected).sum::<u64>(),"sections":catalog.segments.len(),
        "max_term":max_term,"sizes":sizes,"pin":pin});
    checkpoint(stage.path(), "coverage.json", &report)?;
    fs::rename(stage.path(), root.join("data"))?;
    File::open(root)?.sync_all()?;
    eprintln!(
        "published {} sections {} stored triples (before cross-section deduplication)",
        catalog.segments.len(),
        sizes.triples
    );
    Ok(())
}

pub fn build(root: &Path, inputs: &Path) -> Result<()> {
    fs::create_dir_all(root)?;
    let lock = File::open(root)?;
    lock.try_lock()?;
    ensure!(!root.join("data").exists(), "index already published");
    let mut entries = Vec::new();
    for line in fs::read_to_string(inputs.join("SHA256SUMS"))?.lines() {
        let (hash, name) = line.split_once("  ").context("checksum format")?;
        if name == "dbpedia_2016-10.nt" {
            continue;
        }
        ensure!(name.ends_with("_en.ttl.bz2") && !name.contains('/') && hash.len() == 64);
        entries.push((inputs.join(name), hash.to_owned()));
    }
    entries.sort();
    ensure!(
        entries.len() == 57 && entries.windows(2).all(|w| w[0].0 != w[1].0),
        "expected all 57 archives"
    );
    let mut jobs: Vec<(usize, PathBuf, String)> = entries
        .into_iter()
        .enumerate()
        .map(|(i, (p, h))| (i, p, h))
        .collect();
    jobs.sort_by_key(|(_, p, _)| std::cmp::Reverse(fs::metadata(p).map(|m| m.len()).unwrap_or(0)));
    let sources = jobs
        .par_iter()
        .map(|(i, path, hash)| Ok((*i, ingest(path, hash, &root.join(i.to_string()), *i)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    publish(root, &sources.into_values().collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use s3graph::{query::Answer, reader::Reader, store::Local};
    #[test]
    fn ingestion_reopens_full_graph_and_accounts_for_bad_lines() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        writeln!(encoder, "# header\n<bad> <urn:p> <urn:o> .")?;
        let large = "あ".repeat(60_000);
        for i in 0..1100 {
            let suffix = if matches!(i, 0 | 512 | 1024) {
                &large[..]
            } else {
                ""
            };
            writeln!(encoder, "<urn:s{i}> <urn:p> \"{i:04}{suffix}\" .")?;
        }
        writeln!(encoder, "_:x <urn:other> <urn:b> .")?;
        let path = dir.join("sample.bz2");
        fs::write(&path, encoder.finish()?)?;
        let pin = s3graph::prepare::digest(&path)?;
        let mut sources = vec![];
        for i in 0..2 {
            let out = dir.join(i.to_string());
            ingest(&path, &pin, &out, i)?;
            let s = ingest(&path, &pin, &out, i)?;
            ensure!(s.records == 1102 && s.rejected == 1 && s.parts == 1);
            sources.push(s);
        }
        publish(dir, &sources)?;
        let data = dir.join("data");
        let pin = serde_json::from_slice(&fs::read(data.join("pin.json"))?)?;
        let mut rd = Reader::open(Box::new(Local(data)), &pin, Default::default())?;
        for i in 0..rd.catalog.segment_count() {
            let mut count = 0;
            let filter = {
                let section = rd.catalog.sections(i).next().unwrap();
                rd.section(i, section).scan_terms(|_| {
                    count += 1;
                    Ok(())
                })?
            };
            ensure!(count == 2204);
            rd.retain_dictionary_filter(filter);
        }
        for i in [0, 1, 511, 512, 513, 1024, 1099] {
            let suffix = if matches!(i, 0 | 512 | 1024) {
                &large[..]
            } else {
                ""
            };
            let q =
                format!(r#"ASK {{ GRAPH <{GRAPH}> {{ <urn:s{i}> <urn:p> "{i:04}{suffix}" }} }}"#);
            ensure!(matches!(rd.query(&q)?, Answer::Ask(true)));
        }
        let Answer::Select { rows, .. } =
            rd.query("SELECT * WHERE { GRAPH ?g { ?s <urn:other> <urn:b> } }")?
        else {
            anyhow::bail!("SELECT")
        };
        ensure!(rows.len() == 2);
        Ok(())
    }
}
