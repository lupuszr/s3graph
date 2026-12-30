//! Explicit maintenance with the same lease, conflict and receipt protocol
//! as other read-dependent transactions.
use super::{Commit, Database, Manifest, Transaction};
use anyhow::{Result, ensure};
use std::collections::BTreeMap;

/// Zero disables a pass. Each enabled threshold must be at least two.
#[derive(Debug, Copy, Clone, Default)]
pub struct Maintenance {
    /// Merge one graph's small segments when at least this many qualify.
    pub small_segments: u32,
    /// Repack the active catalog when it spans at least this many packs.
    pub catalog_packs: u32,
}
const SMALL: u64 = 64 * 1024;
const MAX_INPUTS: usize = 256;

impl Database {
    /// Rewrite just one graph's visible set, retaining all other segments and history.
    /// Pass an empty string for the default graph.
    pub fn compact_graph(&self, id: &str, graph: &str) -> Result<Commit> {
        let mut tx = self.begin(id)?;
        tx.record(b"compact-graph", graph.as_bytes());
        tx.append_only = false;
        if !tx.replay() {
            tx.expand()?;
            let target = if graph.is_empty() {
                None
            } else {
                Some(
                    tx.work
                        .graphs
                        .iter()
                        .position(|g| g == graph)
                        .ok_or(super::RequestError::UnknownGraph)? as u32,
                )
            };
            let mut selected = Manifest {
                graphs: tx.work.graphs.clone(),
                ..Default::default()
            };
            (selected.parts, tx.work.parts) = std::mem::take(&mut tx.work.parts)
                .into_iter()
                .partition(|p| p.segment.graph_id == target);
            if !selected.parts.is_empty() {
                tx.pending.physical_only = true;
                let batch = {
                    let mut reader = selected.reader(tx.lease.clone())?;
                    reader.set_cache_mib(2)?;
                    super::filter::compact(&reader, graph, crate::reader::CACHE)?
                };
                if let Some(rows) = batch {
                    tx.append([(graph, rows)])?;
                } else {
                    tx.copy_graph(&selected.reader(tx.lease.clone())?, graph)?;
                }
            }
        }
        tx.commit()
    }
    /// Return None without publishing when neither threshold is reached.
    pub fn maintain(&self, id: &str, options: Maintenance) -> Result<Option<Commit>> {
        let mut tx = self.begin(id)?;
        if tx.maintain(options)? {
            Ok(Some(tx.commit()?))
        } else {
            Ok(None)
        }
    }
}
impl Transaction {
    /// Stage maintenance in the current transaction. Returns true on a
    /// committed retry, so commit() can check the full intent digest.
    pub fn maintain(&mut self, options: Maintenance) -> Result<bool> {
        ensure!(!self.failed, "transaction is aborted");
        self.failed = true;
        ensure!(
            options.small_segments != 1
                && options.small_segments as usize <= MAX_INPUTS
                && options.catalog_packs != 1,
            "invalid maintenance thresholds"
        );
        let mut bytes = options.small_segments.to_le_bytes().to_vec();
        bytes.extend(options.catalog_packs.to_le_bytes());
        self.record(b"maintain", &bytes);
        self.append_only = false;
        let changed = if self.replay() {
            true
        } else {
            self.expand()?;
            let repack = self.state.repack_if_fragmented(options.catalog_packs);
            self.merge_small(options.small_segments as usize)? || repack
        };
        self.failed = false;
        Ok(changed)
    }

    fn merge_small(&mut self, minimum: usize) -> Result<bool> {
        if minimum == 0 {
            return Ok(false);
        }
        // Cap the selected input at 16 MiB of stored data per pass.
        let mut counts = BTreeMap::new();
        for p in &self.work.parts {
            if p.segment.bytes <= SMALL {
                *counts.entry(p.segment.graph_id).or_insert(0usize) += 1;
            }
        }
        let Some((graph, _)) = counts
            .into_iter()
            .filter(|(_, n)| *n >= minimum)
            .max_by_key(|(_, n)| *n)
        else {
            return Ok(false);
        };
        let mut selected = Manifest {
            graphs: self.work.graphs.clone(),
            buffered: self.work.buffered.clone(),
            ..Default::default()
        };
        let name = graph.map_or("", |i| selected.graphs[i as usize].as_str());
        let mut keep = Vec::new();
        for p in self.work.parts.drain(..) {
            if p.segment.graph_id == graph
                && p.segment.bytes <= SMALL
                && selected.parts.len() < MAX_INPUTS
            {
                selected.parts.push(p);
            } else {
                keep.push(p)
            }
        }
        self.work.parts = keep;
        let reader = selected.reader(self.lease.clone())?;
        self.pending.physical_only = true;
        self.copy_graph(&reader, name)?;
        self.pending.physical_only = false;
        Ok(true)
    }
}
