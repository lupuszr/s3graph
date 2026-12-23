//! Offline concatenation. A segment is immutable, including its local offsets.
use crate::{
    format::{MAX_CATALOG_BYTES, PACKED_CATALOG, Placement, object},
    writer::{Anchor, load_catalog, save_catalog},
};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

#[derive(Debug, Serialize)]
pub struct Summary {
    pub segments: usize,
    pub objects: usize,
    pub objects_bytes: u64,
    pub catalog_bytes: u64,
    pub added_padding_bytes: u64,
}

/// Pack whole segments in catalog order. Segments larger than the target
/// occupy an object of their own. The source is never modified.
pub fn compact(source: &Path, out: &Path, target: u64) -> Result<Summary> {
    ensure!(target > 0, "object target must be positive");
    let pin: Anchor = serde_json::from_reader(File::open(source.join("pin.json"))?.take(4096))?;
    ensure!(pin.bytes <= MAX_CATALOG_BYTES as u64, "catalog too large");
    let mut bytes = Vec::new();
    File::open(source.join("catalog.z"))?
        .take(pin.bytes + 1)
        .read_to_end(&mut bytes)?;
    let mut catalog = load_catalog(&bytes, &pin)?;
    drop(bytes);
    fs::create_dir(out)?;
    let mut input = None;
    let mut output = None;
    let mut sizes = Vec::<u64>::new();
    let mut total = 0u64;
    for i in 0..catalog.segments.len() {
        let len = catalog.segments[i].bytes;
        let src = catalog.range(i, 0, len)?;
        if src.start == 0 {
            let file = File::open(source.join(object(src.id)))?;
            ensure!(file.metadata()?.len() == src.total, "source size changed");
            input = Some(file);
        }
        if sizes.last().is_none_or(|n| len > target.saturating_sub(*n)) {
            output = Some(File::create_new(out.join(object(sizes.len())))?);
            sizes.push(0);
        }
        let obj = sizes.len() - 1;
        let placement = Placement {
            object_id: obj.try_into()?,
            offset: sizes[obj],
        };
        // Source coverage was checked when loading the catalog. Both file
        // cursors advance monotonically, even when re-packing a v2 object.
        let mut segment = input.as_mut().unwrap().take(len);
        let copied = io::copy(&mut segment, output.as_mut().unwrap())?;
        ensure!(copied == len, "short source segment");
        sizes[obj] += len;
        total = total
            .checked_add(len)
            .ok_or_else(|| anyhow::anyhow!("snapshot size overflow"))?;
        catalog.segments[i].placement = Some(placement);
    }
    drop(output);
    catalog.format = PACKED_CATALOG.into();
    catalog.objects = sizes;
    let catalog_bytes = save_catalog(out, &catalog)?;
    Ok(Summary {
        segments: catalog.segments.len(),
        objects: catalog.objects.len(),
        objects_bytes: total,
        catalog_bytes,
        added_padding_bytes: 0,
    })
}
