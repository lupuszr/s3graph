//! Opt-in exact filtering for repeated INSERT DATA batches. The cache is a
//! hint only: every use is checked against the transaction's own snapshot.
use super::{Commit, Database, Transaction, batch::Batch, dedup, insert};
use crate::{
    format::{Row, TERMS},
    pack,
    reader::{Kind, Reader},
};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};

type Key = [u8; 32];

/// Reuse across calls for one hot graph. The cache retains interned RDF
/// terms, dense SPO IDs and the identities of the sections they came from.
/// No transaction, lease or unverified membership survives a failed scan.
pub struct InsertFilter {
    budget: usize,
    index: Index,
}

#[derive(Default)]
struct Index {
    sources: HashMap<Key, Vec<Row>>,
    source_bytes: usize,
    terms: Terms,
    rows: HashSet<Row>,
}

#[derive(Default)]
struct Terms {
    ids: HashMap<Box<[u8]>, u32>,
    bytes: usize,
}
impl Terms {
    fn charge(&self) -> usize {
        self.bytes + self.ids.capacity() * 48
    }
    fn intern(&mut self, term: &[u8], budget: usize) -> Option<u32> {
        if let Some(&id) = self.ids.get(term) {
            return Some(id);
        }
        let id = u32::try_from(self.ids.len()).ok()?;
        self.bytes += term.len();
        self.ids.insert(term.into(), id);
        (self.charge() <= budget).then_some(id)
    }
}

impl InsertFilter {
    /// Approximate retained heap budget, excluding the transient reader,
    /// input batch and allocator overhead. Zero selects segment-only dedup.
    pub fn new(bytes: usize) -> Self {
        Self {
            budget: bytes,
            index: Index::default(),
        }
    }

    /// Submit one update with the same request ID and conflict semantics
    /// as [Database::update]. Retry a conflict with the same ID and text.
    pub fn update(&mut self, db: &Database, id: &str, text: &str) -> Result<Commit> {
        let mut tx = db.begin(id)?;
        self.apply(&mut tx, text)?;
        tx.commit()
    }

    /// Filter a standalone INSERT DATA, including multiple named graphs.
    /// General updates still use the standard evaluator. Return the number
    /// of candidate rows already visible, not the number of unique triples.
    pub fn apply(&mut self, tx: &mut Transaction, text: &str) -> Result<usize> {
        ensure!(!tx.failed, "transaction is aborted");
        if tx.replay() || self.budget == 0 {
            tx.apply(text)?;
            return Ok(0);
        }
        tx.failed = true;
        tx.record(b"update", text.as_bytes());
        let removed = if let Some(batches) = insert::parse(text)? {
            self.append(tx, batches)?
        } else {
            tx.general_update(text)?;
            0
        };
        tx.failed = false;
        Ok(removed)
    }

    /// Filter a whole N-Quads document with document-local blank labels.
    pub fn insert_nquads(&mut self, tx: &mut Transaction, bytes: &[u8]) -> Result<usize> {
        if self.budget == 0 {
            return tx.nquads(bytes, None);
        }
        tx.nquads(bytes, Some(self))
    }

    pub(super) fn append<T: AsRef<str> + std::hash::Hash + Ord>(
        &mut self,
        tx: &mut Transaction,
        mut batches: std::collections::BTreeMap<String, Batch<T>>,
    ) -> Result<usize> {
        if batches.is_empty() {
            return Ok(0);
        }
        let mut rd = tx.state.insert_reader(
            tx.lease.clone(),
            &mut tx.work,
            batches.keys().cloned().collect(),
        )?;
        // The scan holds its current compressed range directly. Retaining
        // all decoded frames would duplicate the membership dictionary.
        rd.set_cache_mib(2)?;
        let mut skipped = 0;
        let mut covered = true;
        let mut staged = None;
        // Only keep the last graph hot. A transaction may still target any
        // number of graphs, with their independent local dictionaries.
        for (name, batch) in &mut batches {
            let mut index = std::mem::take(&mut self.index);
            staged = None;
            if !index.refresh(&rd, name, self.budget)? {
                covered = false;
                continue;
            }
            let before = batch.len();
            let free = self.budget.saturating_sub(index.overhead());
            let Some(rows) = batch.filter(|term| index.terms.intern(term, free), &index.rows)
            else {
                covered = false;
                continue;
            };
            skipped += before - batch.len();
            if !rows.is_empty() {
                staged = Some((name.clone(), rows));
            }
            self.index = index;
        }
        drop(rd);
        // Do not rebase a membership decision over a concurrent DELETE.
        // An incomplete index falls back to ordinary segment deduplication.
        let first = tx.work.parts.len();
        if covered {
            tx.append_only = false;
        }
        tx.append(batches)?;
        // Even a fallback may have expanded the private manifest. Those
        // original parts must never enter the blind-append rebase path.
        tx.append_only = false;
        if let Some((name, rows)) = staged {
            for p in &tx.work.parts[first..] {
                let g = p
                    .segment
                    .graph_id
                    .map_or("", |i| &tx.work.graphs[i as usize]);
                if name == g {
                    let key = dedup::visible_identity(
                        g,
                        p.segment.bytes,
                        (&p.segment.sections[0]).into(),
                        None,
                    );
                    // An abort or a lost CAS is safe: refresh discards any
                    // staged section absent from the next caller's snapshot.
                    self.index.remember(key, rows);
                    if self.index.charge() > self.budget {
                        self.index = Index::default()
                    }
                    break;
                }
            }
        }
        Ok(skipped)
    }
}

impl Index {
    fn refresh(&mut self, rd: &Reader, name: &str, budget: usize) -> Result<bool> {
        let mut active = HashMap::new();
        for i in 0..rd.catalog.segment_count() {
            if rd
                .catalog
                .segment_graph(i)
                .map_or("", |g| rd.catalog.graph_name(g as usize))
                != name
            {
                continue;
            }
            let sec = rd.catalog.sections(i).next().context("empty segment")?;
            let mask = rd.deleted.get(i, sec.start);
            let key = dedup::visible_identity(name, rd.catalog.segment_bytes(i), sec, mask);
            active.insert(key, i);
        }
        let old = self.sources.len();
        self.sources.retain(|key, _| active.contains_key(key));
        if self.sources.is_empty() {
            *self = Self::default();
        } else if old != self.sources.len() {
            // Rebuild the union from retained IDs. Only a changed mask's
            // own section needs to be fetched again. The same row can still
            // be live in a second section.
            self.rows.clear();
            self.source_bytes = 0;
            for rows in self.sources.values() {
                self.source_bytes += rows.capacity() * size_of::<Row>();
                self.rows.extend(rows);
            }
        }
        for (key, i) in active {
            if !self.sources.contains_key(&key) && !self.include(rd, i, Some(key), budget)? {
                return Ok(false);
            }
        }
        Ok(self.charge() <= budget)
    }

    fn overhead(&self) -> usize {
        self.source_bytes + self.rows.capacity() * 20 + self.sources.capacity() * 80
    }
    fn charge(&self) -> usize {
        self.terms.charge() + self.overhead()
    }
    fn remember(&mut self, key: Key, rows: Vec<Row>) {
        self.rows.extend(&rows);
        self.source_bytes += rows.capacity() * size_of::<Row>();
        self.sources.insert(key, rows);
    }
    fn include(&mut self, rd: &Reader, i: usize, key: Option<Key>, budget: usize) -> Result<bool> {
        let sec = rd.catalog.sections(i).next().context("empty segment")?;
        let mask = rd.deleted.get(i, sec.start);
        let view = rd.scan_section(i, sec)?;
        let dict = view.dict()?;
        ensure!(
            dict.n as u64 <= sec.triples * 3,
            "invalid dictionary cardinality"
        );
        if dict.n > budget / size_of::<u32>() || self.charge() > budget {
            return Ok(false);
        }
        let free = budget.saturating_sub(self.overhead());
        let mut remap = Vec::with_capacity(dict.n);
        for first in (0..dict.n).step_by(dict.frame_terms) {
            let data = view.dictionary_block(&dict, first)?;
            let page = dict.block(first / TERMS, first % TERMS / dict.frame_terms, &data)?;
            for j in 0..page.count {
                let Some(id) = self.terms.intern(&page.word(j)?, free) else {
                    return Ok(false);
                };
                remap.push(id);
            }
        }
        let mut visible = Vec::new();
        let mut scanned = 0;
        for leaf in view.leaves(0, [0; 3], [u32::MAX; 3])? {
            let bytes = view.page(&leaf.pin, Kind::Index)?;
            let (rows, tail) = bytes.as_chunks::<12>();
            ensure!(
                tail.is_empty() && !rows.is_empty() && pack::row(&rows[0]) == leaf.first,
                "invalid SPO page"
            );
            scanned += rows.len() as u64;
            for raw in rows {
                let mut row = pack::row(raw);
                if mask.is_some_and(|m| m.contains(&row)) {
                    continue;
                }
                for id in &mut row {
                    *id = *remap.get(*id as usize).context("invalid SPO ID")?;
                }
                visible.push(row);
                if self.charge() + visible.capacity() * size_of::<Row>() > budget {
                    return Ok(false);
                }
            }
        }
        ensure!(scanned == sec.triples, "invalid SPO cardinality");
        if let Some(key) = key {
            self.remember(key, visible);
        } else {
            self.rows.extend(visible)
        }
        Ok(self.charge() <= budget)
    }
}

/// One-shot union of a manifest restricted to a single graph. No need to
/// keep per-source rows after merging. The caller can fall back to streaming.
pub(super) fn compact(rd: &Reader, graph: &str, budget: usize) -> Result<Option<Batch<String>>> {
    let mut index = Index::default();
    let mut seen = HashSet::new();
    for i in 0..rd.catalog.segment_count() {
        let sec = rd.catalog.sections(i).next().context("empty segment")?;
        let key = dedup::visible_identity(
            graph,
            rd.catalog.segment_bytes(i),
            sec,
            rd.deleted.get(i, sec.start),
        );
        if seen.insert(key) && !index.include(rd, i, None, budget)? {
            return Ok(None);
        }
    }
    Ok(Some(Batch::from_visible(index.terms.ids, index.rows)?))
}
