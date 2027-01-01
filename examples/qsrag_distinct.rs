//! Count distinct RDF triples on one immutable, single-graph public_kb snapshot.
//! A Bloom pass identifies possible repeats. A second pass compares actual RDF
//! terms for every occurrence of those fingerprints, including the first one.
use anyhow::{Context, Result, ensure};
use s3graph::{
    pack,
    reader::{Kind, Reader},
    store::Local,
};
use std::{collections::HashSet, fs, path::PathBuf};
use xxhash_rust::xxh3::xxh3_64;

fn scan(
    reader: &mut Reader,
    suspects: Option<&HashSet<u64>>,
    mut row: impl FnMut(u64, [&[u8]; 3]),
) -> Result<u64> {
    let mut total = 0;
    for i in 0..reader.catalog.segment_count() {
        reader.replay();
        for section in reader.catalog.sections(i) {
            let view = reader.section(i, section);
            ensure!(view.graph() == "urn:dbpedia:facts");
            let mut hashes = Vec::new();
            let mut words = Vec::new();
            let mut offsets = vec![0];
            view.scan_terms(|bytes| {
                hashes.push(xxh3_64(bytes));
                if suspects.is_some() {
                    words.extend_from_slice(bytes);
                    offsets.push(words.len());
                }
                Ok(())
            })?;
            let mut count = 0;
            let leaves = view.leaves(0, [0; 3], [u32::MAX; 3])?;
            for group in leaves.chunks(64) {
                view.gather(
                    &group.iter().map(|e| &e.pin).collect::<Vec<_>>(),
                    Kind::Index,
                )?;
                for leaf in group {
                    let bytes = view.page(&leaf.pin, Kind::Index)?;
                    ensure!(bytes.len() % 12 == 0);
                    for entry in bytes.chunks_exact(12) {
                        let ids = pack::row(entry).map(|v| v as usize);
                        ensure!(ids.iter().all(|&id| id < hashes.len()));
                        let mut key = [0; 24];
                        for (slot, id) in key.chunks_exact_mut(8).zip(ids) {
                            slot.copy_from_slice(&hashes[id].to_le_bytes());
                        }
                        let hash = xxh3_64(&key);
                        if let Some(set) = suspects {
                            if set.contains(&hash) {
                                row(hash, ids.map(|j| &words[offsets[j]..offsets[j + 1]]));
                            }
                        } else {
                            row(hash, [&[]; 3]);
                        }
                        count += 1u64;
                    }
                }
            }
            ensure!(count == section.triples);
            total += count;
        }
        if (i + 1) % 10 == 0 {
            eprintln!("{} sections, {} triples", i + 1, total);
        }
    }
    Ok(total)
}

fn main() -> Result<()> {
    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("expected snapshot directory")?,
    );
    let pin = serde_json::from_slice(&fs::read(path.join("pin.json"))?)?;
    let mut reader = Reader::open(Box::new(Local(path)), &pin, Default::default())?;
    let mut bits = vec![0u64; 1 << 25];
    let mut suspects = HashSet::new();
    let rows = scan(&mut reader, None, |hash, _| {
        let step = (hash >> 32) as u32 | 1;
        let mut pos = hash as u32;
        let mut maybe = true;
        for _ in 0..9 {
            let slot = &mut bits[((pos >> 6) as usize) & ((1 << 25) - 1)];
            let mask = 1u64 << (pos & 63);
            maybe &= *slot & mask != 0;
            *slot |= mask;
            pos = pos.wrapping_add(step);
        }
        if maybe {
            suspects.insert(hash);
        }
    })?;
    drop(bits);
    eprintln!("{} candidate fingerprints", suspects.len());
    let mut repeats = 0u64;
    let mut seen = HashSet::new();
    let checked = scan(&mut reader, Some(&suspects), |_, triple| {
        if !seen.insert(triple.map(Vec::from)) {
            repeats += 1;
        }
    })?;
    ensure!(checked == rows);
    println!(
        "{}",
        serde_json::json!({"stored":rows,"repeated":repeats,"distinct":rows-repeats,"possible_repeat_hashes":suspects.len()})
    );
    Ok(())
}
