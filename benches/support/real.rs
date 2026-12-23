use anyhow::{Result, ensure};
use oxrdfio::{RdfFormat, RdfParser};
use s3graph::{
    predicates::PredicateMode,
    prepare::{digest, prepare, prepare_with},
    writer::{Options, Sizes, from_prepared_with_index},
};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
};
pub const REAL: [(&str, &str, &str); 3] = [
    ("schema", "schema.nt", "urn:rfc226:schema"),
    ("go", "go.owl", "urn:rfc226:go"),
    ("db", "db.ttl.bz2", "urn:rfc226:dbpedia"),
];

pub fn reference(inputs: &Path, out: &Path) -> Result<()> {
    fs::create_dir_all(out)?;
    for (i, (name, path, _)) in REAL.iter().enumerate() {
        let target = out.join(name);
        let src = inputs.join(path);
        let sum = include_str!("../fixtures/inputs.sha256")
            .lines()
            .find(|s| s.ends_with(path))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        ensure!(digest(&src)? == sum, "source mismatch {name}");
        let start = std::time::Instant::now();
        let st = if target.join("stats.json").exists() {
            serde_json::from_slice(&fs::read(target.join("stats.json"))?)?
        } else if i == 2 {
            prepare_with(&src, &target, name, |f, emit| {
                let mut rejected = vec![];
                let mut reader = BufReader::new(bzip2::read::MultiBzDecoder::new(f));
                let mut line = Vec::new();
                let mut n = 0;
                loop {
                    line.clear();
                    if reader.read_until(b'\n', &mut line)? == 0 {
                        break;
                    }
                    n += 1;
                    let mut iter = RdfParser::from_format(RdfFormat::Turtle).for_slice(&line);
                    match iter.next() {
                        None => continue,
                        Some(Err(e)) => {
                            ensure!(matches!(n, 9654322 | 15803534), "DBpedia line {n}: {e}");
                            rejected.push(n)
                        }
                        Some(Ok(q)) => {
                            ensure!(iter.next().is_none());
                            emit(q)?
                        }
                    }
                }
                ensure!(rejected == [9654322, 15803534]);
                Ok(rejected)
            })?
        } else {
            prepare(&src, &target, name)?
        };
        let mut stats = serde_json::to_value(&st)?;
        stats["peak_bytes"] = crate::rss().into();
        stats["seconds"] = start.elapsed().as_secs_f64().into();
        ensure!(crate::rss() <= 256 << 20, "preparation RSS budget exceeded");
        println!("{}", serde_json::json!({"name":name,"stats":stats}));
        ensure!(
            st.sha256
                == [
                    "6d7c0acc27fdd558e96998aa496a0b3eebe9c7d29f193c972ea5630cccbac93a",
                    "b8a4eae7a5aa784cf1c5cf1554eb4bb7e735831d102515c27a13cdffac35187b",
                    "55fc21ce90807b3330687c7a9b5bb2fdbdbd1fdc7a41c48d3b2b4a98e984ff18"
                ][i]
                && st.triples == [17515, 1445043, 18746171][i]
                && st.source_sha256 == sum,
            "reference mismatch {name}"
        );
    }
    Ok(())
}
pub fn real(src: &Path, out: &Path, opts: Options) -> Result<Sizes> {
    let dirs = REAL.map(|(name, _, g)| (src.join(name), g));
    from_prepared_with_index(
        dirs.iter().map(|(p, g)| (p.as_path(), *g)),
        out,
        opts,
        PredicateMode::Frequent,
    )
}
