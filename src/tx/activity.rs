//! Time-window inspection of one pinned history, separate from physical
//! object inventory. Use exact membership roots when both endpoints have them.
use super::{
    Database, Head, Medium, Snapshot, backend, dedup, diff,
    history::{self, Target},
    membership, tree,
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
    pub oldest_version: u64,
    pub from_version: u64,
    pub version: u64,
    /// Whether HEAD has a durable graph membership index.
    pub indexed: bool,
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
    pairs: HashMap<(tree::Page, tree::Page), (u64, u64)>,
    // Only needed for retained endpoints predating the membership index.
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
            let key = dedup::visible_identity(name, rd.catalog.segment_bytes(i), section, mask);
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

struct Sample {
    snapshot: Snapshot,
    members: Option<membership::Records>,
}

impl Sample {
    fn undated(&self) -> bool {
        self.snapshot.version != 0 && self.snapshot.timestamp_micros.is_none()
    }

    fn exact_count(&self, name: &str, indices: &[usize]) -> Option<u64> {
        match &self.members {
            Some(members) => Some(members.get(name).map_or(0, |r| r.quads)),
            None => count(&self.snapshot, indices),
        }
    }

    fn changes(
        &self,
        next: &Sample,
        db: &Database,
        cache: &mut tree::Cache,
        scan: &mut ActivityCache,
        mut table: Option<&mut BTreeMap<String, Graph>>,
    ) -> Result<Changes> {
        let mut total = Changes::default();
        if self.undated() || next.undated() {
            total.partial = true;
            if let Some(table) = table {
                let end = diff::groups(&next.snapshot);
                for (name, indices) in diff::groups(&self.snapshot).iter().chain(&end) {
                    if name.is_empty() && indices.is_empty() {
                        continue;
                    }
                    let graph = table.entry((*name).to_owned()).or_default();
                    graph.changes.partial = true;
                    graph.quads = if let Some(indices) = end.get(name) {
                        next.exact_count(name, indices)
                    } else {
                        Some(0)
                    };
                }
            }
            return Ok(total);
        }
        let (Some(a), Some(b)) = (&self.members, &next.members) else {
            scan.compare(&self.snapshot, &next.snapshot, &mut total, table)?;
            return Ok(total);
        };
        // Graphs missing from the index are empty. The physical catalog still
        // supplies empty named graphs and active segment bytes at HEAD.
        for name in a
            .keys()
            .chain(b.keys().filter(|name| !a.contains_key(*name)))
        {
            let old = a.get(name).copied().unwrap_or_default();
            let new = b.get(name).copied().unwrap_or_default();
            if old.page == new.page {
                continue;
            }
            let (added, removed) = match (old.page, new.page) {
                (None, _) => (new.quads, 0),
                (_, None) => (0, old.quads),
                _ if new.version == next.snapshot.version
                    && new.version == self.snapshot.version + 1 =>
                {
                    (new.added, new.removed)
                }
                (Some(x), Some(y)) => {
                    if let Some(&pair) = scan.pairs.get(&(x, y)) {
                        pair
                    } else {
                        let pair = membership::difference(&db.0, cache, Some(x), Some(y))?;
                        if scan.pairs.len() >= 1024 {
                            scan.pairs.clear();
                        }
                        scan.pairs.insert((x, y), pair);
                        pair
                    }
                }
            };
            ensure!(
                old.quads
                    .checked_sub(removed)
                    .and_then(|n| n.checked_add(added))
                    == Some(new.quads),
                "inconsistent activity counts"
            );
            total.added += added;
            total.removed += removed;
            if let Some(table) = &mut table {
                let graph = table.entry(name.to_owned()).or_default();
                graph.quads = Some(new.quads);
                graph.changes = Changes {
                    added,
                    removed,
                    partial: false,
                };
            }
        }
        Ok(total)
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
        let sample =
            |ms: i64, previous: Option<u64>, cache: &mut tree::Cache| -> Result<Option<Sample>> {
                let target = if ms == end_ms {
                    Target::Version(head.version)
                } else {
                    Target::Activity(((ms.max(0) as u64) * 1000).max(oldest.unwrap_or(0)))
                };
                let (version, timestamp_micros, selected) =
                    history::select(&self.0, &head, target, cache)?;
                if Some(version) == previous {
                    return Ok(None);
                }
                let members = match &selected {
                    history::Selected::Tree(r) => r
                        .get(tree::Kind::Activity)
                        .map(|p| membership::records(&self.0, cache, p))
                        .transpose()?,
                    history::Selected::Old(_) if version == 0 => Some(membership::Records::new()),
                    _ => None,
                };
                let snapshot = Snapshot {
                    version,
                    timestamp_micros,
                    reader: selected.reader(lease.clone(), cache)?,
                };
                Ok(Some(Sample { snapshot, members }))
            };
        report(
            self,
            scan,
            &mut cache,
            Window {
                start_ms,
                end_ms,
                width,
                oldest,
                oldest_version: head.oldest,
                version: head.version,
            },
            sample,
        )
    }
}
struct Window {
    start_ms: i64,
    end_ms: i64,
    width: i64,
    oldest: Option<u64>,
    oldest_version: u64,
    version: u64,
}
impl super::GraphDatabase {
    pub fn activity_with_cache(
        &self,
        minutes: u8,
        end: WindowEnd,
        scan: &mut ActivityCache,
    ) -> Result<Activity> {
        ensure!(matches!(minutes, 1 | 5 | 10), "unknown activity window");
        if scan.rows >= 1_500_000 || scan.ids.len() >= 400_000 || scan.decoded >= 32 << 20 {
            *scan = ActivityCache::default();
        }
        let version = self.checkpoint()?;
        let last = self.read(Some(version))?;
        let oldest_version = self.oldest()?;
        let oldest = self.read(Some(oldest_version))?.timestamp_micros;
        let now = chrono::Utc::now().timestamp_millis();
        let end_ms = match end {
            WindowEnd::Now => now,
            WindowEnd::LastCommit => last
                .timestamp_micros
                .map_or(now, |t| t.div_ceil(1000) as i64),
        };
        let width = i64::from(minutes) * 6000;
        let start_ms = end_ms - width * 10;
        let db = self.database();
        report(
            db,
            scan,
            &mut tree::Cache::reader(&db.0),
            Window {
                start_ms,
                end_ms,
                width,
                oldest,
                oldest_version,
                version,
            },
            |ms, previous, _| {
                let snapshot = if ms == end_ms {
                    self.read(Some(version))?
                } else {
                    self.read_at(((ms.max(0) as u64) * 1000).max(oldest.unwrap_or(0)))?
                };
                if Some(snapshot.version) == previous {
                    return Ok(None);
                }
                Ok(Some(Sample {
                    snapshot,
                    members: None,
                }))
            },
        )
    }
}
fn report(
    db: &Database,
    scan: &mut ActivityCache,
    cache: &mut tree::Cache,
    window: Window,
    sample: impl Fn(i64, Option<u64>, &mut tree::Cache) -> Result<Option<Sample>>,
) -> Result<Activity> {
    let Window {
        start_ms,
        end_ms,
        width,
        oldest,
        oldest_version,
        version,
    } = window;
    let first = std::rc::Rc::new(sample(start_ms, None, cache)?.unwrap());
    let mut prev = first.clone();
    let mut activity = Activity {
        storage: match db.0.storage {
            Medium::Disk(_) => "Local",
            Medium::S3(_) => "S3",
        },
        start_ms,
        end_ms,
        oldest_ms: oldest.map(|t| (t / 1000) as i64),
        oldest_version,
        from_version: prev.snapshot.version,
        indexed: false,
        version,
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
        if let Some(next) = sample(bin.end_ms, Some(prev.snapshot.version), cache)? {
            bin.changes = prev.changes(&next, db, cache, scan, None)?;
            prev = std::rc::Rc::new(next);
        }
        bin.changes.partial |= prev.undated();
        bin.version = prev.snapshot.version;
        activity.bins.push(bin);
    }
    // Headline and table count only differences between endpoints.
    // An insertion followed by a deletion may still appear on the line.
    activity.indexed = prev.members.is_some();
    if first.snapshot.version != prev.snapshot.version || first.undated() {
        activity.changes = first.changes(&prev, db, cache, scan, Some(&mut activity.graphs))?;
    }
    for (name, indices) in diff::groups(&prev.snapshot) {
        if name.is_empty() && indices.is_empty() {
            continue;
        }
        let graph = activity.graphs.entry(name.to_owned()).or_default();
        graph.quads = prev.exact_count(name, &indices).or(graph.quads);
        graph.active_bytes = indices
            .into_iter()
            .map(|i| prev.snapshot.reader.catalog.segment_bytes(i))
            .sum();
    }
    db.0.inventory("", true, |key, size, ms| {
        if key.starts_with(backend::PIN) {
            return;
        }
        activity.total_bytes += size;
        activity.total_objects += 1;
        if key != backend::HEAD && ms > start_ms && ms <= end_ms {
            let bin = &mut activity.bins[((ms - start_ms - 1) / width) as usize];
            bin.objects += 1;
            if key.starts_with(backend::DATA) || key.starts_with("tx-gi-") {
                bin.data += size
            } else {
                bin.catalog += size
            }
        }
    })?;
    Ok(activity)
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
