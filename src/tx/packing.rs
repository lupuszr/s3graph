//! Physical RDF objects shared by independent segments. A tree leaf records
//! its own bounds so selective readers never need to visit its neighbours.
use super::{Commit, Database, Transaction, backend::DATA, manifest::Blob};
use crate::{catalog::Layout, compact, format::Placement, reader::SMALL};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;

pub const DEFAULT_OBJECT_BYTES: u32 = 8 << 20;
const MAX_PACK_TARGET: u32 = 16 << 20;
/// Physical bound for immutable RDF extents, including streamed inserts.
/// This is independent of the target size for background repacking.
pub(super) const MAX_OBJECT_BYTES: u32 = 1 << 30;

#[derive(Debug, Clone, Copy)]
pub(super) struct Extent {
    pub offset: u32,
    pub total: u32,
}
impl Extent {
    pub fn validate(self, bytes: u64) -> Result<()> {
        ensure!(
            self.total <= MAX_OBJECT_BYTES
                && self.offset < self.total
                && bytes > 0
                && bytes < u64::from(self.total)
                && bytes <= u64::from(self.total - self.offset),
            "invalid packed segment bounds"
        );
        Ok(())
    }
}

/// Build dense, reader-local object IDs. Dropped or filtered segments leave
/// holes in an object. Referencing a gap as a visible segment is forbidden.
pub(super) fn directory<'a>(
    rows: impl Iterator<Item = (&'a [u8], &'a [u8], u64, Option<Extent>)>,
) -> Result<(Layout, Vec<usize>)> {
    let mut by_key = HashMap::new();
    let mut layout = Layout::default();
    let mut first = Vec::new();
    for (i, (key, digest, len, extent)) in rows.enumerate() {
        let (offset, total) = if let Some(e) = extent {
            e.validate(len)?;
            (u64::from(e.offset), u64::from(e.total))
        } else {
            (0, len)
        };
        let (id, hash, end) = by_key.entry(key).or_insert_with(|| {
            let id = first.len();
            first.push(i);
            layout.sizes.push(total);
            (id, digest, 0)
        });
        ensure!(
            *hash == digest && layout.sizes[*id] == total && *end <= offset,
            "inconsistent or overlapping RDF object references"
        );
        *end = offset + len;
        layout.placements.push(Placement {
            object_id: (*id).try_into()?,
            offset,
        });
    }
    Ok((layout, first))
}

impl Database {
    /// Pack loose RDF segments without decoding them. Already packed objects
    /// and oversized segments are left alone. None means no publication.
    pub fn pack(&self, id: &str, object_bytes: u32) -> Result<Option<Commit>> {
        let mut tx = self.begin(id)?;
        if tx.pack(object_bytes)? {
            Ok(Some(tx.commit()?))
        } else {
            Ok(None)
        }
    }
}
impl Transaction {
    /// Stage physical packing in this transaction, preserving segment IDs,
    /// local dictionaries, graph names and deletion masks.
    pub fn pack(&mut self, object_bytes: u32) -> Result<bool> {
        ensure!(!self.failed, "transaction is aborted");
        self.failed = true;
        ensure!(
            (1..=MAX_PACK_TARGET).contains(&object_bytes),
            "RDF object target outside 1..=16 MiB"
        );
        self.record(b"pack-rdf-v1", &object_bytes.to_le_bytes());
        self.append_only = false;
        let changed = if self.replay() {
            true
        } else {
            self.expand()?;
            self.pack_loose(object_bytes.into())?
        };
        self.failed = false;
        Ok(changed)
    }
    fn pack_loose(&mut self, target: u64) -> Result<bool> {
        let db = &self.lease.backend;
        let mut changed = false;
        // Keep whole-section prefetch candidates together. Large segments
        // are read by page and would otherwise interrupt adjacent ranges.
        for small in [true, false] {
            let indices: Vec<_> = self
                .work
                .parts
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    p.extent.is_none()
                        && (p.segment.bytes <= SMALL) == small
                        && p.segment.bytes <= target
                })
                .map(|(i, p)| (i, p.segment.bytes))
                .collect();
            for (group, size) in compact::groups(&indices, target) {
                if group.len() < 2 {
                    continue;
                }
                let mut data = Vec::with_capacity(size.try_into()?);
                for &(i, len) in group {
                    let part = &self.work.parts[i];
                    ensure!(len == part.blob.bytes, "bad loose segment size");
                    let src = if let Some(pending) = self.work.buffered.get(&part.blob.name) {
                        pending.clone()
                    } else {
                        part.blob
                            .load(db, len.try_into()?)
                            .context("verifying RDF packing input")?
                    };
                    data.extend_from_slice(&src);
                }
                ensure!(data.len() as u64 == size);
                let blob = Blob::write(db, DATA, data.into())?;
                let mut offset = 0;
                for &(i, len) in group {
                    let part = &mut self.work.parts[i];
                    part.extent = Some(Extent {
                        offset,
                        total: size.try_into()?,
                    });
                    part.blob = blob.clone();
                    part.dirty = true;
                    part.staged = true;
                    offset += u32::try_from(len)?;
                }
                changed = true;
            }
        }
        Ok(changed)
    }
}
