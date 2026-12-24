//! Local, opt-in experiment. Work only on disposable copies of a retained history.
//! See OVERLAP.md. No server, credentials or external datasets are required by tests.
use super::{Database, Snapshot, wire::Mask};
use crate::{
    format::{Row, TERMS},
    pack,
    reader::{Kind, View},
};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{collections::BTreeSet, fs, path::Path};

fn word(view: &View<'_>, d: &crate::dict::Dict, id: usize) -> Result<String> {
    let data = view.dictionary_block(d, id)?;
    let w = d
        .block(id / TERMS, id % TERMS / d.frame_terms, &data)?
        .word(id % d.frame_terms)?;
    Ok(std::str::from_utf8(&w)?.to_owned())
}

fn indices<'a>(s: &'a Snapshot, g: &'a str) -> impl Iterator<Item = usize> + 'a {
    let c = &s.reader.catalog;
    (0..c.segment_count()).filter(move |&i| {
        c.segment_graph(i)
            .is_some_and(|id| c.graph_name(id as usize) == g)
    })
}
fn graph() -> String {
    std::env::var("GRAPH_IRI").expect("set GRAPH_IRI")
}
fn key(version: u64, verb: &str) -> String {
    format!("{version:010}-{verb}.ru")
}

// Reconstruct visible INSERT batches in append order and any intervening
// DELETEs from increasing local masks. Reject histories involving rewrites.
#[test]
#[ignore]
fn extract() -> Result<()> {
    let g = graph();
    let base = Path::new("work/inputs");
    fs::create_dir(base)?;
    let db = Database::local("work/orig")?;
    let end = db.snapshot(None)?.version;
    let mut seen = Vec::new();
    let mut inserts = 0;
    let mut deletes = 0;
    let mut physical = 0;
    let mut masked = 0;
    for v in 1..=end {
        let s = db.snapshot(Some(v))?;
        let rd = &s.reader;
        let mut remove = BTreeSet::new();
        let mut add = String::new();
        let mut n = 0;
        for (idx, i) in indices(&s, &g).enumerate() {
            n += 1;
            let part = rd.catalog.sections(i).next().unwrap();
            let pin = part.root().3;
            let mask: BTreeSet<Row> = match rd.deleted.get(i, part.start) {
                Some(Mask::Owned(b)) => b.clone(),
                Some(Mask::Binary(b)) => b.iter().map(|b| pack::row(b)).collect(),
                None => BTreeSet::new(),
            };
            if idx < seen.len() {
                let (old, prior) = &seen[idx];
                ensure!(
                    pin == *old && mask.is_superset(prior),
                    "not append + sparse deletes"
                );
                if mask == *prior {
                    continue;
                }
                let view = rd.scan_section(i, part)?;
                let d = view.dict()?;
                for ids in mask.difference(prior) {
                    let mut line = String::new();
                    for id in ids {
                        line += &word(&view, &d, *id as usize)?;
                        line.push(' ');
                    }
                    line += ".\n";
                    remove.insert(line);
                    masked += 1;
                }
                seen[idx] = (pin, mask);
            } else {
                let view = rd.scan_section(i, part)?;
                let d = view.dict()?;
                let mut terms = Vec::with_capacity(d.n);
                for id in 0..d.n {
                    let w = word(&view, &d, id)?;
                    ensure!(
                        !w.starts_with("_:"),
                        "cross-request blank identity requires a different replay"
                    );
                    terms.push(w);
                }
                let mut scanned = 0;
                for leaf in view.leaves(0, [0; 3], [u32::MAX; 3])? {
                    let bytes = view.page(&leaf.pin, Kind::Index)?;
                    let (rows, tail) = bytes.as_chunks::<12>();
                    ensure!(tail.is_empty());
                    for x in rows {
                        scanned += 1;
                        let row = pack::row(x);
                        if mask.contains(&row) {
                            masked += 1;
                            continue;
                        }
                        for id in row {
                            add += &terms[id as usize];
                            add.push(' ');
                        }
                        add += ".\n";
                    }
                }
                ensure!(scanned == part.triples);
                physical += scanned;
                seen.push((pin, mask));
            }
        }
        ensure!(n == seen.len(), "removed segment");
        if !remove.is_empty() {
            deletes += 1
        }
        if !add.is_empty() {
            inserts += 1
        }
        for (verb, rows) in [
            ("DELETE", remove.into_iter().collect::<String>()),
            ("INSERT", add),
        ] {
            if !rows.is_empty() {
                fs::write(
                    base.join(key(v, verb)),
                    format!("{verb} DATA {{ GRAPH <{g}> {{\n{rows}}} }}"),
                )?;
            }
        }
    }
    println!(
        "{}",
        json!({"end":end,"inserts":inserts,"deletes":deletes,"segments":seen.len(),"physical":physical,"masked":masked})
    );
    Ok(())
}
