//! Time-window inspection of one pinned history, separate from physical
//! object inventory. No log of request bodies or permanent statistics table.
use super::{
    Database, Head, Medium, Snapshot, backend, dedup, diff,
    history::{self, Target},
    tree,
    wire::Mask,
};
use crate::{format::TERMS, pack, reader::Kind};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Default, Serialize)]
pub struct Changes {
    pub added: u64,
    pub removed: u64,
    pub partial: bool,
}

#[derive(Default, Serialize)]
pub struct Bucket {
    pub end_ms: i64,
    pub data: u64,
    pub catalog: u64,
    pub objects: u64,
    pub version: u64,
    #[serde(flatten)]
    pub changes: Changes,
}

#[derive(Default, Serialize)]
pub struct Graph {
    pub active_bytes: u64,
    pub quads: Option<u64>,
    #[serde(flatten)]
    pub changes: Changes,
}

#[derive(Serialize)]
pub struct Activity {
    pub storage: &'static str,
    pub start_ms: i64,
    pub end_ms: i64,
    pub oldest_ms: Option<i64>,
    pub from_version: u64,
    pub version: u64,
    pub total_bytes: u64,
    pub total_objects: u64,
    pub bins: Vec<Bucket>,
    pub changes: Changes,
    pub graphs: BTreeMap<String, Graph>,
}

/// Anchor RDF activity to wall time or to the newest commit in an idle database.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowEnd {
    Now,
    LastCommit,
}

type Hash = [u8; 32];

// Reuse each section across samples and duplicate objects. IDs are local,
// so compare hashes of canonical RDF terms, not SPO IDs or pack offsets.
#[derive(Default)]
pub struct ActivityCache {
    sections: HashMap<Hash, Vec<u32>>,
    ids: HashMap<Hash, u32>,
    rows: u64,
    decoded: u64,
}

fn count(s: &Snapshot, indices: &[usize]) -> Option<u64> {
    let [i] = indices else {
        return indices.is_empty().then_some(0);
    };
    let section = s.reader.catalog.sections(*i).next()?;
    let removed = match s.reader.deleted.get(*i, section.start) {
        None => 0,
        Some(Mask::Binary(m)) => m.len(),
        Some(Mask::Owned(m)) => m.len(),
    };
    section.triples.checked_sub(removed as u64)
}

// Dense, report-local IDs make comparing two large, overlapping unions
// independent of how many times each quad was inserted into that graph.
#[derive(Default)]
struct Presence(Vec<u64>);
impl Presence {
    fn include(&mut self, rows: &[u32], len: usize) {
        self.0.resize(len.div_ceil(64), 0);
        for &id in rows {
            self.0[id as usize / 64] |= 1 << (id % 64);
        }
    }
    fn len(&self) -> u64 {
        self.0.iter().map(|v| u64::from(v.count_ones())).sum()
    }
    fn common(&self, other: &Self) -> u64 {
        self.0
            .iter()
            .zip(&other.0)
            .map(|(x, y)| u64::from((x & y).count_ones()))
            .sum()
    }
}

impl ActivityCache {
    fn graph(&mut self, s: &Snapshot, name: &str, indices: &[usize]) -> Result<Option<Presence>> {
        let rd = &s.reader;
        let mut out = Presence::default();
        let mut seen = HashSet::new();
        for &i in indices {
            let section = rd.catalog.sections(i).next().context("missing section")?;
            let mask = rd.deleted.get(i, section.start);
            let mut h = Sha256::new();
            h.update(dedup::identity(name, rd.catalog.segment_bytes(i), section));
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
            let key: Hash = h.finalize().into();
            if !seen.insert(key) {
                continue;
            }
            if let Some(rows) = self.sections.get(&key) {
                out.include(rows, self.ids.len());
                continue;
            }
            // Bound dashboard work separately from SPARQL. Partial results
            // are identified explicitly rather than guessed from physical rows.
            if section.triples > 500_000
                || section.triples > 2_000_000 - self.rows
                || self.decoded >= 384 << 20
            {
                return Ok(None);
            }
            self.rows += section.triples;
            let before = rd.stats.borrow().decoded;
            let view = rd.scan_section(i, section)?;
            let d = view.dict()?;
            ensure!(d.n as u64 <= section.triples * 3, "invalid dictionary size");
            let mut terms: Vec<Hash> = Vec::with_capacity(d.n);
            for j in (0..d.n).step_by(d.frame_terms) {
                let data = view.dictionary_block(&d, j)?;
                if self.decoded + rd.stats.borrow().decoded - before >= 384 << 20 {
                    self.decoded = 384 << 20;
                    return Ok(None);
                }
                let page = d.block(j / TERMS, j % TERMS / d.frame_terms, &data)?;
                for k in 0..d.frame_terms.min(d.n - j) {
                    terms.push(Sha256::digest(page.word(k)?).into());
                }
            }
            let mut rows = Vec::new();
            let mut scanned = 0;
            for leaf in view.leaves(0, [0; 3], [u32::MAX; 3])? {
                let data = view.page(&leaf.pin, Kind::Index)?;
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
                    let mut h = Sha256::new();
                    for id in ids {
                        h.update(terms.get(id as usize).context("invalid SPO id")?);
                    }
                    let next = self.ids.len() as u32;
                    let id = *self.ids.entry(h.finalize().into()).or_insert(next);
                    if id >= 500_000 {
                        return Ok(None);
                    }
                    rows.push(id);
                }
            }
            ensure!(scanned == section.triples, "invalid SPO count");
            self.decoded += rd.stats.borrow().decoded - before;
            out.include(&rows, self.ids.len());
            self.sections.insert(key, rows);
        }
        Ok(Some(out))
    }

    fn compare(
        &mut self,
        a: &Snapshot,
        b: &Snapshot,
        changes: &mut Changes,
        mut graphs: Option<&mut BTreeMap<String, Graph>>,
    ) -> Result<()> {
        let (left, right) = (diff::groups(a), diff::groups(b));
        for name in left
            .keys()
            .chain(right.keys())
            .copied()
            .collect::<BTreeSet<_>>()
        {
            let x = left.get(name).map_or(&[][..], Vec::as_slice);
            let y = right.get(name).map_or(&[][..], Vec::as_slice);
            if diff::equal(a, b, x, y) {
                continue;
            }
            let mut scratch = Graph::default();
            let graph = match &mut graphs {
                Some(table) => table.entry(name.to_owned()).or_default(),
                None => &mut scratch,
            };
            graph.quads = count(b, y);
            let delta = match (count(a, x), count(b, y)) {
                (Some(0), Some(n)) => Some((n, 0)),
                (Some(n), Some(0)) => Some((0, n)),
                _ => self
                    .graph(a, name, x)?
                    .zip(self.graph(b, name, y)?)
                    .map(|(old, new)| {
                        let n = new.len();
                        graph.quads = Some(n);
                        let common = old.common(&new);
                        (n - common, old.len() - common)
                    }),
            };
            for changes in [&mut graph.changes, &mut *changes] {
                if let Some((added, removed)) = delta {
                    changes.added += added;
                    changes.removed += removed;
                } else {
                    changes.partial = true;
                }
            }
        }
        Ok(())
    }
}

impl Database {
    /// Sample ten intervals ending at the current time. Count logical changes
    /// at sample boundaries, and physical inventory by object modification time.
    pub fn activity(&self, minutes: u8) -> Result<Activity> {
        self.activity_with_cache(minutes, WindowEnd::Now, &mut ActivityCache::default())
    }

    /// Reuse verified section memberships between refreshes. Always read
    /// the current HEAD, storage inventory and retention boundary again.
    pub fn activity_with_cache(
        &self,
        minutes: u8,
        end: WindowEnd,
        scan: &mut ActivityCache,
    ) -> Result<Activity> {
        if scan.rows >= 1_500_000 || scan.ids.len() >= 400_000 || scan.decoded >= 320 << 20 {
            *scan = ActivityCache::default();
        }
        ensure!(matches!(minutes, 1 | 5 | 10), "unknown activity window");
        let lease = self.0.lease()?;
        let (head, _) = Head::read(&self.0)?;
        let mut cache = tree::Cache::reader(&self.0);
        let now = chrono::Utc::now().timestamp_millis();
        let end_ms = match end {
            WindowEnd::Now => now,
            WindowEnd::LastCommit => {
                history::select(&self.0, &head, Target::Version(head.version), &mut cache)?
                    .1
                    .map_or(now, |micros| micros.div_ceil(1000) as i64)
            }
        };
        let width = i64::from(minutes) * 6000;
        let start_ms = end_ms - width * 10;
        let oldest = if head.oldest == 0 {
            None
        } else {
            history::select(&self.0, &head, Target::Version(head.oldest), &mut cache)?.1
        };
        let mut sample = |ms: i64, previous: Option<u64>| -> Result<Option<Snapshot>> {
            let target = if ms == end_ms {
                Target::Version(head.version)
            } else {
                Target::Time(((ms.max(0) as u64) * 1000).max(oldest.unwrap_or(0)))
            };
            let (version, timestamp_micros, selected) =
                history::select(&self.0, &head, target, &mut cache)?;
            if Some(version) == previous {
                return Ok(None);
            }
            Ok(Some(Snapshot {
                version,
                timestamp_micros,
                reader: selected.reader(lease.clone(), &mut cache)?,
            }))
        };
        let first = std::rc::Rc::new(sample(start_ms, None)?.unwrap());
        let mut prev = first.clone();
        let mut activity = Activity {
            storage: match self.0.storage {
                Medium::Disk(_) => "Local",
                Medium::S3(_) => "S3",
            },
            start_ms,
            end_ms,
            oldest_ms: oldest.map(|t| (t / 1000) as i64),
            from_version: prev.version,
            version: head.version,
            total_bytes: 0,
            total_objects: 0,
            bins: vec![],
            graphs: BTreeMap::new(),
            changes: Changes::default(),
        };

        for n in 1..=10 {
            let mut bin = Bucket {
                end_ms: start_ms + width * n,
                ..Default::default()
            };
            if let Some(next) = sample(bin.end_ms, Some(prev.version))? {
                scan.compare(&prev, &next, &mut bin.changes, None)?;
                prev = std::rc::Rc::new(next);
            }
            bin.version = prev.version;
            activity.bins.push(bin);
        }
        // Headline and table count only differences between endpoints.
        // An insertion followed by a deletion may still appear on the line.
        if first.version != prev.version {
            scan.compare(
                &first,
                &prev,
                &mut activity.changes,
                Some(&mut activity.graphs),
            )?;
        }
        for (name, indices) in diff::groups(&prev) {
            if name.is_empty() && indices.is_empty() {
                continue;
            }
            let graph = activity.graphs.entry(name.to_owned()).or_default();
            graph.quads = count(&prev, &indices).or(graph.quads);
            graph.active_bytes = indices
                .into_iter()
                .map(|i| prev.reader.catalog.segment_bytes(i))
                .sum();
        }
        self.0.inventory("", true, |key, size, ms| {
            if key.starts_with(backend::PIN) {
                return;
            }
            activity.total_bytes += size;
            activity.total_objects += 1;
            if key != backend::HEAD && ms > start_ms && ms <= end_ms {
                let bin = &mut activity.bins[((ms - start_ms - 1) / width) as usize];
                bin.objects += 1;
                if key.starts_with(backend::DATA) {
                    bin.data += size
                } else {
                    bin.catalog += size
                }
            }
        })?;
        Ok(activity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_and_visible_changes_are_independent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let zero = db.activity(1)?;
        assert_eq!((zero.version, zero.total_objects), (0, 0));
        let insert = "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1, 2 } }";
        db.update("first", insert)?;
        db.update("repeat", insert)?;
        db.update(
            "overlap",
            "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 2, 3 } }",
        )?;
        db.update(
            "delete",
            "DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 2 } }",
        )?;
        let data = db.activity(10)?;
        assert_eq!(data.version, 4);
        assert_eq!(data.total_objects, 7);
        assert_eq!(data.bins.iter().map(|b| b.objects).sum::<u64>(), 6);
        assert_eq!(
            data.bins.iter().map(|b| b.data).sum::<u64>(),
            db.io().data_written_bytes
        );
        let g = &data.graphs["urn:g"];
        assert_eq!(
            (g.changes.added, g.changes.removed, g.quads),
            (2, 0, Some(2))
        );
        let old = db.snapshot(None)?;
        db.update("move","DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }; INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 4 } }")?;
        let mut bucket = Bucket::default();
        ActivityCache::default().compare(&old, &db.snapshot(None)?, &mut bucket.changes, None)?;
        assert_eq!((bucket.changes.added, bucket.changes.removed), (1, 1));
        drop(old);
        db.gc(1)?;
        let retained = db.activity(5)?;
        assert!(retained.oldest_ms.is_some());
        assert_eq!(retained.from_version, retained.version);
        assert!(retained.bins.iter().all(|b| b.changes.added == 0));
        Ok(())
    }
}
