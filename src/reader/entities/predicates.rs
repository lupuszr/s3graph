//! Derived, snapshot-bound directed predicate inventories for an EntityIndex.
//! IDs are local to a posting. The only shared identifiers are dictionary IRIs.
use super::*;
use std::collections::{BTreeMap, HashMap};

const MAGIC: &[u8; 8] = b"S3PRD001";

impl EntityIndex {
    /// Scan only the pinned SPO/OSP leaves of the indexed vocabulary. Build
    /// in physical section order, decoding each local predicate name once.
    /// The directory describes physical rows. It never certifies visibility.
    pub fn prepare_predicates(
        &self,
        rd: &Reader,
        budget: usize,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Vec<u8>> {
        ensure!(
            fingerprint(rd) == self.snapshot,
            "predicate snapshot mismatch"
        );
        let slots: Vec<_> = (0..rd.catalog.segment_count())
            .flat_map(|i| rd.catalog.sections(i).map(move |s| (i, s)))
            .collect();
        let mut jobs = vec![Vec::new(); slots.len()];
        let mut lists = Vec::new();
        for entity in &self.keys {
            for (side, postings) in entity.lists.iter().enumerate() {
                for posting in postings {
                    jobs[posting.ordinal as usize].push((side, posting, lists.len()));
                    lists.push(Vec::new());
                }
            }
        }
        let mut used = 48 + lists.len() * 4;
        ensure!(used <= budget, "predicate index budget");
        let mut names = HashMap::<NamedNode, u32>::new();
        for (ord, mut group) in jobs.into_iter().enumerate() {
            if ord % 64 == 0 {
                progress(ord, slots.len())
            }
            if group.is_empty() {
                continue;
            }
            rd.check_cancelled()?;
            let (i, section) = slots[ord];
            let view = rd.section(i, section);
            let dict = view.dict()?;
            let mut decoded = BTreeMap::<u32, u32>::new();
            group.sort_unstable_by_key(|(_, p, _)| self.pages[p.first as usize].pin.0);
            for (side, posting, k) in group {
                let mut found = BTreeSet::new();
                let id = posting.id;
                for pages in self.pages[posting.first as usize..posting.end as usize].chunks(32) {
                    if pages.len() > 1 {
                        view.gather(
                            &pages.iter().map(|p| &p.pin).collect::<Vec<_>>(),
                            Kind::Index,
                        )?;
                    }
                    for page in pages {
                        let data = view.page(&page.pin, Kind::Index)?;
                        ensure!(
                            !data.is_empty()
                                && data.len().is_multiple_of(12)
                                && pack::row(&data) == page.first,
                            "invalid predicate page"
                        );
                        let (rows, _) = data.as_chunks::<12>();
                        let lo = rows.partition_point(|r| pack::row(r)[0] < id);
                        for raw in &rows[lo..] {
                            let row = pack::row(raw);
                            if row[0] != id {
                                break;
                            }
                            ensure!(
                                row.iter().all(|&v| (v as usize) < dict.n),
                                "invalid predicate row"
                            );
                            found.insert(row[1 + side]); // SPO or OSP
                        }
                    }
                }
                ensure!(!found.is_empty(), "empty posting in entity index");
                for local in found {
                    let global = if let Some(&v) = decoded.get(&local) {
                        v
                    } else {
                        let j = local as usize;
                        let bytes = view.dictionary_block(&dict, j)?;
                        let block = dict.block(j / TERMS, j % TERMS / dict.frame_terms, &bytes)?;
                        let word = block.word(j % dict.frame_terms)?;
                        let name = std::str::from_utf8(&word)?.parse::<NamedNode>()?;
                        let next = u32::try_from(names.len())?;
                        let v = *names.entry(name).or_insert_with_key(|n| {
                            used += 4 + n.as_str().len();
                            next
                        });
                        decoded.insert(local, v);
                        v
                    };
                    used += 8;
                    ensure!(used <= budget, "predicate index budget");
                    lists[k].push((global, local));
                }
                lists[k].sort_unstable();
            }
        }
        progress(slots.len(), slots.len());
        let mut out = Vec::with_capacity(used);
        out.extend(MAGIC);
        out.extend(Sha256::digest(self.prepared_bytes()?));
        out.extend(u32::try_from(names.len())?.to_le_bytes());
        let mut names = names.into_iter().collect::<Vec<_>>();
        names.sort_unstable_by_key(|(_, id)| *id);
        for (name, _) in names {
            out.extend(u32::try_from(name.as_str().len())?.to_le_bytes());
            out.extend(name.as_str().as_bytes());
        }
        out.extend(u32::try_from(lists.len())?.to_le_bytes());
        for list in lists {
            out.extend(u32::try_from(list.len())?.to_le_bytes());
            for (g, l) in list {
                out.extend(g.to_le_bytes());
                out.extend(l.to_le_bytes());
            }
        }
        ensure!(out.len() == used);
        Ok(out)
    }
}

/// The first pinned page of each posting indexes its list of (IRI, local ID)
/// pairs. No page or role in the source index is duplicated.
pub(super) struct Inventory {
    names: Vec<NamedNode>,
    ids: HashMap<String, u32>,
    offsets: Vec<u32>,
    data: Bytes,
    retained: usize,
}

fn number(input: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(input)?))
}

impl EntityIndex {
    /// Attach a separately pinned, immutable directory. A failed validation
    /// leaves the old directory intact. The borrowed pairs need no alignment.
    pub fn attach_predicates(&mut self, data: Bytes, pin: [u8; 32], budget: usize) -> Result<()> {
        ensure!(
            data.len() <= budget
                && data.len() <= u32::MAX as usize
                && <[u8; 32]>::from(Sha256::digest(&data)) == pin,
            "invalid predicate index digest or size"
        );
        let mut buf = data.as_ref();
        ensure!(
            &take::<8>(&mut buf)? == MAGIC,
            "unknown predicate index version"
        );
        ensure!(
            take::<32>(&mut buf)? == <[u8; 32]>::from(Sha256::digest(self.prepared_bytes()?)),
            "predicate routes mismatch"
        );
        let n = number(&mut buf)? as usize;
        let mut retained = data
            .len()
            .saturating_add(self.pages.len().saturating_mul(4))
            .saturating_add(
                n.saturating_mul(size_of::<NamedNode>() + 2 * size_of::<(String, u32)>()),
            );
        ensure!(
            n <= buf.len() / 4 && retained <= budget,
            "predicate memory budget"
        );
        let mut names = Vec::with_capacity(n);
        let mut ids = HashMap::with_capacity(n);
        for i in 0..n {
            let size = number(&mut buf)? as usize;
            let (word, rest) = buf.split_at_checked(size).context("truncated predicate")?;
            buf = rest;
            retained = retained.saturating_add(size.saturating_mul(2) + 2);
            ensure!(retained <= budget, "predicate vocabulary budget");
            let name = NamedNode::new(std::str::from_utf8(word)?)?;
            ensure!(
                ids.insert(name.to_string(), i as u32).is_none(),
                "duplicate predicate"
            );
            names.push(name);
        }
        ensure!(
            number(&mut buf)? as usize == self.postings(),
            "invalid predicate posting count"
        );
        let mut offsets = vec![0; self.pages.len()];
        for p in self.keys.iter().flat_map(|e| e.lists.iter().flatten()) {
            offsets[p.first as usize] = (data.len() - buf.len()) as u32;
            let count = number(&mut buf)? as usize;
            ensure!(
                count > 0 && count <= n && count <= buf.len() / 8,
                "invalid predicate list length"
            );
            let mut prev = None;
            for _ in 0..count {
                let id = number(&mut buf)?;
                ensure!(
                    (id as usize) < n && prev.is_none_or(|v| v < id),
                    "invalid predicate order"
                );
                prev = Some(id);
                number(&mut buf)?;
            }
        }
        ensure!(buf.is_empty(), "trailing predicate data");
        self.inventory = Some(Inventory {
            names,
            ids,
            offsets,
            data,
            retained,
        });
        Ok(())
    }

    pub(crate) fn predicate_for(&self, p: &Posting, term: &str) -> Option<Option<u32>> {
        let inventory = self.inventory.as_ref()?;
        Some(inventory.ids.get(term).and_then(|id| {
            let pairs = inventory.pairs(p);
            pairs
                .binary_search_by_key(id, |pair| u32::from_le_bytes(pair[..4].try_into().unwrap()))
                .ok()
                .map(|i| u32::from_le_bytes(pairs[i][4..].try_into().unwrap()))
        }))
    }

    /// A masked posting can contain a deleted last occurrence. Reuse the
    /// original visibility-aware scan in that case, including partial budgets.
    pub(crate) fn inventory(
        &self,
        rd: &Reader,
        graph: u32,
        name: &str,
        sides: &[bool],
        mut emit: impl FnMut(bool, NamedNode) -> Result<()>,
    ) -> Result<bool> {
        let Some(index) = &self.inventory else {
            return Ok(false);
        };
        for &side in sides {
            let Some(list) = self.list(name, 2 * side as usize) else {
                return Ok(false);
            };
            if list.iter().any(|p| {
                rd.catalog.segment_graph(p.segment as usize) == Some(graph)
                    && rd.deleted.get(p.segment as usize, p.start).is_some()
            }) {
                return Ok(false);
            }
        }
        for &side in sides {
            for p in self.list(name, 2 * side as usize).unwrap() {
                if rd.catalog.segment_graph(p.segment as usize) != Some(graph) {
                    continue;
                }
                rd.check_cancelled()?;
                for pair in index.pairs(p) {
                    let id = u32::from_le_bytes(pair[..4].try_into().unwrap());
                    emit(side, index.names[id as usize].clone())?;
                }
            }
        }
        Ok(true)
    }
}
impl Inventory {
    pub(super) fn retained(&self) -> usize {
        self.retained
    }
    fn pairs(&self, p: &Posting) -> &[[u8; 8]] {
        let start = self.offsets[p.first as usize] as usize;
        let raw = &self.data[start..];
        let n = u32::from_le_bytes(raw[..4].try_into().unwrap()) as usize;
        raw[4..4 + n * 8].as_chunks::<8>().0
    }
}
