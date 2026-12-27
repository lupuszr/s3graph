//! Batch a bounded set of one-hop, named-graph probes by physical section.
//! The exact row path (including masks) is the same as a normal quad scan.
use super::*;
use crate::reader::Kind;
use std::collections::BTreeMap;

pub(crate) type Probe = (Term, bool); // pivot, inverse
pub(crate) type NeighborBatch = HashMap<Probe, Vec<Rc<(Term, Term)>>>;
const MAX_ROUTES: usize = 128 * 1024;
const MAX_PAYLOAD: usize = 8 << 20;

impl Reader {
    pub(crate) fn batch_neighbors(
        &self,
        graph: &str,
        probes: Vec<Probe>,
        limit: usize,
    ) -> Result<Option<NeighborBatch>> {
        if !(2..=64).contains(&probes.len()) {
            return Ok(None);
        }
        let Some(g) = self.graph_id(graph) else {
            return Ok(None);
        };
        let scope = GraphScope::One(Some(g));
        let mut groups = BTreeMap::new();
        let mut patterns = vec![];
        let mut routes = 0;
        for (k, (pivot, inverse)) in probes.iter().enumerate() {
            let mut pat = [None, None, None];
            pat[if *inverse { 2 } else { 0 }] = Some(pivot.to_string());
            self.visit_candidates(&pat, scope, None, |i, ordinal, s, _| {
                if routes < MAX_ROUTES {
                    groups
                        .entry(ordinal)
                        .or_insert_with(|| (i, s, vec![]))
                        .2
                        .push(k);
                }
                routes += 1;
                Ok(())
            })?;
            if routes > MAX_ROUTES {
                return Ok(None);
            }
            patterns.push(pat);
        }
        self.record(|m| {
            m.expansion_batches += 1;
            m.calls += probes.len() as u64;
        });
        let mut answers = vec![Vec::new(); probes.len()];
        let mut seen = vec![HashSet::new(); probes.len()];
        let mut bytes = 0;
        for (i, s, mut keys) in groups.into_values() {
            keys.retain(|&k| answers[k].len() < limit);
            if keys.is_empty() {
                continue;
            }
            self.check_cancelled()?;
            if keys.len() > 1 {
                self.prefetch_batch(&[(i, s)])?;
                let view = self.section(i, s);
                let d = view.dict()?;
                let pages: BTreeSet<_> = keys
                    .iter()
                    .flat_map(|&k| {
                        patterns[k].iter().enumerate().filter_map(move |(j, t)| {
                            let term = t.as_ref()?;
                            if j != 1
                                && self
                                    .entity_index
                                    .as_ref()
                                    .and_then(|idx| idx.lookup(term, j, i, s.start))
                                    .is_some()
                            {
                                return None;
                            }
                            Some(term)
                        })
                    })
                    .filter_map(|term| d.candidate(term.as_bytes()))
                    .collect();
                if pages.len() > 1 {
                    let pins: Vec<_> = pages.into_iter().map(|j| &d.pages[j]).collect();
                    view.gather(&pins, Kind::dictionary(&d))?;
                }
            }
            for k in keys {
                let pat = &patterns[k];
                let rows = Gen::new(|co| async move {
                    let section = (vec![(i, s)], vec![None]);
                    if let Err(e) = self
                        .scan_candidates(pat, None, scope, false, section, &co)
                        .await
                    {
                        co.yield_(Err(io::Error::other(e))).await;
                    }
                });
                for row in rows {
                    let q = row?;
                    let value = if probes[k].1 { q.subject } else { q.object };
                    let pair = Rc::new((q.predicate, value));
                    if seen[k].insert(pair.clone()) {
                        bytes += seen::payload(&pair.0) + seen::payload(&pair.1);
                        // Revert to the scalar streaming path, never a partial answer.
                        if bytes > MAX_PAYLOAD {
                            return Ok(None);
                        }
                        answers[k].push(pair);
                        if answers[k].len() == limit {
                            break;
                        }
                    }
                }
            }
        }
        Ok(Some(probes.into_iter().zip(answers).collect()))
    }
}

impl Reader {
    /// Project only the visible predicate column. Never materialize neighbor
    /// terms or compare dictionary-local IDs across different sections.
    pub(crate) fn adjacent_predicates(
        &self,
        graph: &str,
        node: &NamedNode,
        sides: &[bool],
        mut emit: impl FnMut(bool, NamedNode) -> Result<()>,
    ) -> Result<()> {
        let Some(g) = self.graph_id(graph) else {
            return Ok(());
        };
        let scope = GraphScope::One(Some(g));
        let name = node.to_string();
        if let Some(index) = &self.entity_index
            && index.inventory(self, g, &name, sides, &mut emit)?
        {
            self.record(|m| {
                m.calls += sides.len() as u64;
                m.relation_inventories += sides.len() as u64;
            });
            return Ok(());
        }
        let mut scan = |i: usize, s: crate::catalog::SectionRef<'_>, roles: u8| {
            self.check_cancelled()?;
            let view = self.section(i, s);
            let dict = view.dict()?;
            // Both permutations of a section share one dictionary and node ID.
            let mut local_id = None;
            for &inverse in sides {
                let slot = if inverse { 2 } else { 0 };
                if roles & (1 << slot) == 0 {
                    continue;
                }
                let mut routed = [None; 3];
                let id = if let Some((id, pages)) = self
                    .entity_index
                    .as_ref()
                    .and_then(|idx| idx.lookup(&name, slot, i, s.start))
                {
                    ensure!((id as usize) < dict.n, "entity ID outside dictionary");
                    self.record(|m| m.entity_id_hits += 1);
                    routed[slot] = Some(pages);
                    id
                } else if let Some(id) = local_id {
                    id
                } else if let Some(id) = view.lookup(&dict, name.as_bytes())? {
                    id
                } else {
                    return Ok(());
                };
                local_id = Some(id);
                let mut ids = [None; 3];
                ids[slot] = Some(id);
                let range = index::IndexRange::new(ids);
                let deleted = self.deleted.get(i, s.start);
                let mut observed = HashSet::new();
                for page in range.routed_pages(&view, &dict, None, routed)? {
                    self.check_cancelled()?;
                    let (data, _) = page?;
                    for row in range.rows(&data) {
                        if deleted.is_some_and(|m| m.contains(&row)) || !observed.insert(row[1]) {
                            continue;
                        }
                        let k = row[1] as usize;
                        let bytes = view.dictionary_block(&dict, k)?;
                        let block = dict.block(k / TERMS, k % TERMS / dict.frame_terms, &bytes)?;
                        let word = block.word(k % dict.frame_terms)?;
                        self.record(|m| m.prefix_lookups += dict.lookups.replace(0));
                        let Term::NamedNode(p) = std::str::from_utf8(&word)?.parse::<Term>()?
                        else {
                            anyhow::bail!("invalid predicate in adjacency index")
                        };
                        emit(inverse, p)?;
                    }
                }
            }
            Ok(())
        };
        self.record(|m| m.calls += sides.len() as u64);
        // Preserve streaming for a single direction and bound scratch for a
        // large catalog. Batched inventories never materialize neighbor values.
        let batch = sides.len() == 2 && self.catalog.segment_count() <= MAX_ROUTES;
        let mut groups = BTreeMap::new();
        for &inverse in sides {
            let slot = if inverse { 2 } else { 0 };
            let mut pat = [None, None, None];
            pat[slot] = Some(name.clone());
            self.visit_candidates(&pat, scope, None, |i, ordinal, s, _| {
                if !batch || (groups.len() >= MAX_ROUTES && !groups.contains_key(&ordinal)) {
                    return scan(i, s, 1 << slot);
                }
                groups.entry(ordinal).or_insert((i, s, 0u8)).2 |= 1 << slot;
                Ok(())
            })?;
        }
        if !groups.is_empty() {
            self.record(|m| m.expansion_batches += 1);
            for (i, s, roles) in groups.into_values() {
                scan(i, s, roles)?;
            }
        }
        Ok(())
    }
}
