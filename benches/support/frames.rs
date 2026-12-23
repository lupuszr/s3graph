//! Paired dictionary layouts. Sort once, then check every term in every layout.
use anyhow::{Result, ensure};
use s3graph::{
    format::{TERMS, object},
    predicates::PredicateMode,
    reader::{Policy, Reader},
    store::Local,
    writer::{self, Options},
};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Instant};

pub fn build(source: &Path, base: &Path) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let prepared = super::predicates::prepare_inputs(source, tmp.path())?;
    fs::create_dir(base)?;
    let mut reference = None;
    for width in [512, 16, 32, 64, 128] {
        let name = format!("f{width}");
        let dir = base.join(&name);
        let start = Instant::now();
        let sizes = writer::from_prepared_with_index(
            prepared.iter().map(|(p, g)| (p.as_path(), g.as_str())),
            &dir,
            Options::default().with_frame_terms(width)?,
            PredicateMode::Frequent,
        )?;
        let encode_ms = start.elapsed().as_secs_f64() * 1000.;
        let anchor = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
        let mut reader = Reader::open(Box::new(Local(dir.clone())), &anchor, Policy::default())?;
        let mut hash = Sha256::new();
        let mut frames = 0;
        let mut pages = 0;
        let mut decoded = 0;
        let mut logical = 0;
        let mut allocated = 0;
        let mut measure = |file: &str| -> Result<()> {
            let meta = fs::metadata(dir.join(file))?;
            logical += meta.len();
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                allocated += meta.blocks() * 512;
            }
            Ok(())
        };
        measure("catalog.z")?;
        measure("pin.json")?;
        for i in 0..reader.catalog.segments.len() {
            reader.replay();
            let seg = &reader.catalog.segments[i];
            ensure!(seg.sections.len() == 1);
            let s = &seg.sections[0];
            let view = reader.section(i, s);
            let dict = view.dict()?;
            ensure!(dict.frame_terms == width);
            let file = object(i);
            measure(&file)?;
            let data = fs::read(dir.join(&file))?;
            ensure!(data.len() as u64 == seg.bytes);
            hash.update(&data[..dict.pages[0].0 as usize]);
            hash.update(view.graph().as_bytes());
            hash.update((dict.n as u64).to_le_bytes());
            for start in (0..dict.n).step_by(width) {
                let b = view.dictionary_block(&dict, start)?;
                let block = dict.block(start / TERMS, start % TERMS / width, &b)?;
                ensure!(block.count == width.min(dict.n - start));
                for j in 0..block.count {
                    let value = block.word(j)?;
                    hash.update((value.len() as u64).to_le_bytes());
                    hash.update(value.as_ref());
                }
            }
            pages += dict.pages.len();
            frames += dict.n.div_ceil(width);
            decoded += dict.pages.iter().map(|p| u64::from(p.2)).sum::<u64>();
        }
        hash.update(serde_json::to_vec(&reader.catalog.predicate_index)?);
        let digest = hex::encode(hash.finalize());
        ensure!(
            reference.get_or_insert_with(|| digest.clone()) == &digest,
            "dictionary or index mismatch"
        );
        ensure!(
            logical
                == sizes.objects_bytes
                    + sizes.catalog_bytes
                    + fs::metadata(dir.join("pin.json"))?.len()
        );
        ensure!(crate::rss() <= 256 << 20);
        println!(
            "{}",
            serde_json::json!({"dataset":name,"frame_terms":width,"pages":pages,"frames":frames,
            "seek_table_bytes":if width==TERMS{0}else{4*frames},"dictionary_raw":decoded,
            "graphs":reader.catalog.graphs.len(),"verified_sha256":digest,"catalog_sha256":anchor.sha256,
            "logical_bytes":logical,"allocated_bytes":allocated,"encode_ms":encode_ms,"sizes":sizes})
        );
    }
    Ok(())
}

// Split requests on the single-section DKG fixture into full small objects,
// partial small-object reads, and other ranges. Run separately from timing.
use bytes::Bytes;
use s3graph::{query::Answer, store::Store};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
#[derive(Default)]
struct Counters {
    full: usize,
    pieces: usize,
    other: usize,
    fragmented: BTreeMap<String, usize>,
}
struct Trace(Local, Arc<Mutex<Counters>>);
impl Store for Trace {
    fn get(&self, n: &str, o: u64, b: usize, t: u64) -> Result<Bytes> {
        let mut a = self.1.lock().unwrap();
        if n != "catalog.z" && t <= 65536 {
            if b as u64 == t {
                a.full += 1
            } else {
                a.pieces += 1;
                *a.fragmented.entry(n.to_owned()).or_default() += 1
            }
        } else {
            a.other += 1
        }
        drop(a);
        self.0.get(n, o, b, t)
    }
}
pub fn trace(base: &Path, query: &Path, cache_mib: usize) -> Result<()> {
    let text = fs::read_to_string(query)?;
    for name in ["f512", "f16", "f32", "f64", "f128"] {
        let dir = base.join(name);
        let r = Arc::new(Mutex::new(Counters::default()));
        let anchor = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
        let mut reader = Reader::open(
            Box::new(Trace(Local(dir), r.clone())),
            &anchor,
            Default::default(),
        )?;
        reader.set_cache_mib(cache_mib)?;
        let mut prev = None;
        for phase in ["cold", "warm"] {
            if phase == "warm" {
                reader.replay();
                *r.lock().unwrap() = Counters::default()
            }
            let Answer::Select { mut rows, .. } = reader.query(&text)? else {
                unreachable!()
            };
            rows.sort();
            ensure!(rows.len() == 1645);
            if let Some(old) = prev {
                ensure!(rows == old)
            }
            prev = Some(rows);
            let c = r.lock().unwrap();
            let m = reader.metrics();
            ensure!(c.full + c.pieces + c.other == m.reads as usize);
            println!(
                "{}",
                serde_json::json!({"dataset":name,"phase":phase,"limit_mib":m.cache_limit_bytes >> 20,"cache_bytes":m.cache_bytes,"full_small":c.full,"fragmented_small":c.fragmented.len(),"small_partial_reads":c.pieces,"other":c.other,"reads":m.reads,"rss":crate::rss()})
            );
        }
    }
    Ok(())
}
