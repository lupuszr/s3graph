//! Check routing in both old graph catalogs and all rows in the supplied
//! two-section S64 example against independently rebuilt adaptive pages.
use anyhow::{Context, Result, ensure};
use s3graph::{
    format::*,
    pack,
    reader::{Kind, Reader},
    store::Local,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};

#[derive(Deserialize)]
struct OldCatalog {
    format: String,
    graphs: Vec<String>,
    segments: Vec<OldSegment>,
}
#[derive(Deserialize)]
struct OldSegment {
    graph_id: u32,
    length: usize,
    root: Value,
    class_root: Value,
    full: String,
    p: String,
    lo: String,
    hi: String,
    objects: Vec<String>,
    count: u64,
    classes_triples: u64,
}

fn span<'a>(b: &'a [u8], pin: &Value) -> Result<&'a [u8]> {
    let values = pin.as_array().context("invalid descriptor")?;
    let [.., offset, size, sha] = values.as_slice() else {
        anyhow::bail!("short descriptor")
    };
    let off = usize::try_from(offset.as_u64().context("offset")?)?;
    let n = usize::try_from(size.as_u64().context("size")?)?;
    let data = b
        .get(off..)
        .and_then(|s| s.get(..n))
        .context("invalid S64 span")?;
    ensure!(sha == &hex::encode(Sha256::digest(data)));
    Ok(data)
}
fn pages(b: &[u8], groups: &Value) -> Result<Vec<u8>> {
    let mut data = vec![];
    for dir in groups.as_array().context("directories")? {
        for leaf in serde_json::from_slice::<Vec<Value>>(span(b, dir)?)? {
            data.extend(span(b, &leaf)?)
        }
    }
    Ok(data)
}
pub fn compare(old: &Path, new: &Path) -> Result<()> {
    for (n, digest) in [
        (
            1000,
            "67aa108eccb47be3650252c4e6ac7f310b45dec05a57c303cbec0dbdbbb44f06",
        ),
        (
            10000,
            "035c0106803705565d01ac8699fa39ed977540b371641f1bbc5d490ded7834bb",
        ),
    ] {
        let raw = fs::read(old.join(format!("minio/catalog-{n}.z")))?;
        ensure!(hex::encode(Sha256::digest(&raw)) == digest);
        let catalog: OldCatalog =
            serde_json::from_reader(flate2::read::ZlibDecoder::new(&raw[..]).take(32 << 20))?;
        let dir = new.join(format!("n{n}"));
        let pin = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
        let rd = Reader::open(Box::new(Local(dir)), &pin, Default::default())?;
        ensure!(
            catalog.format == CATALOG
                && catalog.graphs == rd.catalog.graphs
                && catalog.segments.len() == n
                && rd.catalog.segments.len() == n
        );
        for (a, b) in catalog.segments.iter().zip(&rd.catalog.segments) {
            let first = &b.sections[0];
            ensure!(
                Some(a.graph_id) == b.graph_id
                    && a.count == first.triples
                    && a.classes_triples == b.sections[1].triples
            );
            ensure!(
                first.predicates == [format!("<{}>", a.p)]
                    && first.subjects == Some([format!("<{}>", a.lo), format!("<{}>", a.hi)])
            );
            ensure!(
                first.objects
                    == a.objects
                        .iter()
                        .map(|o| format!("<{o}>"))
                        .collect::<Vec<_>>()
            );
        }
        println!("{}", json!({"routing_matches":n,"catalog_sha256":digest}));
        if n != 10000 {
            continue;
        }
        let old_bytes = fs::read(old.join("00078.bin"))?;
        let entry = &catalog.segments[78];
        ensure!(hex::encode(Sha256::digest(&old_bytes)) == entry.full);
        let (a, b) = old_bytes
            .split_at_checked(entry.length)
            .context("section split")?;
        for (j, (raw, root)) in [(a, &entry.root), (b, &entry.class_root)]
            .into_iter()
            .enumerate()
        {
            let meta: Value = serde_json::from_slice(span(raw, root)?)?;
            ensure!(meta["format"] == "rfc226-poc-1");
            let terms = pages(raw, &meta["termsIndex"])?;
            let sec = &rd.catalog.segments[78].sections[j];
            let v = rd.section(78, sec);
            let d = v.dict()?;
            ensure!(terms.len() == 64 * d.n && meta["terms"] == d.n);
            let mut pad = 0;
            for start in (0..d.n).step_by(d.frame_terms) {
                let data = v.dictionary_block(&d, start)?;
                let block = d.block(start / TERMS, start % TERMS / d.frame_terms, &data)?;
                for i in 0..block.count {
                    let slot = &terms[64 * (start + i)..][..64];
                    let len = slot.iter().position(|b| *b == 0).unwrap_or(64);
                    ensure!(slot[len..].iter().all(|&x| x == 0));
                    ensure!(
                        block.word(i)?.as_ref()
                            == format!("<{}>", std::str::from_utf8(&slot[..len])?).as_bytes()
                    );
                    pad += 64 - len;
                }
            }
            for (order, key) in ["spo", "pos", "osp"].into_iter().enumerate() {
                let original = pages(raw, &meta[key])?;
                let mut checked = vec![];
                for leaf in v.leaves(order, [0; 3], [u32::MAX; 3])? {
                    let page = v.page(&leaf.pin, Kind::Index)?;
                    ensure!(pack::row(&page) == leaf.first);
                    checked.extend_from_slice(&page)
                }
                ensure!(checked == original);
            }
            println!(
                "{}",
                json!({"section":j,"terms":d.n,"triples":sec.triples,"old_bytes":raw.len(),"new_bytes":sec.root.end()?-sec.start,"slot_bytes":terms.len(),"actual_zero_padding":pad,"all_orders_match":true})
            );
        }
    }
    Ok(())
}
