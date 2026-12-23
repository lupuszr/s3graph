use super::real::REAL;
use anyhow::{Result, ensure};
use s3graph::{
    dict,
    format::*,
    inspect, prepare,
    reader::{Kind, Reader},
    store::Local,
};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn check(rd: &mut Reader, i: usize, src: &Path, variant: &str) -> Result<()> {
    let section = rd.catalog.segments[i].sections[0].clone();
    let mut hashes = vec![];
    for (j, order) in prepare::ORDERS.iter().enumerate() {
        rd.replay();
        let leaves = rd.section(i, &section).leaves(j, [0; 3], [u32::MAX; 3])?;
        let mut h = Sha256::new();
        let mut n = 0;
        for batch in leaves.chunks(1024) {
            // Independent verification batches, separate from query budgets.
            rd.replay();
            let v = rd.section(i, &section);
            for e in batch {
                let b = v.page(&e.pin, Kind::Index)?;
                ensure!(s3graph::pack::row(&b) == e.first);
                h.update(&b);
                n += b.len() / 12;
            }
        }
        let sha = hex::encode(h.finalize());
        ensure!(
            sha == prepare::digest(&src.join(order))? && n as u64 == section.triples,
            "{order} mismatch"
        );
        hashes.push(sha);
    }
    rd.replay();
    let d = rd.section(i, &section).dict()?;
    let mut h = Sha256::new();
    for start in (0..d.n).step_by(d.frame_terms) {
        let page = start / TERMS;
        if start.is_multiple_of(512 * TERMS) {
            rd.replay()
        }
        let v = rd.section(i, &section);
        let b = v.dictionary_block(&d, start)?;
        let pg = d.block(page, start % TERMS / d.frame_terms, &b)?;
        for j in 0..pg.count {
            let t = pg.word(j)?;
            h.update(&t);
            h.update(b"\n");
            if j + 1 == pg.count {
                ensure!(v.lookup(&d, &t)? == Some((start + j) as u32))
            }
        }
    }
    let sha = hex::encode(h.finalize());
    ensure!(sha == prepare::digest(&src.join("terms"))?);
    println!(
        "{}",
        serde_json::json!({"variant":variant,"graph":rd.section(i,&section).graph(),"terms_sha256":sha,"index_sha256":hashes,"terms":d.n,"triples":section.triples,"peak_bytes":crate::rss(),"verified":true})
    );
    ensure!(crate::rss() <= 256 << 20);
    Ok(())
}
pub fn verify(dir: &Path, prepared: &Path, pins: Option<&Path>) -> Result<()> {
    if let Some(pins) = pins {
        for variant in [
            "raw",
            "prefix",
            "front",
            "prefix-front",
            "zstd",
            "prefix-zstd",
            "front-zstd",
            "prefix-front-zstd",
        ] {
            let mut rd =
                inspect::original(&dir.join(format!("schema-{variant}.bin")), pins, variant)?;
            check(&mut rd, 0, &prepared.join("schema"), variant)?;
        }
    } else {
        let pin = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
        let mut rd = Reader::open(Box::new(Local(dir.to_owned())), &pin, Default::default())?;
        for (i, (name, _, _)) in REAL.iter().enumerate() {
            check(
                &mut rd,
                i,
                &prepared.join(name),
                dir.file_name().unwrap().to_str().unwrap(),
            )?
        }
    }
    Ok(())
}
pub fn small(prepared: &Path) -> Result<()> {
    for (name, _, iri) in REAL {
        let dir = prepared.join(name);
        let st: prepare::Stats = serde_json::from_slice(&fs::read(dir.join("stats.json"))?)?;
        let mut terms = prepare::terms(&dir)?;
        let mut at = 0;
        for sample in 0..16 {
            let start = sample * (st.terms as usize - 512) / 15;
            for t in terms.by_ref().take(start - at) {
                t?;
            }
            let block = terms.by_ref().take(512).collect::<Result<Vec<_>, _>>()?;
            ensure!(block.len() == 512);
            at = start + 512;
            for n in [16, 64, 512] {
                let words = &block[..n];
                for mode in 0..8 {
                    let mut names = dict::Names::default();
                    if mode & PREFIX != 0 {
                        for (i, t) in words.iter().enumerate() {
                            names.add(t.as_bytes(), i)
                        }
                    }
                    let table = names.table();
                    let plain = dict::encode(words, mode, &table)?;
                    let payload = if mode & ZSTD != 0 {
                        zstd::bulk::compress(&plain, 3)?
                    } else {
                        plain.clone()
                    };
                    let mut root = dict::header(mode, n as u32, iri, &table)?;
                    let prefix_bytes = root.len() - 16 - iri.len();
                    put_cell(&mut root, words[0].as_bytes())?;
                    Pin::new(0, &payload, plain.len())?.write(&mut root)?;
                    let d = dict::Dict::parse(&root, iri, 0, payload.len() as u64)?;
                    let pg = d.page(0, &plain)?;
                    for (i, t) in words.iter().enumerate() {
                        ensure!(pg.word(i)?.as_ref() == t.as_bytes())
                    }
                    let mut aligned = payload.clone();
                    aligned.resize(payload.len().next_multiple_of(8), 0);
                    aligned.extend(&root);
                    let slot_waste: usize =
                        words.iter().map(|v| 64usize.saturating_sub(v.len())).sum();
                    // Simulate a u16-aligned length field and four-byte restart
                    // boundaries separately, before compression.
                    let mut rest = &plain[4 * n.div_ceil(RESTART)..];
                    let mut field = 0;
                    let mut restart = 0;
                    for i in 0..n {
                        if i % RESTART == 0 {
                            restart += (4 - (plain.len() - rest.len() + field + restart) % 4) % 4
                        } else if mode & FRONT != 0 {
                            take::<1>(&mut rest)?;
                        }
                        field += (plain.len() - rest.len() + field + restart) % 2;
                        cell(&mut rest)?;
                    }
                    ensure!(rest.is_empty());
                    println!(
                        "{}",
                        serde_json::json!({"name":name,"sample":sample,"terms":n,"mode":mode,"bytes":payload.len()+root.len(),"root":root.len(),"prefix_bytes":prefix_bytes,"decoded":plain.len(),"aligned_bytes":aligned.len(),"virtual_slot_waste":slot_waste,"over64":words.iter().filter(|t|t.len()>64).count(),"virtual_field_pad":field,"virtual_restart_pad":restart,"virtual_last_slots":512-n})
                    );
                }
            }
        }
    }
    Ok(())
}
