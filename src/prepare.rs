//! Bounded sorted runs and k-way merge. A local identifier is temporary
//! until the term merge assigns an ID in the final, sorted dictionary.
use crate::format::Row;
use anyhow::{Context, Result, ensure};
use oxrdf::Quad;
use oxrdfio::{RdfFormat, RdfParser};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

pub const ORDERS: [&str; 3] = ["spo", "pos", "osp"];
pub fn digest(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut File::open(path)?, &mut h)?;
    Ok(hex::encode(h.finalize()))
}
pub fn terms(dir: &Path) -> Result<impl Iterator<Item = io::Result<String>>> {
    Ok(BufReader::new(File::open(dir.join("terms"))?).lines())
}
pub fn read_row(r: &mut impl BufRead) -> Result<Option<Row>> {
    if r.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut b = [0; 12];
    r.read_exact(&mut b)?;
    Ok(Some(std::array::from_fn(|i| {
        u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap())
    })))
}
pub fn write_row(w: &mut impl Write, row: Row) -> Result<()> {
    for x in row {
        w.write_all(&x.to_le_bytes())?;
    }
    Ok(())
}

type Input = BufReader<File>;
type Output = BufWriter<File>;
fn file(path: &Path) -> Result<Output> {
    Ok(BufWriter::with_capacity(128 << 10, File::create_new(path)?))
}
fn merge<T: Ord>(
    paths: &[PathBuf],
    read: impl Fn(&mut Input) -> Result<Option<T>>,
    mut emit: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    ensure!(paths.len() <= 192, "run count exceeds merge limit");
    let mut inputs = Vec::new();
    let mut heap = BinaryHeap::new();
    for (i, p) in paths.iter().enumerate() {
        let mut r = BufReader::with_capacity(16384, File::open(p)?);
        if let Some(x) = read(&mut r)? {
            heap.push(Reverse((x, i)))
        }
        inputs.push(r);
    }
    while let Some(Reverse((v, i))) = heap.pop() {
        emit(v)?;
        if let Some(x) = read(&mut inputs[i])? {
            heap.push(Reverse((x, i)))
        }
    }
    drop(inputs);
    for p in paths {
        fs::remove_file(p)?
    }
    Ok(())
}
#[derive(Serialize, Deserialize, Default)]
pub struct Stats {
    pub rows: u64,
    pub triples: u64,
    pub terms: u32,
    pub blank: usize,
    pub rejected: Vec<usize>,
    pub max_bytes: usize,
    pub over64: usize,
    pub slot64_waste: usize,
    pub term_bytes: usize,
    pub runs: usize,
    pub temporary_ids: u32,
    pub sha256: String,
    pub source_sha256: String,
}
struct Sorter<'a> {
    dir: &'a Path,
    ids: HashMap<String, u32>,
    bytes: usize,
    runs: Vec<PathBuf>,
    temp: Output,
    stats: Stats,
    aliases: HashMap<String, String>,
    scope: &'a str,
}
impl Sorter<'_> {
    fn row(&mut self, q: Quad) -> Result<()> {
        ensure!(
            q.graph_name.is_default_graph(),
            "one input document per graph required"
        );
        let mut row = [0; 3];
        for (i, mut s) in [
            q.subject.to_string(),
            q.predicate.to_string(),
            q.object.to_string(),
        ]
        .into_iter()
        .enumerate()
        {
            if s.starts_with("_:") {
                let n = self.aliases.len();
                ensure!(
                    n < 500_000 || self.aliases.contains_key(&s),
                    "blank node budget exceeded"
                );
                s = self
                    .aliases
                    .entry(s)
                    .or_insert_with(|| format!("_:{}b{n}", self.scope))
                    .clone()
            }
            ensure!(
                s.len() < crate::format::MAX_DECODED_BYTES && !s.contains(['\n', '\r']),
                "term exceeds dictionary contract"
            );
            self.bytes += s.len();
            row[i] = *self.ids.entry(s).or_insert_with(|| {
                let id = self.stats.temporary_ids;
                self.stats.temporary_ids += 1;
                id
            });
        }
        write_row(&mut self.temp, row)?;
        self.stats.rows += 1;
        if self.bytes >= 24_000_000 || self.ids.len() >= 270_000 {
            self.spill()?
        }
        Ok(())
    }
    fn spill(&mut self) -> Result<()> {
        if self.ids.is_empty() {
            return Ok(());
        }
        ensure!(
            self.runs.len() < 192 && self.stats.temporary_ids <= 24_000_000,
            "term run budget exceeded"
        );
        let mut items: Vec<_> = self.ids.drain().collect();
        items.sort_unstable();
        let path = self.dir.join(format!("terms-{}", self.runs.len()));
        let mut out = file(&path)?;
        for (s, i) in items {
            out.write_all(&i.to_le_bytes())?;
            writeln!(out, "{s}")?
        }
        out.flush()?;
        self.runs.push(path);
        self.bytes = 0;
        Ok(())
    }
    fn finish(mut self) -> Result<Stats> {
        self.spill()?;
        self.temp.flush()?;
        drop(self.temp);
        drop(self.ids);
        let mut st = self.stats;
        st.runs = self.runs.len();
        st.blank = self.aliases.len();
        drop(self.aliases);
        let mut map = vec![0u32; st.temporary_ids as usize];
        let mut prev = String::new();
        let mut out = file(&self.dir.join("terms"))?;
        merge(
            &self.runs,
            |r| {
                if r.fill_buf()?.is_empty() {
                    return Ok(None);
                }
                let mut id = [0; 4];
                r.read_exact(&mut id)?;
                let mut s = String::new();
                r.read_line(&mut s)?;
                ensure!(s.pop() == Some('\n'));
                Ok(Some((s, u32::from_le_bytes(id))))
            },
            |(s, id)| {
                if prev != s {
                    st.terms += 1;
                    st.max_bytes = st.max_bytes.max(s.len());
                    st.over64 += usize::from(s.len() > 64);
                    st.slot64_waste += 64usize.saturating_sub(s.len());
                    st.term_bytes += s.len();
                    writeln!(out, "{s}")?;
                    prev = s;
                }
                map[id as usize] = st.terms - 1;
                Ok(())
            },
        )?;
        out.flush()?;
        drop(out);
        st.sha256 = digest(&self.dir.join("terms"))?;
        let tmp = self.dir.join("temp");
        let mut input = BufReader::with_capacity(128 << 10, File::open(&tmp)?);
        let mut runs: [Vec<PathBuf>; 3] = Default::default();
        let mut buf = Vec::with_capacity(1_000_000);
        loop {
            buf.clear();
            while buf.len() < 1_000_000 {
                let Some(row) = read_row(&mut input)? else {
                    break;
                };
                buf.push(row.map(|x| map[x as usize]));
            }
            if buf.is_empty() {
                break;
            }
            for (j, paths) in runs.iter_mut().enumerate() {
                buf.sort_unstable();
                let path = self.dir.join(format!("{j}-{}", paths.len()));
                let mut f = file(&path)?;
                for row in &mut buf {
                    write_row(&mut f, *row)?;
                    row.rotate_left(1)
                }
                f.flush()?;
                paths.push(path);
            }
        }
        drop(map);
        drop(input);
        drop(buf);
        fs::remove_file(tmp)?;
        for (j, paths) in runs.iter().enumerate() {
            let mut last = None;
            let mut n = 0;
            let mut f = file(&self.dir.join(ORDERS[j]))?;
            merge(paths, read_row, |row| {
                if Some(row) != last {
                    write_row(&mut f, row)?;
                    last = Some(row);
                    n += 1
                }
                Ok(())
            })?;
            f.flush()?;
            if j == 0 {
                st.triples = n
            } else {
                ensure!(st.triples == n)
            }
        }
        Ok(st)
    }
}
pub fn prepare(src: &Path, dir: &Path, scope: &str) -> Result<Stats> {
    prepare_with(src, dir, scope, |f, emit| {
        let ext = src
            .extension()
            .and_then(|s| s.to_str())
            .context("missing RDF extension")?;
        let fmt = if ext == "owl" {
            RdfFormat::RdfXml
        } else {
            RdfFormat::from_extension(ext).context("unknown RDF extension")?
        };
        for q in RdfParser::from_format(fmt).for_reader(BufReader::new(f)) {
            emit(q?)?
        }
        Ok(vec![])
    })
}
pub fn prepare_with(
    src: &Path,
    dir: &Path,
    scope: &str,
    parse: impl FnOnce(File, &mut dyn FnMut(Quad) -> Result<()>) -> Result<Vec<usize>>,
) -> Result<Stats> {
    fs::create_dir(dir)?;
    let sha = digest(src)?;
    let mut sort = Sorter {
        dir,
        ids: HashMap::new(),
        bytes: 0,
        runs: vec![],
        temp: file(&dir.join("temp"))?,
        stats: Stats::default(),
        aliases: HashMap::new(),
        scope,
    };
    let f = File::open(src)?;
    sort.stats.rejected = parse(f, &mut |q| sort.row(q))?;
    let mut st = sort.finish()?;
    st.source_sha256 = sha;
    fs::write(dir.join("stats.json"), serde_json::to_vec_pretty(&st)?)?;
    Ok(st)
}
