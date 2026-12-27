//! Offline concatenation. A segment is immutable, including its local offsets.
use crate::{
    catalog::CatalogView,
    format::{MAX_CATALOG_BYTES, PACKED_CATALOG, Placement, object},
    writer::{Anchor, save_catalog},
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

/// Greedy whole-segment packing in input order, without alignment gaps.
pub(crate) fn groups(
    mut items: &[(usize, u64)],
    target: u64,
) -> impl Iterator<Item = (&[(usize, u64)], u64)> {
    std::iter::from_fn(move || {
        let (_, mut size) = *items.first()?;
        let mut n = 1;
        while let Some(&(_, len)) = items.get(n) {
            if len > target.saturating_sub(size) {
                break;
            }
            size += len;
            n += 1;
        }
        let (group, rest) = items.split_at(n);
        items = rest;
        Some((group, size))
    })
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
    let mut catalog = CatalogView::open(bytes.into(), &pin)?.into_owned();
    fs::create_dir(out)?;
    let mut input = None;

    let mut sizes = Vec::<u64>::new();
    let mut total = 0u64;
    let items: Vec<_> = catalog
        .segments
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.bytes))
        .collect();
    for (group, size) in groups(&items, target) {
        let obj = sizes.len();
        let mut output = File::create_new(out.join(object(obj)))?;
        sizes.push(0);
        for &(i, len) in group {
            let src = catalog.range(i, 0, len)?;
            if src.start == 0 {
                let file = File::open(source.join(object(src.id)))?;
                ensure!(file.metadata()?.len() == src.total, "source size changed");
                input = Some(file);
            }
            let placement = Placement {
                object_id: obj.try_into()?,
                offset: sizes[obj],
            };
            // Source coverage was checked when loading the catalog. Both file
            // cursors advance monotonically, even when re-packing a v2 object.
            let mut segment = input.as_mut().unwrap().take(len);
            let copied = io::copy(&mut segment, &mut output)?;
            ensure!(copied == len, "short source segment");
            sizes[obj] += len;
            total = total
                .checked_add(len)
                .ok_or_else(|| anyhow::anyhow!("snapshot size overflow"))?;
            catalog.segments[i].placement = Some(placement);
        }
        ensure!(sizes[obj] == size);
    }
    catalog.format = PACKED_CATALOG.into();
    catalog.objects = sizes;
    if !catalog.ibf.is_empty() {
        // Packing changes physical placement but preserves logical order and roots.
        let name = crate::reader::persistent::OBJECT;
        fs::copy(source.join(name), out.join(name))?;
    }
    let catalog_bytes = save_catalog(out, &catalog)?;
    Ok(Summary {
        segments: catalog.segments.len(),
        objects: catalog.objects.len(),
        objects_bytes: total,
        catalog_bytes,
        added_padding_bytes: 0,
    })
}
