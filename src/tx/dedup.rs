//! A segment is independently encoded even in a multi-graph pack. Its
//! dictionary and three index roots transitively authenticate the RDF pages.
//! Compare their SHA-256 pins, so moving a segment between packs is harmless.
use super::{backend::Backend, history::State, manifest::Manifest, selective::Selection, wire};
use crate::catalog::SectionRef;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};

pub(super) fn identity(graph: &str, bytes: u64, section: SectionRef<'_>) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes.to_le_bytes());
    h.update(section.triples.to_le_bytes());
    for p in [
        section.root(),
        section.index(0),
        section.index(1),
        section.index(2),
    ] {
        h.update(p.0.to_le_bytes());
        h.update(p.1.to_le_bytes());
        h.update(p.2.to_le_bytes());
        h.update(p.3);
    }
    h.update(graph.as_bytes());
    h.finalize().into()
}

/// Include canonical SPO deletion masks in a cached visibility proof.
pub(super) fn visible_identity(
    name: &str,
    bytes: u64,
    section: SectionRef<'_>,
    mask: Option<wire::Mask<'_>>,
) -> [u8; 32] {
    use wire::Mask;
    let mut h = Sha256::new();
    h.update(identity(name, bytes, section));
    match mask {
        None => (),
        Some(Mask::Binary(rows)) => h.update(rows.as_flattened()),
        Some(Mask::Owned(rows)) => {
            for row in rows {
                for n in row {
                    h.update(n.to_le_bytes());
                }
            }
        }
    }
    h.finalize().into()
}

impl State {
    pub(super) fn existing(
        &mut self,
        db: &Backend,
        work: &Manifest,
        names: BTreeSet<String>,
    ) -> Result<HashSet<[u8; 32]>> {
        let mut keys = HashSet::new();
        if names.is_empty() {
            return Ok(keys);
        }
        for p in &work.parts {
            let graph = p
                .segment
                .graph_id
                .map_or("", |i| work.graphs[i as usize].as_str());
            if p.deleted.is_empty()
                && names.contains(graph)
                && let [section] = p.segment.sections.as_slice()
            {
                keys.insert(identity(graph, p.segment.bytes, section.into()));
            }
        }
        // A blind append has only its staged parts in memory. Use the graph
        // summaries to avoid loading unrelated catalog leaves or any RDF.
        let filter = Selection::graphs(&names);
        self.visit_existing(db, filter.as_ref(), |b| {
            let (record, c, _) = super::history::parse_part(b)?;
            let graph = c.segment_graph(0).map_or("", |i| c.graph_name(i as usize));
            if names.contains(graph) && wire::mask(&record).is_empty() {
                keys.insert(identity(
                    graph,
                    c.segment_bytes(0),
                    c.sections(0).next().unwrap(),
                ));
            }
            Ok(())
        })?;
        Ok(keys)
    }
}
