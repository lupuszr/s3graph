//! A bounded input buffer for the pinned, blank-node-free DKG sample.
//! This is a sequence of complete updates inside one transaction. Never
//! split arbitrary SPARQL or blank-node scopes on line boundaries.
use super::{keys, memory, minio, remote};
use anyhow::{Context, Result, ensure};
use oxrdf::{NamedNode, Term};
use s3graph::spareval::QueryableDataset;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
    time::Instant,
};

const GRAPH: &str = "urn:s3graph:benchmark:insert";
const PREFIX: &str = "INSERT DATA { GRAPH <urn:s3graph:benchmark:insert> {\n";
const PIN: &str = "9a7339a0e1e3dde71eac70d5037761b5b3f3cbbfb88b433394f9f8d67e33f6a4";

pub fn run(backend: &str, input: &Path, dir: &Path, mib: Option<usize>) -> Result<()> {
    minio::require_backend(backend)?;
    ensure!(matches!(mib, None | Some(0 | 2 | 8 | 24)));
    let mut sha = Sha256::new();
    std::io::copy(&mut File::open(input)?, &mut sha)?;
    ensure!(hex::encode(sha.finalize()) == PIN);
    let files = keys(dir)?;
    remote(backend, dir, &files, Default::default(), 1, |open| {
        let db = open()?;
        let mut source = BufReader::new(File::open(input)?);
        let mut line = String::new();
        let mut update = String::from(PREFIX);
        let mut parts = 0;
        let mut window = None;
        let (c, us, staged, request) = if let Some(mib) = mib {
            let limit = mib << 20;
            let t = Instant::now();
            let mut tx = db.begin("large-import")?;
            ensure!(tx.base_version() == 545);
            if mib == 0 {
                source.read_to_string(&mut update)?;
                update.push_str("} }");
                tx.apply(&update)?;
                parts = 1;
            } else {
                loop {
                    line.clear();
                    let len = source.read_line(&mut line)?;
                    if (len == 0 || update.len() + len + 3 > limit) && update.len() > PREFIX.len() {
                        update.push_str("} }");
                        tx.apply(&update)?;
                        parts += 1;
                        update.truncate(PREFIX.len());
                    }
                    if len == 0 {
                        break;
                    }
                    ensure!(update.len() + len + 3 <= limit);
                    update.push_str(&line);
                }
            }
            drop(update);
            let staged = t.elapsed().as_micros();
            let c = tx.commit()?;
            (c, t.elapsed().as_micros(), Some(staged), None)
        } else {
            // Same preloaded request and timing boundaries as the embedded engines.
            source.read_to_string(&mut update)?;
            update.push_str("} }");
            let digest = hex::encode(Sha256::digest(update.as_bytes()));
            parts = 1;
            let epoch = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let start = epoch()?.as_nanos();
            let t = Instant::now();
            let c = db.update("large-import", &update)?;
            let us = t.elapsed().as_micros();
            window = Some([start, epoch()?.as_nanos()]);
            (c, us, None, Some(digest))
        };
        let peak = memory::rss();
        let io = db.take_io();
        ensure!(c.version == 546 && !c.replayed && c.conflicts == 0);
        ensure!(io.data_reads > 0 && io.puts == io.data_reads + 3 && io.deletes == 1);
        drop(db);

        // Compare every triple in a fresh snapshot outside the measured write.
        let snap = open()?.snapshot(None)?;
        ensure!(snap.version == c.version);
        let graph = Term::NamedNode(NamedNode::new(GRAPH)?);
        let mut expected = Vec::new();
        for line in BufReader::new(File::open(input)?).lines() {
            expected.push(Sha256::digest(line?.as_bytes()));
        }
        let mut actual = Vec::new();
        for q in (&snap.reader).internal_quads_for_pattern(None, None, None, Some(Some(&graph))) {
            let q = q?;
            ensure!(q.graph_name.as_ref() == Some(&graph));
            actual.push(Sha256::digest(
                format!("{} {} {} .", q.subject, q.predicate, q.object).as_bytes(),
            ));
        }
        actual.sort_unstable();
        expected.sort_unstable();
        ensure!(actual.len() == 80400 && actual == expected, "RDF mismatch");
        let old = open()?.snapshot(Some(545))?;
        ensure!(matches!(
            old.query(&format!("ASK {{ GRAPH <{GRAPH}> {{ ?s ?p ?o }} }}"))?,
            s3graph::query::Answer::Ask(false)
        ));
        println!(
            "{}",
            json!({"backend":backend,"mib":mib,"parts":parts,"version":c.version,
            "rows":actual.len(),"input":PIN,"bytes":input.metadata().context("input disappeared")?.len(),
            "window_ns":window,"request":request,"stage_us":staged,"us":us,"io":io,"peak":peak,"verified_peak":memory::rss()})
        );
        Ok(())
    })
}

/// Inspect borrowing outside the timed worker so a second parse cannot warm it.
pub fn audit(input: &Path) -> Result<()> {
    use s3graph::insert_parser::{InsertTerm, SparqlParser};
    let mut text = String::from(PREFIX);
    File::open(input)?.read_to_string(&mut text)?;
    ensure!(hex::encode(Sha256::digest(&text.as_bytes()[PREFIX.len()..])) == PIN);
    text.push_str("} }");
    let mut borrowed = 0u64;
    let mut bytes = 0u64;
    let mut lines = text[PREFIX.len()..text.len() - 3].lines();
    let rows = SparqlParser::new()
        .fold_insert_data(&text, 0u64, |rows, graph, triple| -> Result<()> {
            ensure!(graph.is_some_and(|g| g.as_str() == GRAPH));
            let mut line = lines.next().context("extra triple")?;
            for term in triple {
                let term = match term {
                    InsertTerm::Verbatim(t) => {
                        ensure!(text.as_bytes().as_ptr_range().contains(&t.as_ptr()));
                        borrowed += 1;
                        bytes += t.len() as u64;
                        std::borrow::Cow::Borrowed(t)
                    }
                    InsertTerm::Parsed(t) => std::borrow::Cow::Owned(t.to_string()),
                };
                line = line
                    .strip_prefix(term.as_ref())
                    .and_then(|l| l.strip_prefix(' '))
                    .context("RDF mismatch")?;
            }
            ensure!(line == ".");
            *rows += 1;
            Ok(())
        })?
        .context("input did not stream")?;
    ensure!(rows == 80400 && lines.next().is_none());
    println!(
        "{}",
        json!({"request":hex::encode(Sha256::digest(text.as_bytes())),
        "rows":rows,"borrowed_terms":borrowed,"owned_terms":3*rows-borrowed,"borrowed_bytes":bytes})
    );
    Ok(())
}
