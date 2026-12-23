//! Compare pinned legacy, raw and single-frame encodings on identical RDF.
use anyhow::{Result, ensure};
use bytes::Bytes;
use flate2::{Compression, write::ZlibEncoder};
use s3graph::{
    catalog::{self, CatalogView},
    format::Catalog,
    query::Answer,
    reader::Reader,
    store::{Local, Store},
    writer::{self, Anchor},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, hint::black_box, io::Write, path::PathBuf, time::Instant};

struct Fixture {
    local: Local,
    metadata: Bytes,
}
impl Store for Fixture {
    fn get(&self, key: &str, offset: u64, len: usize, total: u64) -> Result<Bytes> {
        if key == "catalog.z" {
            ensure!(offset == 0 && len == self.metadata.len() && total == len as u64);
            Ok(self.metadata.clone())
        } else {
            self.local.get(key, offset, len, total)
        }
    }
}
// Independently count every field, including variable directory offsets.
// Subtraction from the actual raw byte count must leave zero alignment gaps.
fn field_bytes(c: &Catalog) -> usize {
    let mut n =
        12 + 4 + c.graphs.iter().map(|s| 4 + s.len()).sum::<usize>() + 4 + c.objects.len() * 8 + 4;
    for segment in &c.segments {
        n += 4 + 12 + usize::from(segment.placement.is_some()) * 12 + 4;
        for section in &segment.sections {
            n += 4 + 8 + 8 + 4 * 44 + 1;
            if let Some([low, high]) = &section.subjects {
                n += 8 + low.len() + high.len();
            }
            for list in [&section.predicates, &section.objects] {
                if !list.is_empty() {
                    n += 4 + list.iter().map(|s| 4 + s.len()).sum::<usize>();
                }
            }
        }
    }
    if let Some(index) = &c.predicate_index {
        n += 8;
        for (key, ids) in &index.entries {
            n += 8 + key.len() + 4 * ids.len();
        }
        if let Some(filter) = &index.rare {
            n += 4 + filter.bytes();
        }
        for (key, stats) in &index.frequencies {
            n += 8 + key.len() + 36 * stats.len();
        }
    }
    n
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    if args.is_empty() {
        return Ok(());
    }
    let dir = PathBuf::from(&args[0]);
    let query = args.get(1).map(fs::read_to_string).transpose()?;
    let anchor = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
    let c = writer::load_catalog(&fs::read(dir.join("catalog.z"))?, &anchor)?;
    let json = serde_json::to_vec(&c)?;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&json)?;
    let mut reference = None;
    let default = catalog::encode(&c)?;
    let fields = field_bytes(&c);
    for (name, data) in [
        ("json-zlib", enc.finish()?),
        ("binary", catalog::encode_raw(&c)?),
        ("binary-zstd", catalog::encode_zstd(&c)?),
    ] {
        let data = Bytes::from(data);
        let pin = Anchor {
            bytes: data.len() as u64,
            sha256: hex::encode(Sha256::digest(&data)),
        };
        let view = CatalogView::open(data.clone(), &pin)?;
        let selected = default.as_slice() == data.as_ref();
        let direct =
            view.graph_count() > 0 && data.as_ptr_range().contains(&view.graph_name(0).as_ptr());
        ensure!(
            direct == (name == "binary" && view.graph_count() > 0),
            "unexpected graph backing"
        );
        let padding = view.decoded_len().map(|n| n as i64 - fields as i64);
        ensure!(padding.is_none_or(|p| p == 0), "unexpected catalog padding");
        let decoded = view.decoded_len().unwrap_or(json.len());
        ensure!(
            serde_json::to_vec(&view.into_owned())? == json,
            "catalog round-trip mismatch"
        );
        let mut samples = Vec::new();
        for _ in 0..11 {
            let start = Instant::now();
            let cat = CatalogView::open(data.clone(), &pin)?;
            black_box(&cat);
            samples.push(start.elapsed().as_nanos() as u64);
        }
        let rd = Reader::open(
            Box::new(Fixture {
                local: Local(dir.clone()),
                metadata: data.clone(),
            }),
            &pin,
            Default::default(),
        )?;
        let mut answer = None;
        let mut digest = None;
        if let Some(q) = &query {
            let mut a = rd.query(q)?;
            if let Answer::Select { rows, .. } = &mut a {
                rows.sort();
                answer = Some(rows.len());
            }
            digest = Some(hex::encode(Sha256::digest(serde_json::to_vec(&a)?)));
            if let Some(first) = &reference {
                ensure!(first == &a, "different SPARQL answers");
            } else {
                reference = Some(a);
            }
        }
        ensure!(
            rd.catalog.is_materialized() == (name == "json-zlib"),
            "unexpected materialization"
        );
        println!(
            "{}",
            json!({"fixture":args[0],"format":name,"bytes":data.len(),"decoded":decoded,"segments":c.segments.len(),
        "sections":c.segments.iter().map(|s|s.sections.len()).sum::<usize>(),"source_backed_graph":direct,
        "owned":rd.catalog.is_materialized(),"select_rows":answer,"open_ns":samples,
        "padding_bytes":padding,"writer_default":selected,"answer_sha256":digest})
        );
    }
    Ok(())
}
