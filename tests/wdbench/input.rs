use anyhow::{Context, Result, ensure};
use bzip2::read::MultiBzDecoder;
use oxrdfio::{RdfFormat, RdfParser};
use s3graph::{
    format::{Catalog, Segment, object},
    predicates::PredicateBuilder,
    writer::{self, Options, Sizes, Writer},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufReader, BufWriter, Read},
    path::Path,
};

const ROOT: &str = "target/wdbench";
const FILES: [(&str, usize, &str); 5] = [
    (
        "single_bgps",
        280,
        "9cc37e9fab345adde151f04c3596c26cd716c049f1141cfb232f6cdfee53aa24",
    ),
    (
        "multiple_bgps",
        681,
        "eda026a5b75018ce0c425d555bf357ddc3af361311ca7d84d9c8fb5ca583d348",
    ),
    (
        "paths",
        660,
        "d2a1aa87a2b256d22b71765648b7136eaa7942a8aa737e0b933e5106d2a81cec",
    ),
    (
        "opts",
        498,
        "e6f8d1a24df1af3893f3f7ce4a372c494f5d101133ce5398b59fbd79988f5c7a",
    ),
    (
        "c2rpqs",
        539,
        "a3fa446a74c3c05a901708f41616d6d7861ddab7f082ce6107caeba372a7c233",
    ),
];

fn verified(file: &str, sha256: &str) -> Result<Vec<u8>> {
    let path = Path::new(ROOT).join(file);
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        hex::encode(Sha256::digest(&bytes)) == sha256,
        "wrong SHA-256 for {file}"
    );
    Ok(bytes)
}

pub fn queries() -> Result<Vec<(String, String)>> {
    let mut queries = Vec::new();
    for (suite, count, sha256) in FILES {
        let text = String::from_utf8(verified(&format!("Queries/{suite}.txt"), sha256)?)?;
        ensure!(text.lines().count() == count, "wrong size for {suite}");
        for (i, line) in text.lines().enumerate() {
            let (id, pattern) = line.split_once(',').context("missing query ID")?;
            ensure!(id.parse::<usize>()? == i + 1 && !pattern.is_empty());
            queries.push((
                format!("{suite}/{id}"),
                format!("SELECT * WHERE {{ {pattern} }}"),
            ));
        }
    }
    Ok(queries)
}

pub fn sample() -> Result<Vec<u8>> {
    let prefix = verified(
        "prefix.bz2",
        "16d65543d9afdb98d6d7deac4922e33bd4305df6cfaa2986f20ba2b3144122c0",
    )?;
    // Stop after exactly 100,000 complete lines. The next bzip2 block is partial.
    let mut nt = vec![0; 11_727_129];
    MultiBzDecoder::new(prefix.as_slice()).read_exact(&mut nt)?;
    ensure!(
        hex::encode(Sha256::digest(&nt))
            == "23739931b1bcb02b979843fdfb3177491bbf062593eb1476c0adad4dd745de5f"
    );
    Ok(nt)
}

pub fn full_counts() -> Result<HashMap<String, usize>> {
    Ok(serde_json::from_slice(&verified(
        "full-counts.json",
        "31ac5a302271974572472127c63f129441cf2a03299d65e6261b66b6757c0e8a",
    )?)?)
}

pub fn full_dump() -> Result<impl Read> {
    use md5::{Digest, Md5};
    use std::io::Seek;

    let path =
        std::env::var_os("WDBENCH_DUMP").context("set WDBENCH_DUMP to Figshare file 34816081")?;
    let mut file = File::open(path)?;
    ensure!(
        file.metadata()?.len() == 9_153_289_264,
        "wrong WDBench dump length"
    );
    // Check Figshare's published checksum without unpacking to disk.
    let mut md5 = Md5::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        md5.update(&buf[..n]);
    }
    ensure!(
        hex::encode(md5.finalize()) == "b3ef85c9106100808a7e6e9315326059",
        "wrong Figshare MD5"
    );
    file.rewind()?;
    Ok(MultiBzDecoder::new(BufReader::new(file)))
}

pub enum Dataset {
    Sample,
    Full,
}

impl Dataset {
    fn parser(&self) -> RdfParser {
        let parser = RdfParser::from_format(RdfFormat::NTriples);
        match self {
            Self::Sample => parser,
            // The checksum-pinned archive contains IRIs with multiple '#' characters
            // (e.g. row 28,068,467). Keep their spelling and count every input row.
            Self::Full => parser.lenient(),
        }
    }
}

#[test]
fn full_parser_preserves_multiple_fragment_separators() -> Result<()> {
    let row = b"<urn:s> <urn:p> <https://example.org/a#b#c> .\n";
    ensure!(
        Dataset::Sample
            .parser()
            .for_slice(row)
            .next()
            .unwrap()
            .is_err()
    );
    let mut triples = Dataset::Full.parser().for_slice(row);
    let triple = triples.next().context("missing triple")??;
    ensure!(triple.object.to_string() == "<https://example.org/a#b#c>");
    ensure!(triples.next().is_none());
    Ok(())
}

// One parser preserves blank node identity across all segments. Avoid a giant
// decompressed file and the single-document limits of the external sorter.
pub fn build(source: impl Read, out: &Path, dataset: Dataset) -> Result<Sizes> {
    let (batch, expected_rows): (usize, usize) = match dataset {
        Dataset::Sample => (50_000, 100_000),
        Dataset::Full => (2_000_000, 1_257_169_959),
    };
    let opts = Options::default();
    let mut catalog = Catalog::new(opts.codec, opts.aligned);
    let mut predicates = PredicateBuilder::new(Default::default());
    let mut sizes = Sizes::default();
    let mut triples = dataset.parser().for_reader(BufReader::new(source));
    let mut count = 0;
    let start = std::time::Instant::now();
    loop {
        let mut ids = HashMap::new();
        let mut rows = Vec::new();
        for triple in triples.by_ref().take(batch) {
            let q = triple.with_context(|| format!("N-Triples row {}", count + 1))?;
            rows.push(
                [
                    q.subject.to_string(),
                    q.predicate.to_string(),
                    q.object.to_string(),
                ]
                .map(|term| {
                    let id = ids.len() as u32;
                    *ids.entry(term).or_insert(id)
                }),
            );
            count += 1;
        }
        if rows.is_empty() {
            break;
        }
        let mut sorted: Vec<_> = ids.into_iter().collect();
        sorted.sort_unstable();
        let mut remap = vec![0; sorted.len()];
        let terms: Vec<_> = sorted
            .into_iter()
            .enumerate()
            .map(|(new, (word, old))| {
                remap[old as usize] = new as u32;
                word
            })
            .collect();
        for row in &mut rows {
            *row = row.map(|id| remap[id as usize]);
        }
        rows.sort_unstable();
        rows.dedup();
        let f = File::create_new(out.join(object(catalog.segments.len())))?;
        let mut writer = Writer::new(BufWriter::new(f), opts).with_predicates(&mut predicates);
        let section = writer.memory("", &terms, &mut rows)?;
        let segment = writer.finish()?;
        sizes.add(&segment);
        catalog.segments.push(Segment {
            placement: None,
            graph_id: None,
            bytes: segment.objects_bytes,
            sections: vec![section],
        });
        if matches!(dataset, Dataset::Full) {
            println!(
                "{}",
                serde_json::json!({"stage":"index", "segment":catalog.segments.len(),
                    "segments":expected_rows.div_ceil(batch), "rows":count, "total":expected_rows,
                    "elapsed_s":start.elapsed().as_secs(), "object_bytes":sizes.objects_bytes,
                    "peak_rss_bytes":super::peak_rss()})
            );
        }
    }
    ensure!(
        count == expected_rows,
        "parsed {count} rows, expected {expected_rows}"
    );
    predicates.finish(&mut catalog)?;
    writer::save(out, &catalog, sizes)
}
