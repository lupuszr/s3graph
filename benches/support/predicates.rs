//! Reproduce the four writer layouts from an ordered local snapshot inventory.
use anyhow::{Context, Result, ensure};
use s3graph::{
    format::object,
    predicates::PredicateMode,
    prepare,
    writer::{self, Options},
};
use std::{fs, path::Path};
const MODES: [(&str, PredicateMode); 4] = [
    ("original", PredicateMode::Off),
    ("presence", PredicateMode::Presence),
    ("local", PredicateMode::Local),
    ("frequent", PredicateMode::Frequent),
];

pub fn prepare_inputs(source: &Path, tmp: &Path) -> Result<Vec<(std::path::PathBuf, String)>> {
    let inventory: Vec<(String, u64)> =
        serde_json::from_slice(&fs::read(source.join("inventory.json"))?)?;

    let mut prepared = Vec::new();
    for (i, (key, size)) in inventory.iter().enumerate() {
        let nt = source.join(format!("nt/{i:04}.nt"));
        ensure!(
            fs::metadata(&nt)?.len() == *size,
            "input size mismatch at {i}"
        );
        ensure!(
            key.len() == 64 && key.bytes().all(|x| x.is_ascii_hexdigit()),
            "invalid graph key"
        );
        let dir = tmp.join(i.to_string());
        let stats = prepare::prepare(&nt, &dir, &format!("d{i}"))?;
        ensure!(stats.triples > 0 && stats.rejected.is_empty());
        prepared.push((dir, format!("urn:sha256:{key}")));
    }
    Ok(prepared)
}
const JOIN_MODES: [(&str, PredicateMode); 4] = [
    ("frequent", PredicateMode::Frequent),
    ("bloom", PredicateMode::BloomV1),
    ("presence", PredicateMode::Presence),
    ("local", PredicateMode::Local),
];

pub fn build(source: &Path, out: &Path, joins: bool) -> Result<()> {
    let modes = if joins { JOIN_MODES } else { MODES };
    let tmp = tempfile::tempdir()?;
    let prepared = prepare_inputs(source, tmp.path())?;
    fs::create_dir(out)?;
    for (name, mode) in modes {
        let dest = out.join(name);
        writer::from_prepared_with_index(
            prepared.iter().map(|(p, g)| (p.as_path(), g.as_str())),
            &dest,
            Options::default().with_frame_terms(if joins { 64 } else { 512 })?,
            mode,
        )?;
    }
    storage(out, joins)
}

pub fn storage(base: &Path, joins: bool) -> Result<()> {
    let modes = if joins { JOIN_MODES } else { MODES };
    let mut expected = None;
    for (name, mode) in modes {
        let dir = base.join(name);
        let data = fs::read(dir.join("catalog.z"))?;
        let pin = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
        let cat = writer::load_catalog(&data, &pin)?;
        let idx = cat.predicate_index.as_ref();
        ensure!(
            idx.map_or(PredicateMode::Off, |i| i.mode) == mode,
            "wrong catalog mode"
        );
        let check = if mode == PredicateMode::BloomV1 {
            let presence = base.join("presence");
            let anchor = serde_json::from_slice(&fs::read(presence.join("pin.json"))?)?;
            let exact = writer::load_catalog(&fs::read(presence.join("catalog.z"))?, &anchor)?;
            let reference = exact.predicate_index.context("missing presence postings")?;
            ensure!(reference.mode == PredicateMode::Presence);
            let sections =
                u32::try_from(cat.segments.iter().map(|s| s.sections.len()).sum::<usize>())?;
            let bloom = idx.context("missing Bloom index")?;
            let mut positive = 0u64;
            let mut negative = 0u64;
            let mut fp = 0u64;
            for (term, ids) in &reference.entries {
                for section in 0..sections {
                    let hit = bloom.may_contain(term, section);
                    if ids.binary_search(&section).is_ok() {
                        ensure!(hit, "Bloom false negative");
                        positive += 1;
                    } else {
                        negative += 1;
                        fp += u64::from(hit);
                    }
                }
            }
            Some(
                serde_json::json!({"present":positive,"absent":negative,"false_positives":fp,"false_negatives":0}),
            )
        } else {
            None
        };
        let mut logical = 0;
        let mut allocated = 0;
        let mut add = |file: &str| -> Result<()> {
            let stat = fs::metadata(dir.join(file))?;
            logical += stat.len();
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                allocated += stat.blocks() * 512;
            }
            Ok(())
        };
        let mut digests = vec![];
        for (i, len) in cat.object_sizes().enumerate() {
            let file = object(i);
            add(&file)?;
            ensure!(fs::metadata(dir.join(&file))?.len() == len);
            digests.push(prepare::digest(&dir.join(file))?);
        }
        add("catalog.z")?;
        add("pin.json")?;
        if let Some(original) = &expected {
            ensure!(original == &digests, "object bytes differ");
        } else {
            expected = Some(digests)
        }
        let triples: u64 = cat
            .segments
            .iter()
            .flat_map(|s| &s.sections)
            .map(|s| s.triples)
            .sum();
        let decoded = match s3graph::catalog::CatalogView::open(data.into(), &pin)?.decoded_len() {
            Some(n) => n as u64,
            None => serde_json::to_vec(&cat)?.len() as u64,
        };
        let entries = idx.map_or(0, |i| i.entries.len());
        let postings = idx.map_or(0, |i| {
            i.entries.iter().map(|(_, v)| v.len()).sum::<usize>()
                / if mode == PredicateMode::Presence {
                    1
                } else {
                    2
                }
        });
        println!(
            "{}",
            serde_json::json!({"dataset":name,"graphs":cat.graphs.len(),"objects":cat.object_sizes().len(),
        "quads":triples,"logical_bytes":logical,"allocated_bytes":allocated,"catalog_bytes":pin.bytes,
        "catalog_decoded":decoded,"membership_check":check,"bloom_bytes":idx.and_then(|i|i.rare.as_ref()).map_or(0,|b|b.bytes()),"predicates":entries,"postings":postings,"catalog_sha256":pin.sha256})
        );
    }
    Ok(())
}
