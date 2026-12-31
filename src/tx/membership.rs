//! Exact graph membership at commit boundaries. A leaf key is the canonical
//! subject, predicate and object separated by spaces. Subjects and predicates
//! cannot contain spaces, and the literal (if any) is always last.
mod run;
use super::{
    Commit, Database,
    backend::Backend,
    tree::{Builder, Cache, Changes, Kind, Page, REF},
};
use crate::{
    format::{Row, TERMS, take},
    pack,
    reader::Reader,
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use redb::{ReadableDatabase, ReadableTable, TableDefinition};
use run::{Merge, Run};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
};

const MEMORY: usize = 32 << 20;
const SCRATCH: TableDefinition<(u64, &[u8]), u64> = TableDefinition::new("activity");
const DEFAULT: &[u8] = &[0]; // Not a legal graph IRI. Also marks an indexed empty database.

fn graph_key(name: &str) -> &[u8] {
    if name.is_empty() {
        DEFAULT
    } else {
        name.as_bytes()
    }
}

#[derive(Default)]
struct Edit {
    id: u64,
    reset: bool,
    sparse_masks: bool,
    keys: BTreeMap<Bytes, u64>,
    runs: Vec<Run>,
}

/// Last operation wins, with INSERT ordered after DELETE within the same
/// operation, even across WHERE flushes. Retain the intent for a CAS rebase.
#[derive(Default)]
pub(super) struct Pending {
    pub baseline: bool,
    pub physical_only: bool,
    hashes: std::collections::hash_map::RandomState,
    operation: u64,
    next: u64,
    bytes: usize,
    edits: BTreeMap<String, Edit>,
    scratch: Option<redb::Database>,
}
fn key([s, p, o]: [&[u8]; 3]) -> Bytes {
    let mut key = Vec::with_capacity(s.len() + p.len() + o.len() + 2);
    key.extend_from_slice(s);
    key.push(b' ');
    key.extend_from_slice(p);
    key.push(b' ');
    key.extend_from_slice(o);
    key.into()
}

impl Pending {
    pub(super) fn take_graph(&mut self, name: &str) -> Option<Self> {
        if self.scratch.is_some() {
            return None;
        }
        let mut result = Self::default();
        if let Some(edit) = self.edits.remove(name) {
            result.edits.insert(name.to_owned(), edit);
        }
        Some(result)
    }
    pub fn begin_operation(&mut self) {
        self.operation += 2;
    }

    fn edit(&mut self, graph: &str) -> &mut Edit {
        if !self.edits.contains_key(graph) {
            self.next += 1;
            self.edits.insert(
                graph.to_owned(),
                Edit {
                    id: self.next,
                    ..Default::default()
                },
            );
        }
        self.edits.get_mut(graph).unwrap()
    }

    pub fn clear(&mut self, graph: &str) {
        // A new ID makes all earlier spilled operations on this graph invisible.
        if let Some(edit) = self.edits.remove(graph) {
            self.bytes -= edit.runs.iter().map(Run::bytes).sum::<usize>();
            self.bytes -= edit.keys.keys().map(|k| k.len() + 96).sum::<usize>();
        }
        self.edit(graph).reset = true;
    }

    pub fn section<T: AsRef<str>>(
        &mut self,
        graph: &str,
        terms: &[T],
        mut rows: Vec<Row>,
        insert: bool,
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let stamp = self.operation | u64::from(insert);
        match Run::build(stamp, terms, &mut rows, MEMORY - self.bytes)? {
            Some(run) => {
                self.bytes += run.bytes();
                self.edit(graph).runs.push(run);
                if self.bytes >= MEMORY || self.edits[graph].runs.len() >= 128 {
                    self.spill()?;
                }
            }
            None => {
                // The transaction may exceed the in-memory target. Keep the
                // overflow path sorted and bounded even for a single giant batch.
                let id = self.edit(graph).id;
                self.spill_with(rows.into_iter().map(|row| {
                    (
                        id,
                        key(row.map(|i| terms[i as usize].as_ref().as_bytes())),
                        stamp,
                    )
                }))?;
            }
        }
        Ok(())
    }

    pub(super) fn masked_section(
        &mut self,
        graph: &str,
        terms: &[String],
        rows: Vec<Row>,
    ) -> Result<()> {
        if !rows.is_empty() {
            self.edit(graph).sparse_masks = true;
            self.section(graph, terms, rows, false)?;
        }
        Ok(())
    }

    fn baseline_key(&mut self, graph: &str, key: Bytes) -> Result<()> {
        let len = key.len() + 96;
        if self.edit(graph).keys.insert(key, 1).is_none() {
            self.bytes += len;
        }
        if self.bytes >= MEMORY {
            self.spill()?;
        }
        Ok(())
    }

    fn spill(&mut self) -> Result<()> {
        self.spill_with(std::iter::empty())
    }

    fn spill_with(&mut self, extra: impl Iterator<Item = (u64, Bytes, u64)>) -> Result<()> {
        if self.scratch.is_none() {
            self.scratch = Some(
                redb::Database::builder()
                    .set_cache_size(8 << 20)
                    .create_file(tempfile::tempfile()?)?,
            );
        }
        let mut txn = self.scratch.as_ref().unwrap().begin_write()?;
        txn.set_durability(redb::Durability::None)?;
        {
            let mut table = txn.open_table(SCRATCH)?;
            let mut put = |id, key: Bytes, stamp| -> Result<()> {
                let k = (id, key.as_ref());
                if table.get(k)?.is_none_or(|v| v.value() < stamp) {
                    table.insert(k, stamp)?;
                }
                Ok(())
            };
            for edit in self.edits.values_mut() {
                let runs = std::mem::take(&mut edit.runs);
                let mut merge = Merge::new(&runs)?;
                while let Some((key, stamp)) = merge.next()? {
                    put(edit.id, key, stamp)?;
                }
                for (key, stamp) in std::mem::take(&mut edit.keys) {
                    put(edit.id, key, stamp)?;
                }
            }
            for (id, key, stamp) in extra {
                put(id, key, stamp)?;
            }
        }
        txn.commit()?;
        self.bytes = 0;
        Ok(())
    }

    /// Only explicit initialization and a restore from before coverage read
    /// existing RDF. Stream visible rows, without the evaluator's set limit.
    pub fn initialize(&mut self, rd: &Reader) -> Result<()> {
        self.baseline = true;
        for i in 0..rd.catalog.segment_count() {
            let graph = rd
                .catalog
                .segment_graph(i)
                .map_or("", |id| rd.catalog.graph_name(id as usize));
            let section = rd.catalog.sections(i).next().context("missing section")?;
            let mask = rd.deleted.get(i, section.start);
            let view = rd.scan_section(i, section)?;
            let d = view.dict()?;
            let mut scanned = 0;
            for leaf in view.leaves(0, [0; 3], [u32::MAX; 3])? {
                let data = view.page(&leaf.pin, crate::reader::Kind::Index)?;
                let (chunk, tail) = data.as_chunks::<12>();
                ensure!(
                    tail.is_empty() && !chunk.is_empty() && pack::row(&chunk[0]) == leaf.first,
                    "invalid SPO page"
                );
                scanned += chunk.len() as u64;
                ensure!(scanned <= section.triples, "invalid SPO count");
                for bytes in chunk {
                    let ids = pack::row(bytes);
                    if mask.is_some_and(|m| m.contains(&ids)) {
                        continue;
                    }
                    let mut key = Vec::new();
                    for id in ids {
                        let id = id as usize;
                        ensure!(id < d.n, "invalid SPO id");
                        let data = view.dictionary_block(&d, id)?;
                        let page = d.block(id / TERMS, id % TERMS / d.frame_terms, &data)?;
                        if !key.is_empty() {
                            key.push(b' ');
                        }
                        key.extend_from_slice(&page.word(id % d.frame_terms)?);
                    }
                    self.baseline_key(graph, key.into())?;
                }
            }
            ensure!(scanned == section.triples, "invalid SPO count");
        }
        Ok(())
    }

    pub fn write(&mut self, writer: &mut Builder<'_>) -> Result<()> {
        let root = writer.roots.get(Kind::Activity);
        if root.is_none() && writer.roots.version > 1 && !self.baseline {
            return Ok(()); // Never treat an unindexed parent as empty.
        }
        let mut stats = Changes::new();
        if root.is_none() {
            stats.insert(
                Bytes::from_static(DEFAULT),
                Some(Record::default().encode()),
            );
        }
        if self.scratch.is_some() && self.bytes != 0 {
            self.spill()?;
        }
        let read = self
            .scratch
            .as_ref()
            .map(redb::Database::begin_read)
            .transpose()?;
        let table = read.as_ref().map(|t| t.open_table(SCRATCH)).transpose()?;
        for (name, edit) in &self.edits {
            let key = graph_key(name);
            let old = writer
                .cache
                .find(writer.db, Kind::Activity, root, key)?
                .map(|v| Record::read(&v))
                .transpose()?
                .unwrap_or_default();
            let mut page = if edit.reset { None } else { old.page };
            writer.added = 0;
            writer.removed = 0;
            if let Some(table) = &table {
                let empty = &[][..];
                let mut iter = table.range((edit.id, empty)..(edit.id + 1, empty))?;
                page = writer.merge_members(page, || {
                    let Some((key, stamp)) = iter.next().transpose()? else {
                        return Ok(None);
                    };
                    Ok(Some((Bytes::copy_from_slice(key.value().1), stamp.value())))
                })?;
            } else if !edit.runs.is_empty() {
                ensure!(edit.keys.is_empty(), "mixed membership staging");
                let mut merge = Merge::new(&edit.runs)?;
                // Group the paths of sparse removals before the streaming merge.
                // Move the lookahead back into the merge without cloning keys.
                let mut ahead = Vec::new();
                if edit.sparse_masks
                    && writer.db.remote()
                    && let Some(p) = page
                    && p.level > 0
                {
                    let mut bytes = 0;
                    while ahead.len() < 4096 && bytes < 1 << 20 {
                        let Some(next) = merge.next()? else { break };
                        bytes += next.0.len();
                        ahead.push(next);
                    }
                    prefetch_paths(writer, p, &ahead)?;
                }
                let mut ahead = ahead.into_iter();
                page = writer.merge_members(page, || match ahead.next() {
                    Some(item) => Ok(Some(item)),
                    None => merge.next(),
                })?;
            } else if !edit.keys.is_empty() {
                let mut iter = edit.keys.iter();
                page =
                    writer.merge_members(page, || Ok(iter.next().map(|(k, v)| (k.clone(), *v))))?;
            }
            let initial = if edit.reset { 0 } else { old.quads };
            let quads = initial
                .checked_add(writer.added)
                .and_then(|n| n.checked_sub(writer.removed))
                .context("invalid membership count")?;
            let mut new = Record {
                quads,
                page,
                version: writer.roots.version,
                added: writer.added,
                removed: writer.removed,
            };
            if self.baseline {
                new.version = 0;
                new.added = 0;
            } else if edit.reset && old.quads != 0 {
                // CLEAR followed by INSERT can preserve members of the old set.
                if let Some(p) = page {
                    writer.seal_members()?;
                    new.page = Some(writer.absolute(p)?);
                    (new.added, new.removed) =
                        difference(writer.db, writer.cache, old.page, new.page)?;
                } else {
                    new.removed = old.quads;
                }
            }
            if old.page == new.page || (!self.baseline && new.added == 0 && new.removed == 0) {
                continue;
            }
            stats.insert(
                Bytes::copy_from_slice(key),
                (quads != 0 || name.is_empty()).then(|| new.encode()),
            );
        }
        writer.finish_members()?;
        writer.apply(Kind::Activity, stats, None)
    }
}

// Match merge_path's upper-exclusive routing, including insertions below
// the first separator. Preserve all separators and let the normal traversal
// verify the selected pages before using them.
fn prefetch_paths(writer: &mut Builder<'_>, page: Page, changes: &[(Bytes, u64)]) -> Result<()> {
    if changes.is_empty() || page.level == 0 {
        return Ok(());
    }
    let entries = writer.cache.page(writer.db, page, Kind::Members)?;
    let mut children = Vec::new();
    let mut rest = changes;
    for (i, (_, reference)) in entries.iter().enumerate() {
        if rest.is_empty() {
            break;
        }
        let n = entries.get(i + 1).map_or(rest.len(), |(upper, _)| {
            rest.partition_point(|(key, _)| key < upper)
        });
        if n > 0 {
            children.push((Page::read(&mut reference.as_ref())?, &rest[..n]));
            rest = &rest[n..];
        }
    }
    writer
        .cache
        .prefetch(writer.db, children.iter().map(|e| e.0))?;
    if page.level > 1 {
        for (child, range) in children {
            prefetch_paths(writer, child, range)?;
        }
    }
    Ok(())
}

/// The dictionary and rows have already been sorted by Batch::finish.
/// A space sorts before every continuation of a legal subject or predicate,
/// so these IDs visit the serialized membership keys in lexicographic order.
/// Reuse one key buffer and keep the original 12-byte rows until pruning.
struct Probe<'a, T> {
    db: &'a Backend,
    words: &'a [T],
    rows: &'a [Row],
    key: Vec<u8>,
    hits: Vec<bool>,
}

impl<T: AsRef<str>> Probe<'_, T> {
    fn key(&mut self, i: usize) -> &[u8] {
        self.key.clear();
        let [s, p, o] = self.rows[i].map(|id| self.words[id as usize].as_ref().as_bytes());
        self.key.extend_from_slice(s);
        self.key.push(b' ');
        self.key.extend_from_slice(p);
        self.key.push(b' ');
        self.key.extend_from_slice(o);
        &self.key
    }

    fn visit(
        &mut self,
        cache: &mut Cache,
        page: Page,
        range: std::ops::Range<usize>,
        lower: Option<&[u8]>,
        upper: Option<&[u8]>,
    ) -> Result<()> {
        if page.level == 0 {
            let mut first = true;
            let mut valid = true;
            let mut i = range.start;
            self.key(i);
            cache.member_leaf(self.db, page, |key| {
                if first {
                    valid &= lower.is_none_or(|k| k == key);
                    first = false;
                }
                valid &= upper.is_none_or(|k| key < k);
                while i < range.end && self.key.as_slice() <= key {
                    self.hits[i] = self.key.as_slice() == key;
                    i += 1;
                    if i < range.end {
                        self.key(i);
                    }
                }
            })?;
            ensure!(valid, "bad membership leaf separator");
            return Ok(());
        }
        let entries = cache.page(self.db, page, Kind::Members)?;
        ensure!(
            lower.is_none_or(|k| k == entries[0].0)
                && upper.is_none_or(|k| entries.last().unwrap().0.as_ref() < k),
            "bad membership separator"
        );
        // Route contiguous slices and coalesce neighboring children. Never
        // issue one range request per triple or touch an unrelated subtree.
        let mut children = Vec::new();
        let mut end = range.end;
        for (j, (min, pin)) in entries.iter().enumerate().rev() {
            if end == range.start {
                break;
            }
            let mut lo = range.start;
            let mut hi = end;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.key(mid) < min.as_ref() {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo != end {
                children.push((Page::read(&mut pin.as_ref())?, lo..end, j));
                end = lo;
            }
        }
        children.reverse();
        cache.prefetch(self.db, children.iter().map(|c| c.0))?;
        for (child, slice, j) in children {
            let high = entries.get(j + 1).map(|e| e.0.as_ref()).or(upper);
            self.visit(cache, child, slice, Some(&entries[j].0), high)?;
        }
        Ok(())
    }
}

impl Pending {
    /// Intersect one graph's sorted input with the pinned membership tree,
    /// then overlay private writes (including spilled operations and CLEAR).
    pub(super) fn filter<T: AsRef<str>>(
        &self,
        db: &Backend,
        (cache, root): (&mut Cache, Option<Page>),
        graph: &str,
        terms: &mut Vec<T>,
        rows: &mut Vec<Row>,
    ) -> Result<u64> {
        let edit = self.edits.get(graph);
        let page = if root.is_none() || edit.is_some_and(|e| e.reset) {
            None
        } else {
            cache
                .find(db, Kind::Activity, root, graph_key(graph))?
                .map(|v| Record::read(&v))
                .transpose()?
                .and_then(|r| r.page)
        };
        if page.is_none() && edit.is_none() {
            return Ok(0);
        }
        let mut probe = Probe {
            db,
            words: terms,
            rows,
            key: Vec::new(),
            hits: vec![false; rows.len()],
        };
        if let Some(page) = page {
            cache.probe(db, |cache| {
                probe.visit(cache, page, 0..rows.len(), None, None)
            })?;
        }
        if let Some(edit) = edit {
            let read = self
                .scratch
                .as_ref()
                .map(redb::Database::begin_read)
                .transpose()?;
            let table = read.as_ref().map(|t| t.open_table(SCRATCH)).transpose()?;
            for (i, row) in rows.iter().enumerate() {
                let mut stamp = None;
                if !edit.runs.is_empty() {
                    let words = row.map(|id| terms[id as usize].as_ref().as_bytes());
                    let hash = run::fingerprint(&self.hashes, words);
                    for run in edit.runs.iter().rev() {
                        stamp = stamp.max(run.lookup(&self.hashes, hash, words)?);
                    }
                }
                if table.is_some() || !edit.keys.is_empty() {
                    let key = probe.key(i);
                    stamp = stamp.max(edit.keys.get(key).copied());
                    if let Some(table) = &table {
                        stamp = stamp.max(table.get((edit.id, key))?.map(|v| v.value()));
                    }
                }
                if let Some(last) = stamp {
                    probe.hits[i] = last & 1 == 1;
                }
            }
        }
        let before = rows.len();
        let mut hits = probe.hits.into_iter();
        rows.retain(|_| !hits.next().unwrap());
        let skipped = before - rows.len();
        if skipped != 0 && !rows.is_empty() {
            // Preserve lexical order while removing unused terms in place.
            let mut remap = vec![u32::MAX; terms.len()];
            for &id in rows.iter().flatten() {
                remap[id as usize] = 0;
            }
            let mut next = 0;
            let mut slots = remap.iter_mut();
            terms.retain(|_| {
                let slot = slots.next().unwrap();
                if *slot == u32::MAX {
                    return false;
                }
                *slot = next;
                next += 1;
                true
            });
            for id in rows.iter_mut().flatten() {
                *id = remap[*id as usize];
            }
        }
        Ok(skipped as u64)
    }
}

impl Database {
    /// Publish the current RDF snapshot unchanged, adding a membership baseline.
    pub fn index_activity(&self, id: &str) -> Result<Commit> {
        let mut tx = self.begin(id)?;
        tx.record(b"index-activity-v1", b"");
        tx.append_only = false;
        if !tx.replay() && !tx.state.indexed() {
            let rd = tx.reader()?;
            tx.pending.initialize(&rd)?;
        }
        tx.commit()
    }
}

#[derive(Default, Copy, Clone)]
pub(super) struct Record {
    pub quads: u64,
    pub version: u64,
    pub added: u64,
    pub removed: u64,
    pub page: Option<Page>,
}
impl Record {
    fn encode(self) -> Bytes {
        let mut b = Vec::with_capacity(32 + if self.page.is_some() { REF } else { 0 });
        for n in [self.quads, self.version, self.added, self.removed] {
            b.extend(n.to_le_bytes());
        }
        if let Some(p) = self.page {
            p.encode(&mut b);
        }
        b.into()
    }

    fn read(mut b: &[u8]) -> Result<Self> {
        let quads = u64::from_le_bytes(take(&mut b)?);
        let version = u64::from_le_bytes(take(&mut b)?);
        let added = u64::from_le_bytes(take(&mut b)?);
        let removed = u64::from_le_bytes(take(&mut b)?);
        let page = (!b.is_empty()).then(|| Page::read(&mut b)).transpose()?;
        ensure!(
            b.is_empty() && (quads > 0) == page.is_some() && added <= quads,
            "invalid activity record"
        );
        Ok(Self {
            quads,
            version,
            added,
            removed,
            page,
        })
    }
}

pub(super) fn cardinality(db: &Backend, root: Page, name: &str) -> Result<u64> {
    let mut cache = Cache::reader(db);
    match cache.find(db, Kind::Activity, Some(root), graph_key(name))? {
        Some(b) => Ok(Record::read(&b)?.quads),
        None if name.is_empty() => anyhow::bail!("missing default activity record"),
        None => Ok(0),
    }
}

pub(super) type Records = BTreeMap<String, Record>;
pub(super) fn records(db: &Backend, cache: &mut Cache, root: Page) -> Result<Records> {
    let mut out = Records::new();
    cache.visit(
        db,
        Kind::Activity,
        Some(root),
        &mut HashSet::new(),
        &mut |key, value| {
            let name = if key.as_ref() == DEFAULT {
                ""
            } else {
                std::str::from_utf8(&key)?
            };
            ensure!(
                out.insert(name.to_owned(), Record::read(&value)?).is_none(),
                "duplicate activity graph"
            );
            Ok(())
        },
    )?;
    ensure!(out.contains_key(""), "missing default activity record");
    Ok(out)
}

pub(super) fn mark(
    db: &Backend,
    cache: &mut Cache,
    root: Option<Page>,
    seen: &mut HashSet<Page>,
) -> Result<()> {
    let mut pages = Vec::new();
    cache.visit(db, Kind::Activity, root, seen, &mut |_, value| {
        if let Some(p) = Record::read(&value)?.page {
            pages.push(p);
        }
        Ok(())
    })?;
    for p in pages {
        cache.visit(db, Kind::Members, Some(p), seen, &mut |_, _| Ok(()))?;
    }
    Ok(())
}

// A merge cursor holds only the frontier of one search path per endpoint.
// Expand the earlier separator first. At equal keys descend the taller side
// first so unchanged children still match after a split or root height change.
type Frontier = Vec<(Bytes, Option<Page>)>;
fn advance(db: &Backend, cache: &mut Cache, stack: &mut Frontier, count: &mut u64) -> Result<()> {
    let (low, page) = stack.pop().unwrap();
    let Some(page) = page else {
        *count += 1;
        return Ok(());
    };
    let rows = cache.page(db, page, Kind::Members)?;
    ensure!(
        low.is_empty() || rows[0].0 == low,
        "wrong membership separator"
    );
    for (key, pin) in rows.into_iter().rev() {
        let child = (page.level > 0)
            .then(|| Page::read(&mut pin.as_ref()))
            .transpose()?;
        stack.push((key, child));
    }
    Ok(())
}

pub(super) fn difference(
    db: &Backend,
    cache: &mut Cache,
    a: Option<Page>,
    b: Option<Page>,
) -> Result<(u64, u64)> {
    let start = |page: Option<Page>| -> Frontier {
        page.map(|p| (Bytes::new(), Some(p))).into_iter().collect()
    };
    let (mut x, mut y) = (start(a), start(b));
    let (mut added, mut removed) = (0, 0);
    loop {
        let order = match (x.last(), y.last()) {
            (None, None) => break,
            (None, _) => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some((k, p)), Some((l, q))) => {
                if k == l && p == q {
                    x.pop();
                    y.pop();
                    continue;
                }
                k.cmp(l)
                    .then_with(|| q.map(|v| v.level).cmp(&p.map(|v| v.level)))
            }
        };
        if order != Ordering::Greater {
            advance(db, cache, &mut x, &mut removed)?;
        }
        if order != Ordering::Less {
            advance(db, cache, &mut y, &mut added)?;
        }
    }
    Ok((added, removed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_spill_preserves_operation_ties_and_clear_scope() -> Result<()> {
        let mut pending = Pending::default();
        let terms = ["<urn:a>", "<urn:b>", "<urn:p>"];
        let row = [0, 2, 1];
        pending.begin_operation();
        pending.section("urn:g", &terms, vec![row], true)?;
        // Force the next batch to use the direct-to-scratch route.
        pending.bytes = MEMORY;
        pending.section("urn:g", &terms, vec![row], false)?;
        assert_eq!(pending.bytes, 0);
        let id = pending.edits["urn:g"].id;
        let get = |p: &Pending| -> Result<Option<u64>> {
            let read = p.scratch.as_ref().unwrap().begin_read()?;
            let table = read.open_table(SCRATCH)?;
            let k = (p.edits["urn:g"].id, &b"<urn:a> <urn:p> <urn:b>"[..]);
            Ok(table.get(k)?.map(|x| x.value()))
        };
        assert_eq!(get(&pending)?, Some(3));
        pending.begin_operation();
        pending.section("urn:g", &terms, vec![row], false)?;
        pending.spill()?;
        assert_eq!(get(&pending)?, Some(4));
        pending.clear("urn:g");
        assert_ne!(id, pending.edits["urn:g"].id);
        assert_eq!(get(&pending)?, None);
        Ok(())
    }
}
