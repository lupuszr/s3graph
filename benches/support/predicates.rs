//! Reproduce the four writer layouts from an ordered local snapshot inventory.
use anyhow::{Result, ensure};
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
pub fn build(source: &Path, out: &Path) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let prepared = prepare_inputs(source, tmp.path())?;
    fs::create_dir(out)?;
    for (name, mode) in MODES {
        let dest = out.join(name);
        writer::from_prepared_with_index(
            prepared.iter().map(|(p, g)| (p.as_path(), g.as_str())),
            &dest,
            Options::default().with_frame_terms(512)?,
            mode,
        )?;
    }
    storage(out)
}

pub fn storage(base: &Path) -> Result<()> {
    let mut expected = None;
    for (name, mode) in MODES {
        let dir = base.join(name);
        let data = fs::read(dir.join("catalog.z"))?;
        let pin = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
        let cat = writer::load_catalog(&data, &pin)?;
        let idx = cat.predicate_index.as_ref();
        ensure!(
            idx.map_or(PredicateMode::Off, |i| i.mode) == mode,
            "wrong catalog mode"
        );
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
        let decoded = std::io::copy(
            &mut flate2::read::ZlibDecoder::new(&data[..]),
            &mut std::io::sink(),
        )?;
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
        "catalog_decoded":decoded,"predicates":entries,"postings":postings,"catalog_sha256":pin.sha256})
        );
    }
    Ok(())
}
