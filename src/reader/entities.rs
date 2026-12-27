//! Exact, snapshot-bound routing for a bounded vocabulary of named entities.
//! Only directory entries and local IDs survive the build. RDF lives in the store.
use super::*;
use oxrdf::NamedNode;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, sync::Arc};

struct Entity {
    key: Box<str>,
    lists: [Vec<Posting>; 2],
}
pub(crate) struct Posting {
    pub segment: u32,
    pub section: u32,
    pub ordinal: u32,
    pub id: u32,
    start: u64,
    first: u32,
    end: u32,
}

pub struct EntityIndex {
    snapshot: [u8; 32],
    keys: Vec<Entity>,
    pages: Vec<Entry>,
    inventory: Option<predicates::Inventory>,
}

fn fingerprint(rd: &Reader) -> [u8; 32] {
    let mut h = Sha256::new();
    for i in 0..rd.catalog.segment_count() {
        for s in rd.catalog.sections(i) {
            h.update((i as u64).to_le_bytes());
            h.update(s.start.to_le_bytes());
            h.update(s.triples.to_le_bytes());
            for p in [s.root(), s.index(0), s.index(1), s.index(2)] {
                h.update(p.0.to_le_bytes());
                h.update(p.1.to_le_bytes());
                h.update(p.2.to_le_bytes());
                h.update(p.3);
            }
        }
    }
    h.finalize().into()
}

impl EntityIndex {
    /// Build against a verified mirror or the reader itself. Select hot IRIs
    /// explicitly. Unknown IRIs retain normal routing, including Bloom filters.
    /// The budget covers retained arrays and keys, excluding reader and scratch.
    pub fn build(
        rd: &Reader,
        names: impl IntoIterator<Item = NamedNode>,
        budget: usize,
    ) -> Result<Self> {
        let mut words = BTreeSet::new();
        let mut used = 0usize;
        for n in names {
            let key = n.to_string().into_boxed_str();
            let len = key.len() + size_of::<Entity>();
            if words.insert(key) {
                used = used.saturating_add(len);
                ensure!(used <= budget, "entity index budget exceeded");
            }
        }
        let mut keys: Vec<_> = words
            .into_iter()
            .map(|key| Entity {
                key,
                lists: Default::default(),
            })
            .collect();
        let mut pages = vec![];
        // The IBF can eliminate sections before any dictionary read. Work in
        // section order so nearby candidates reuse dictionary and index roots.
        let mut slots = vec![];
        for i in 0..rd.catalog.segment_count() {
            for (j, s) in rd.catalog.sections(i).enumerate() {
                slots.push((i, j, s));
            }
        }
        let mut routes = vec![Vec::new(); slots.len()];
        if let Some(bank) = &rd.interleaved {
            for (k, e) in keys.iter().enumerate() {
                rd.check_cancelled()?;
                for role in [0, 2] {
                    let mut pat = [None, None, None];
                    pat[role] = Some(e.key.to_string());
                    for (_, _, ord) in bank.candidates(&pat).context("missing role filter")? {
                        routes[ord].push((k, role));
                    }
                }
            }
        }
        for (ord, (i, j, s)) in slots.into_iter().enumerate() {
            rd.check_cancelled()?;
            let view = rd.section(i, s);
            let mut last = None;
            let key_count = keys.len();
            let mut add = |k: usize, role: usize| -> Result<()> {
                let entity = &mut keys[k];
                let id = if let Some((prev, id)) = last
                    && prev == k
                {
                    id
                } else {
                    let dict = view.dict()?;
                    let id = view.lookup(&dict, entity.key.as_bytes())?;
                    last = Some((k, id));
                    id
                };
                let Some(id) = id else { return Ok(()) };
                let mut leaves = view.leaves(role, [id, 0, 0], [id, u32::MAX, u32::MAX])?;
                // The predecessor can end before the requested ID. Verify the
                // boundary leaf to distinguish a real occurrence from a miss.
                if let Some(first) = leaves.first()
                    && first.first[0] < id
                {
                    let b = view.page(&first.pin, Kind::Index)?;
                    ensure!(
                        b.len() >= 12 && b.len() % 12 == 0 && pack::row(&b) == first.first,
                        "bad entity leaf"
                    );
                    if !b.chunks_exact(12).any(|r| pack::row(r)[0] == id) {
                        leaves.remove(0);
                    }
                }
                if leaves.is_empty() {
                    return Ok(());
                }
                used =
                    used.saturating_add(size_of::<Posting>() + leaves.len() * size_of::<Entry>());
                ensure!(used <= budget, "entity index budget exceeded");
                let first = pages.len().try_into()?;
                pages.append(&mut leaves);
                entity.lists[role / 2].push(Posting {
                    segment: i.try_into()?,
                    section: j.try_into()?,
                    ordinal: ord.try_into()?,
                    id,
                    start: s.start,
                    first,
                    end: pages.len().try_into()?,
                });
                Ok(())
            };
            if rd.interleaved.is_some() {
                for (k, role) in std::mem::take(&mut routes[ord]) {
                    add(k, role)?;
                }
            } else {
                for k in 0..key_count {
                    add(k, 0)?;
                    add(k, 2)?;
                }
            }
        }
        for e in &mut keys {
            for list in &mut e.lists {
                list.shrink_to_fit()
            }
        }
        pages.shrink_to_fit();
        let index = Self {
            snapshot: fingerprint(rd),
            keys,
            pages,
            inventory: None,
        };
        ensure!(index.bytes() <= budget, "entity index budget exceeded");
        Ok(index)
    }
    pub fn bytes(&self) -> usize {
        self.inventory
            .as_ref()
            .map_or(0, predicates::Inventory::retained)
            + self.keys.capacity() * size_of::<Entity>()
            + self.pages.capacity() * size_of::<Entry>()
            + self
                .keys
                .iter()
                .map(|e| {
                    e.key.len()
                        + e.lists
                            .iter()
                            .map(|l| l.capacity() * size_of::<Posting>())
                            .sum::<usize>()
                })
                .sum::<usize>()
    }
    pub fn postings(&self) -> usize {
        self.keys.iter().flat_map(|e| &e.lists).map(Vec::len).sum()
    }
    fn list(&self, term: &str, role: usize) -> Option<&[Posting]> {
        let i = self
            .keys
            .binary_search_by(|e| e.key.as_ref().cmp(term))
            .ok()?;
        Some(&self.keys[i].lists[role / 2])
    }
    pub(crate) fn candidates(&self, pat: &[Option<String>; 3]) -> Option<&[Posting]> {
        [0, 2]
            .into_iter()
            .filter_map(|j| self.list(pat[j].as_deref()?, j))
            .min_by_key(|l| l.len())
    }
    pub(crate) fn lookup(
        &self,
        term: &str,
        role: usize,
        i: usize,
        start: u64,
    ) -> Option<(u32, &[Entry])> {
        let list = self.list(term, role)?;
        let pos = list
            .binary_search_by_key(&(i, start), |p| (p.segment as usize, p.start))
            .ok()?;
        let p = &list[pos];
        Some((p.id, &self.pages[p.first as usize..p.end as usize]))
    }
}
impl Reader {
    pub fn set_entity_index(&mut self, index: Option<Arc<EntityIndex>>) -> Result<()> {
        if let Some(idx) = &index {
            ensure!(
                idx.snapshot == fingerprint(self),
                "entity index does not match snapshot"
            );
        }
        self.entity_index = index;
        Ok(())
    }
}

mod prepared;

mod predicates;
