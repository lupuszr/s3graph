//! Construct bounded on-disk RDF neighborhoods from the vector-only trace.
//! The original DBpedia dumps are scanned offline. No labels from QALD or
//! reference algebra enter this stage. Each question keeps its own graph.
use super::*;
use oxrdfio::{RdfFormat, RdfParser};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use std::{collections::BTreeSet, io::Write};

#[derive(Deserialize)]
struct Trace {
    id: String,
    mode: String,
    hits: Vec<[String; 4]>,
}
type Facts = BTreeSet<String>;
type Keys = FxHashMap<String, BTreeSet<usize>>;
const LIMIT: usize = 256;

pub fn prepare(trace: &str, sources: &[String]) -> Result<()> {
    let tasks = shortlist::tasks()?;
    let input = fs::read_to_string(trace)?;
    let mut nodes = Keys::default();
    let mut pairs = Keys::default();
    let mut seen = BTreeSet::new();
    for row in input.lines() {
        let r: Trace = serde_json::from_str(row)?;
        if r.mode != "masked" {
            continue;
        }
        let i = tasks
            .iter()
            .position(|q| q.id == r.id)
            .context("unknown ID")?;
        ensure!(seen.insert(i) && r.hits.len() <= 10);
        for [s, p, o, _] in r.hits {
            for n in [&s, &o] {
                if n.starts_with("<http://dbpedia.org/resource/") {
                    nodes.entry(n.clone()).or_default().insert(i);
                }
            }
            pairs.entry(format!("{p} {o}")).or_default().insert(i);
        }
    }
    ensure!(seen.len() == tasks.len());
    let dir = Path::new("neighbors");
    fs::create_dir(dir)?;
    let mut graphs = vec![Facts::new(); tasks.len()];
    let pairs_by_object = pairs
        .keys()
        .filter_map(|s| s.split_once(' ').map(|v| v.1))
        .collect::<rustc_hash::FxHashSet<_>>();
    let scan_source = |file: &String| -> Result<Vec<Facts>> {
        let mut lists = vec![Facts::new(); tasks.len()];
        let mut left = FxHashMap::<&str, usize>::default();
        let mut right = FxHashMap::<&str, usize>::default();
        let mut reverse = FxHashMap::<&str, usize>::default();
        let parser = RdfParser::from_format(RdfFormat::NTriples);
        scan(file, |s, p, o| {
            let a = nodes.get_key_value(s);
            let b = nodes.get_key_value(o);
            let c = if p.ends_with("#type>") || p.ends_with("#label>") {
                None
            } else if pairs_by_object.contains(o) {
                pairs.get_key_value(&format!("{p} {o}"))
            } else {
                None
            };
            let mut line = None;
            for (key, counts) in [(a, &mut left), (b, &mut right), (c, &mut reverse)] {
                let Some((key, ids)) = key else { continue };
                let count = counts.entry(key).or_default();
                if *count >= LIMIT {
                    continue;
                }
                let fact = line.get_or_insert_with(|| {
                    let row = format!("{s} {p} {o} .");
                    parser.clone().for_slice(row.as_bytes()).next()?.ok()?;
                    Some(row)
                });
                let Some(fact) = fact else { break };
                *count += 1;
                for &i in ids {
                    lists[i].insert(fact.clone());
                }
            }
            Ok(())
        })?;
        Ok(lists)
    };
    for result in sources
        .par_iter()
        .map(scan_source)
        .collect::<Result<Vec<_>>>()?
    {
        for (dst, src) in graphs.iter_mut().zip(result) {
            dst.extend(src)
        }
    }
    // Retain asserted classes of neighboring resources for type-sensitive probes.
    let mut members = Keys::default();
    for (i, lines) in graphs.iter().enumerate() {
        for row in lines {
            let (s, _) = row.split_once(' ').context("subject")?;
            members.entry(s.into()).or_default().insert(i);
        }
    }
    for file in sources.iter().filter(|f| f.contains("instance_types")) {
        scan(file, |s, p, o| {
            if let Some(ids) = members.get(s) {
                for &i in ids {
                    graphs[i].insert(format!("{s} {p} {o} ."));
                }
            }
            Ok(())
        })?;
    }
    let mut counts = Vec::new();
    for (i, lines) in graphs.iter().enumerate() {
        let mut out = std::io::BufWriter::new(fs::File::create(dir.join(format!("{i:03}.nt")))?);
        for t in lines {
            writeln!(out, "{t}")?;
        }
        out.flush()?;
        counts.push(lines.len());
    }
    eprintln!(
        "{} neighborhoods, {} RDF facts",
        counts.len(),
        counts.iter().sum::<usize>()
    );
    fs::write(dir.join("counts.json"), serde_json::to_vec(&counts)?)?;
    Ok(())
}
