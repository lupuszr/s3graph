//! Read the original external R226DIC1 pins and inspect generated sections.
use crate::{
    format::*,
    reader::{Kind, Policy, Reader, entries},
    store::{Local, Store},
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
#[derive(Deserialize)]
struct Original {
    graph: String,
    root: Pin,
    indexes: [Pin; 3],
    total: u64,
    terms: usize,
    mode: u8,
}
struct FileSource(PathBuf);
impl Store for FileSource {
    fn get(&self, _: &str, offset: u64, n: usize, total: u64) -> Result<Bytes> {
        Local(self.0.parent().context("missing parent")?.to_owned()).get(
            self.0
                .file_name()
                .and_then(|s| s.to_str())
                .context("file name")?,
            offset,
            n,
            total,
        )
    }
}
pub fn original(file: &Path, pins: &Path, variant: &str) -> Result<Reader> {
    let mut pins: HashMap<String, Original> = serde_json::from_slice(&fs::read(pins)?)?;
    let p = pins.remove(variant).context("missing dictionary mode")?;
    let mut cat = Catalog::new(Codec::Raw, false);
    cat.graphs.push(p.graph);
    let mut prev = 0;
    for entry in p.indexes.iter().chain([&p.root]) {
        entry.check_metadata(prev, p.total)?;
        prev = entry.end()?
    }
    ensure!(prev == p.total);
    // The old external pin omits the triple count. Sum the verified leaf lengths.
    let source = FileSource(file.to_owned());
    let fetch = |pin: &Pin| -> Result<Bytes> {
        let b = source.get("", pin.0, pin.1 as usize, p.total)?;
        pin.verify(&b)?;
        Ok(b)
    };
    let mut triples = 0;
    let spo = &p.indexes[0];
    let dirs = entries(&fetch(spo)?, 0, spo.0)?;
    for dir in &dirs {
        for leaf in entries(&fetch(&dir.pin)?, 0, dirs[0].pin.0)? {
            ensure!(leaf.pin.2 % 12 == 0);
            triples += u64::from(leaf.pin.2 / 12)
        }
    }
    let s = Section {
        ibf: vec![],
        start: 0,
        root: p.root,
        indexes: p.indexes,
        triples,
        predicates: vec![],
        subjects: None,
        objects: vec![],
    };
    cat.segments.push(Segment {
        placement: None,
        graph_id: Some(0),
        bytes: p.total,
        sections: vec![s],
    });
    let rd = Reader::new(cat, Box::new(source), Policy::default())?;
    let d = rd
        .section(0, rd.catalog.sections(0).next().unwrap())
        .dict()?;
    ensure!(d.flags == p.mode && d.n == p.terms);
    Ok(rd)
}
pub fn inspect(rd: &Reader, i: usize) -> Result<serde_json::Value> {
    ensure!(i < rd.catalog.segment_count(), "missing segment");
    let bytes = rd.catalog.segment_bytes(i);
    let mut sections = vec![];
    for sec in rd.catalog.sections(i) {
        let v = rd.section(i, sec);
        let d = v.dict()?;
        let mut indexes = vec![];
        let mut start = sec.start;
        for order in 0..3 {
            let p = sec.index(order);
            let groups = entries(&v.page(&p, Kind::Directory)?, start, p.0)?;
            start = p.end()?;
            let leaves = v.leaves(order, [0; 3], [u32::MAX; 3])?;
            let range = |a: &[crate::reader::Entry]| -> Result<_> {
                Ok([a[0].pin.0, a.last().unwrap().pin.end()? - 1])
            };
            indexes.push(json!({"order":crate::prepare::ORDERS[order],"leaves":range(&leaves)?,"count":leaves.len(),"dirs":range(&groups)?,"root":[p.0,p.end()?-1],"first_pin":leaves[0].pin}));
        }
        let header = 16 + v.graph().len();
        let root = sec.root();
        sections.push(json!({"graph":v.graph(),"terms":d.n,"triples":sec.triples,"indexes":indexes,"dictionary":{"flags":d.flags,"frame_terms":d.frame_terms,"pages":d.pages.len(),"payload":[d.pages[0].0,d.pages.last().unwrap().end()?-1],"root":[root.0,root.end()?-1],"header":header,"prefixes":d.prefixes.len()-1,"prefix_bytes":d.sparse_at-header,"sparse_bytes":root.1 as usize-d.sparse_at-d.frames.bytes,"frame_directory_bytes":d.frames.bytes}}))
    }
    let range = rd.catalog.range(i, 0, bytes)?;
    Ok(
        json!({"bytes":bytes,"graph_id":rd.catalog.segment_graph(i),"codec":rd.catalog.codec(),
        "object":object(range.id),"object_bytes":range.total,"segment_offset":range.start,
        "predicate_index":rd.catalog.predicate_summary().map(|(mode,keys)|json!({"mode":mode,"keys":keys})),
        "sections":sections}),
    )
}
