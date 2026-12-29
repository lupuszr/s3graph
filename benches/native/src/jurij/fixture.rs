//! A deterministic workload built from aggregate counts only. No original
//! graph names, RDF terms, documents, queries or answers belong in CI.
use anyhow::{Result, ensure};
use bytes::Bytes;
use flate2::read::GzDecoder;
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
};

pub const BATCH: usize = 200_000;
pub const TOTAL: usize = 732_253;
const INPUT_BYTES: u64 = 305_875_897;
const SELECTED: usize = 14_650;
const PROGRAMS: usize = 1_898;
const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const CLASS: &str = "urn:bench:record";
const PREFIX: &str = "urn:bench:item:";
const FIELDS: [&str; 8] = [
    "format", "edition", "body", "extra", "link", "owner", "title", "note",
];

pub struct Case {
    pub name: &'static str,
    pub query: Bytes,
    pub rows: usize,
    pub expected: Option<Value>,
}

pub fn prepare(dir: &Path, private: Option<&Path>) -> Result<Vec<Case>> {
    let mut files: Vec<_> = (0..TOTAL.div_ceil(BATCH))
        .map(|n| File::create(dir.join(n.to_string())).map(BufWriter::new))
        .collect::<std::io::Result<_>>()?;
    let specs = [
        ("short", "list.other", PROGRAMS),
        ("explicit", "list.today", PROGRAMS),
        ("detail", "program.today", 1),
    ];
    let mut cases = Vec::new();
    if let Some(path) = private {
        ensure!(
            std::env::var_os("CI").is_none(),
            "private input is local only"
        );
        let mut source = BufReader::new(GzDecoder::new(File::open(path.join("store.nq.gz"))?));
        let mut line = Vec::new();
        let mut count = 0;
        while source.read_until(b'\n', &mut line)? > 0 {
            ensure!(count < TOTAL, "unexpected dataset size");
            files[count / BATCH].write_all(&line)?;
            count += 1;
            line.clear();
        }
        ensure!(count == TOTAL, "unexpected dataset size");
        for (name, key, rows) in specs {
            let query = fs::read(path.join(format!("questions/{key}.rq")))?.into();
            cases.push(Case {
                name,
                query,
                rows,
                expected: None,
            });
        }
    } else {
        let prefix = format!("urn:bench:collection:{:0>112}", "1");
        let graphs: Vec<_> = (1..=SELECTED)
            .map(|i| {
                let width = match i {
                    1..=9 => 1,
                    10..=96 => 2,
                    97..=994 => 3,
                    995..=8740 => 4,
                    _ => 5,
                };
                format!("{prefix}{i:0width$}")
            })
            .collect();
        let expected = generate(&mut files, &graphs)?;
        let queries = queries(graphs, &prefix)?;
        for (((name, _, rows), query), answer) in specs.into_iter().zip(queries).zip(expected) {
            cases.push(Case {
                name,
                query: query.into(),
                rows,
                expected: Some(answer),
            });
        }
    }
    for file in &mut files {
        file.flush()?;
    }
    let bytes = files.iter().try_fold(0u64, |n, file| {
        file.get_ref().metadata().map(|m| n + m.len())
    })?;
    ensure!(bytes == INPUT_BYTES, "unexpected input length {bytes}");
    Ok(cases)
}

fn item(id: usize) -> String {
    format!("{PREFIX}{id:0101}")
}

fn queries(mut graphs: Vec<String>, prefix: &str) -> Result<[String; 3]> {
    graphs.sort_unstable();
    let mut dataset = String::new();
    let mut values = String::new();
    for g in &graphs {
        write!(dataset, "FROM <{g}> ")?;
        write!(values, "<{g}> ")?;
    }
    for g in &graphs {
        write!(dataset, "FROM NAMED <{g}> ")?;
    }
    let list = format!("GRAPH ?g {{ ?x a <{CLASS}> FILTER(STRSTARTS(STR(?x), \"{PREFIX}\")) }}");
    let short = format!("SELECT ?g ?x WHERE {{ {list} FILTER(STRSTARTS(STR(?g), \"{prefix}\")) }}");
    let long = format!("SELECT DISTINCT ?x {dataset}WHERE {{ VALUES ?g {{ {values}}} {list} }}");
    let subject = item(1);
    let mut detail = format!(
        "SELECT DISTINCT ?g {} {dataset}WHERE {{ VALUES ?g {{ {values}}} GRAPH ?g {{ <{subject}> a <{CLASS}> . ",
        FIELDS.map(|f| format!("?{f}")).join(" ")
    );
    for (i, field) in FIELDS.iter().enumerate() {
        let triple = format!("<{subject}> <urn:bench:{field}> ?{field} . ");
        if i < 3 {
            detail.push_str(&triple)
        } else {
            write!(detail, "OPTIONAL {{ {triple} }} ")?;
        }
    }
    detail.push_str("} }");
    let mut result = [short, long, detail];
    // Match the parser and transport load, down to request length.
    for (text, size) in result.iter_mut().zip([323, 6_402_013, 6_403_356]) {
        ensure!(
            text.len() <= size,
            "query longer than profile by {}",
            text.len() - size
        );
        text.extend(std::iter::repeat_n(' ', size - text.len()));
    }
    Ok(result)
}

fn uri(value: &str) -> Value {
    json!({"type":"uri", "value":value})
}
fn answer(vars: &[&str], rows: Vec<Value>) -> Value {
    json!({"head":{"vars":vars},"results":{"bindings":rows}})
}

// Variable-length, compressible payloads with distinct content per record.
fn text(id: usize, size: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    let mut state = ((id as u64) + 1).wrapping_mul(0x9e3779b97f4a7c15);
    let mut body = String::with_capacity(size);
    // Keep a repeated suffix like a document with a common template.
    let unique = if size > 100 {
        size * 78 / 100
    } else {
        size * 65 / 100
    };
    for _ in 0..unique {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        body.push(CHARS[(state >> 58) as usize] as char);
    }
    body.extend(std::iter::repeat_n('x', size - unique));
    body
}

struct Sink<'a> {
    files: &'a mut [BufWriter<File>],
    count: usize,
}
impl Sink<'_> {
    fn row(&mut self, g: &str, s: &str, p: &str, o: &str) -> Result<()> {
        writeln!(self.files[self.count / BATCH], "<{s}> <{p}> {o} <{g}> .")?;
        self.count += 1;
        Ok(())
    }
    fn background(&mut self, g: &str, start: usize, rows: usize) -> Result<()> {
        for i in start..start + rows {
            // A genuine match outside the selected graphs catches missing
            // dataset restrictions and missing outer prefix filters.
            if i == 0 {
                self.row(g, &item(0), TYPE, &format!("<{CLASS}>"))?;
                continue;
            }
            let s = format!("urn:bench:other:{:080}", i / 7);
            let p = format!("urn:bench:property:{:032}", i % 79);
            // Mix 90- and 91-byte literals to hit the measured total.
            let o = if i % 7 == 0 {
                format!("<urn:bench:ref:{:072}>", i)
            } else {
                format!("\"{}\"", text(i, 91 - usize::from(i <= 120_096)))
            };
            self.row(g, &s, &p, &o)?;
        }
        Ok(())
    }
}

fn generate(files: &mut [BufWriter<File>], graphs: &[String]) -> Result<[Value; 3]> {
    let mut out = Sink { files, count: 0 };
    let mut short = Vec::new();
    let mut long = Vec::new();
    let mut detail = Vec::new();
    let mut program = 0;
    let mut n = 0;
    // Histograms of the 1-, 5-, 7- and 21-quad graphs in the four uploads.
    let batches = [
        [25, 2607, 724, 986],
        [12, 2607, 365, 758],
        [6, 2841, 286, 859],
        [31, 1431, 522, 590],
    ];
    let mut noise = 0;
    for (batch, counts) in batches.iter().enumerate() {
        for (&count, size) in counts.iter().zip([1, 5, 7, 21]) {
            for k in 0..count {
                // Scatter matching names through the sorted graph directory.
                let g = &graphs[(n * 7919) % SELECTED];
                n += 1;
                if size == 7 || (batch == 3 && size == 5 && k == 0) {
                    program += 1;
                    let s = item(program);
                    short.push(json!({"g":uri(g),"x":uri(&s)}));
                    long.push(json!({"x":uri(&s)}));
                    out.row(g, &s, TYPE, &format!("<{CLASS}>"))?;
                    let mut row = json!({"g":uri(g)});
                    for (i, field) in FIELDS.iter().take(size - 1).enumerate() {
                        let value = text(program * 10 + i, [12, 9, 4250, 1190, 52, 38][i]);
                        out.row(
                            g,
                            &s,
                            &format!("urn:bench:{field}"),
                            &format!("\"{value}\""),
                        )?;
                        if program == 1 {
                            row[field] = json!({"type":"literal","value":value});
                        }
                    }
                    if program == 1 {
                        detail.push(row);
                    }
                } else {
                    for j in 0..size {
                        let s = format!(
                            "urn:bench:entity:{:094}",
                            n * 2 + usize::from(size == 5 && j > 1)
                        );
                        if j == 0 && size == 21 {
                            // This record has the target class but fails the inner filter.
                            let class = if k == 0 { CLASS } else { "urn:bench:unrelated" };
                            out.row(g, &s, TYPE, &format!("<{class}>"))?;
                        } else {
                            let len = match (size, j) {
                                (5, 1) => 840,
                                (21, 1) => 1950,
                                (21, 3) => 1600,
                                _ => 32,
                            };
                            let p = format!("urn:bench:attribute:{j:024}");
                            out.row(g, &s, &p, &format!("\"{}\"", text(n * 32 + j, len)))?;
                        }
                    }
                }
            }
        }
        // Two very large unrelated graphs share the input batches.
        let extra = [3348, 23774, 15156, 12204][batch];
        out.background(&format!("urn:bench:noise:{:0120}", 1), noise, extra)?;
        noise += extra;
        if batch == 3 {
            let mut id = 2;
            for (size, num) in [
                (1, 92),
                (4, 104),
                (5, 690),
                (7, 512),
                (8, 3),
                (17, 1),
                (18, 2),
                (21, 339),
                (23, 1),
                (39, 1),
                (41, 1),
                (77, 1),
                (86, 1),
                (885, 1),
                (2092, 1),
                (2138, 1),
                (2154, 1),
            ] {
                for _ in 0..num {
                    let graph = format!("urn:bench:noise:{id:0120}");
                    out.background(&graph, noise, size)?;
                    noise += size;
                    id += 1;
                }
            }
            ensure!(id == 1754);
        }
        let end = ((batch + 1) * BATCH).min(TOTAL - 6);
        let rest = end
            .checked_sub(out.count)
            .ok_or_else(|| anyhow::anyhow!("batch overflow"))?;
        out.background(&format!("urn:bench:noise:{:0120}", 0), noise, rest)?;
        noise += rest;
    }
    for i in 0..6 {
        writeln!(out.files[3], "<urn:bench:default> <urn:bench:p> \"{i}\" .")?;
    }
    ensure!(out.count + 6 == TOTAL && n == SELECTED && program == PROGRAMS && noise == 604_411);
    let mut vars = vec!["g"];
    vars.extend(FIELDS);
    Ok([
        answer(&["g", "x"], short),
        answer(&["x"], long),
        answer(&vars, detail),
    ])
}
