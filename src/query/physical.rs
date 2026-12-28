//! A bound right-hand quad is an existence check. A verified prefix in
//! POS or SPO can answer many of these checks without exporting its rows.
use super::{GraphScope, Reader, Term, index::IndexRange};
use crate::{
    catalog::SectionRef,
    dict::Dict,
    format::{FANOUT, ROWS, TERMS},
    planner::cost::IoCost,
    reader::{Kind, View},
    spareval::BoundJoin,
};
use anyhow::{Result, ensure};
use sparopt::algebra::{GraphPattern as G, GroundTermPattern as T, NamedNodePattern as Name};

mod estimate;
use estimate::Candidate;

struct Keys {
    // Sorted RDF spellings are comparable across sections. Local IDs are not.
    words: Vec<String>,
    positions: Vec<usize>,
    matched: Vec<bool>,
    left: usize,
}

impl Keys {
    fn new(input: &[&Term]) -> Self {
        let mut order: Vec<_> = input
            .iter()
            .enumerate()
            .map(|(i, t)| (t.to_string(), i))
            .collect();
        order.sort_unstable();
        let mut positions = vec![0; input.len()];
        let mut words = Vec::with_capacity(input.len());
        for (word, i) in order {
            if words.last() != Some(&word) {
                words.push(word);
            }
            positions[i] = words.len() - 1;
        }
        let left = words.len();
        Self {
            words,
            positions,
            matched: vec![false; left],
            left,
        }
    }

    fn result(self) -> BoundJoin {
        BoundJoin::Filter(
            self.positions
                .into_iter()
                .map(|i| self.matched[i])
                .collect(),
        )
    }

    fn in_bounds(&self, role: usize, section: SectionRef<'_>) -> std::ops::Range<usize> {
        if role == 0
            && let Some([lo, hi]) = section.subject_bounds()
        {
            let start = self.words.partition_point(|w| w.as_str() < lo);
            return start..self.words.partition_point(|w| w.as_str() <= hi);
        }
        0..self.words.len()
    }

    fn possible(&self, d: &Dict, block: usize) -> std::ops::Range<usize> {
        let index = |b| {
            d.keys.get(b).map_or(self.words.len(), |sep: &Vec<u8>| {
                self.words
                    .partition_point(|w| w.as_bytes() < sep.as_slice())
            })
        };
        index(block)..index(block + 1)
    }

    /// A sparse separator only locates a block. Always compare a complete
    /// lexical RDF value before marking a key, even for a single candidate.
    fn match_block(
        &mut self,
        view: &View<'_>,
        d: &Dict,
        ids: &[usize],
        keys: std::ops::Range<usize>,
    ) -> Result<()> {
        if ids.len() > keys.len().saturating_mul(4) {
            for k in keys {
                if !self.matched[k]
                    && let Some(id) = view.lookup(d, self.words[k].as_bytes())?
                    && ids.binary_search(&(id as usize)).is_ok()
                {
                    self.matched[k] = true;
                    self.left -= 1;
                }
            }
        } else {
            for frame in ids.chunk_by(|a, b| a / d.frame_terms == b / d.frame_terms) {
                let first = frame[0];
                let bytes = view.dictionary_block(d, first)?;
                let page = d.block(first / TERMS, first % TERMS / d.frame_terms, &bytes)?;
                for &id in frame {
                    let word = page.word(id % d.frame_terms)?;
                    if let Ok(pos) = self.words[keys.clone()]
                        .binary_search_by(|w| w.as_bytes().cmp(word.as_ref()))
                    {
                        let k = keys.start + pos;
                        if !self.matched[k] {
                            self.matched[k] = true;
                            self.left -= 1;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl Reader {
    pub(super) fn physical_join(&self, op: &G, role: usize, input: &[&Term]) -> Result<BoundJoin> {
        if !self.can_price_join() {
            return Ok(BoundJoin::Hash);
        }
        let G::QuadPattern {
            subject,
            predicate: Name::NamedNode(p),
            object,
            graph_name: None,
        } = op
        else {
            return Ok(BoundJoin::Hash);
        };
        let fixed = match (role, subject, object) {
            (0, T::Variable(_), v) | (2, v, T::Variable(_)) if !matches!(v, T::Variable(_)) => {
                v.to_string()
            }
            _ => return Ok(BoundJoin::Hash),
        };
        let graph = if self.policy.union {
            GraphScope::All
        } else {
            GraphScope::One(None)
        };
        let mut pattern = [None, Some(p.to_string()), None];
        pattern[2 - role] = Some(fixed);
        let mut keys = Keys::new(input);
        self.record(|m| m.io_keys += keys.left as u64);
        let mut sections = vec![];
        // Pay for the fixed-endpoint IBF probe once. Retain its real
        // graph, predicate and subject-bound intersection for both plans.
        self.visit_candidates(&pattern, graph, None, |i, ordinal, s, predicate| {
            let range = keys.in_bounds(role, s);
            if !range.is_empty() {
                sections.push(Candidate {
                    i,
                    ordinal,
                    section: s,
                    predicate,
                    range,
                    hot_hits: 0,
                });
            }
            Ok(())
        })?;
        if sections.is_empty() {
            self.record(|m| m.calls += 1);
            return Ok(keys.result());
        }
        let Some(price) = estimate::price(self, &pattern, role, &keys, &mut sections)? else {
            return Ok(BoundJoin::Hash);
        };
        if price.prefer_probes(self) {
            price.record(self, true, false);
            return Ok(BoundJoin::Probe);
        }
        let mut pending = Some(price);
        let mut cold = sections
            .iter()
            .filter(|c| !self.has_small(c.i, c.section))
            .count();
        self.record(|m| m.calls += 1);
        for Candidate {
            i,
            section,
            predicate,
            range: possible,
            ..
        } in sections
        {
            if keys.left == 0 {
                break;
            }
            self.check_cancelled()?;
            let resident = pending.is_some() && self.has_small(i, section);
            cold = cold.saturating_sub(usize::from(!resident));
            let view = self.section(i, section);
            let d = view.dict()?;
            let mut ids = [None, predicate, None];
            if let Some(id) = predicate {
                ensure!(
                    (id as usize) < d.n,
                    "catalog predicate ID outside dictionary"
                );
            } else {
                let Some(id) = view.lookup(&d, pattern[1].as_ref().unwrap().as_bytes())? else {
                    continue;
                };
                ids[1] = Some(id);
            }
            let Some(id) = view.lookup(&d, pattern[2 - role].as_ref().unwrap().as_bytes())? else {
                continue;
            };
            ids[2 - role] = Some(id);
            let deleted = self.deleted.get(i, section.start);
            let range = IndexRange::new(ids);
            let pages = range.pages(&view, &d, None)?;
            if let Some(mut price) = pending.take() {
                // The fixed prefix's authenticated directory is now available.
                // No leaf has been consumed and no binding has been emitted.
                let leaves = pages.size_hint().0;
                if leaves > 2 && !resident {
                    let blocks = d.pages.len().max(1) as u64;
                    let page = section.root().0.saturating_sub(section.index(2).end()?) / blocks;
                    price.widen(leaves, blocks.min(possible.len() as u64), cold + 1, page);
                    if price.prefer_probes(self) {
                        price.record(self, true, true);
                        return Ok(BoundJoin::Probe);
                    }
                }
                price.record(self, false, false);
            }
            for page in pages {
                let (data, _) = page?;
                let local: Vec<_> = range
                    .rows(&data)
                    .filter(|r| !deleted.is_some_and(|m| m.contains(r)))
                    .map(|r| r[role] as usize)
                    .collect();
                let mut selected = vec![];
                let mut cold = IoCost::default();
                let mut skipped = 0;
                for group in local.chunk_by(|a, b| a / TERMS == b / TERMS) {
                    let block = group[0] / TERMS;
                    let possible = keys.possible(&d, block);
                    if keys.matched[possible.clone()].iter().all(|v| *v) {
                        skipped += 1;
                        continue;
                    }
                    let pin = &d.pages[block];
                    if self.cold_pin(i, pin) {
                        cold.add(pin.1.into());
                    }
                    selected.push((pin, group, possible));
                }
                self.record(|m| {
                    m.io_skipped_pages += skipped;
                    m.io_dictionary_pages += selected.len() as u64;
                });
                // Use the same range grouping and pin checks as the normal
                // evaluator. Avoid speculative gaps near the byte limit.
                let (_, bytes) = self.remaining_io();
                if cold.reads > 1
                    && cold
                        .bytes
                        .saturating_add((cold.reads - 1).saturating_mul(self.policy.max_gap_bytes))
                        <= bytes
                {
                    view.gather(
                        &selected.iter().map(|x| x.0).collect::<Vec<_>>(),
                        Kind::dictionary(&d),
                    )?;
                }
                for (_, group, possible) in selected {
                    keys.match_block(&view, &d, group, possible)?;
                }
                if keys.left == 0 {
                    break;
                }
            }
        }
        if let Some(price) = pending {
            price.record(self, false, false);
        }
        Ok(keys.result())
    }
}
