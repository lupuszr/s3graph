//! Durable write-ahead routes. Each graph owns its own paged directory.
//! An entry is a candidate until the corresponding immutable receipt exists.
//! The receipt PUT, not a directory CAS, publishes all of its graphs at once.
use super::*;
use crate::format::take;
use bytes::Bytes;
use delta::Key;
use std::{collections::HashSet, num::NonZeroUsize};

const PREFIX: &str = "tx-gr-";
const MAGIC: &[u8; 8] = b"R226GRT1";
const ENTRIES: usize = 256;
pub(in crate::tx) const ROUTE_LIMIT: usize = 40 + ENTRIES * 33;

pub(in crate::tx) fn is_route(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .is_some_and(|s| s.len() == 80 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn name(g: Graph, n: u64) -> String {
    format!("{PREFIX}{}{n:016x}", hex::encode(g))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Event {
    Insert(Graph),
    Shared(Graph),
    Remove(Graph),
    Tip(Slot),
}

impl Event {
    pub(super) fn insert(Key(owner, id): Key) -> Self {
        if owner == SHARED {
            Self::Shared(id)
        } else {
            Self::Insert(id)
        }
    }

    // A losing shared writer can have registered a different set of graphs for
    // the same request ID. Check the catalog of the immutable winner.
    fn visible(self, db: &GraphDatabase, g: Graph) -> Result<bool> {
        match self {
            Self::Tip(slot) => Ok(db.try_tip(g, slot)?.is_some()),
            Self::Remove(id) => Ok(db.try_removal(Key(g, id))?.is_some()),
            Self::Insert(id) | Self::Shared(id) => {
                let shared = matches!(self, Self::Shared(_));
                let key = Key(if shared { SHARED } else { g }, id);
                let data = if let Some(data) = db.inserts.get(key) {
                    data
                } else {
                    let Some(data) = record::try_load(&db.db, &key.name())? else {
                        return Ok(false);
                    };
                    db.inserts.remember(key, data.clone());
                    data
                };
                Ok(!shared || db.decode_owners(id, data)?.binary_search(&g).is_ok())
            }
        }
    }

    fn apply(self, gate: Gate, g: Graph, cut: &mut Cut) {
        match self {
            Self::Insert(id) => {
                cut.inserts.entry(Key(g, id)).or_insert(true);
            }
            Self::Shared(id) => cut.alias(g, id),
            Self::Remove(id) => {
                let key = Key(g, id);
                if !cut.ignored.contains(&key) {
                    cut.removes.insert(key);
                }
            }
            Self::Tip(slot) => {
                let tip = cut.entry(g).or_default();
                if tip.epoch != gate.epoch || tip.ordinal < slot.ordinal {
                    *tip = slot;
                }
            }
        }
    }
}

#[derive(Default, Clone)]
struct Page {
    entries: Vec<(Event, bool)>,
    tag: Option<String>,
}

impl Page {
    fn decode(key: &str, bytes: Bytes, tag: String) -> Result<Self> {
        let body = storage::open(key, bytes, MAGIC)?;
        let mut b = &body[..];
        let mut entries = Vec::new();
        while !b.is_empty() {
            ensure!(entries.len() < ENTRIES, "overfull routing page");
            let [kind] = take(&mut b)?;
            let event = match kind & 0x7f {
                0 => Event::Insert(take(&mut b)?),
                1 => Event::Shared(take(&mut b)?),
                2 => Event::Remove(take(&mut b)?),
                3 => {
                    let epoch = take(&mut b)?;
                    let ordinal = u64::from_le_bytes(take(&mut b)?);
                    ensure!(ordinal > 0, "invalid routing ordinal");
                    Event::Tip(Slot { epoch, ordinal })
                }
                _ => anyhow::bail!("unknown routing entry"),
            };
            entries.push((event, kind & 0x80 != 0));
        }
        ensure!(!entries.is_empty(), "empty routing page");
        Ok(Self {
            entries,
            tag: Some(tag),
        })
    }

    fn encode(&self, key: &str) -> Bytes {
        let mut bytes = MAGIC.to_vec();
        for &(event, known) in &self.entries {
            let flag = if known { 0x80 } else { 0 };
            let (kind, id) = match event {
                Event::Insert(id) => (0, id),
                Event::Shared(id) => (1, id),
                Event::Remove(id) => (2, id),
                Event::Tip(slot) => {
                    bytes.push(flag | 3);
                    bytes.extend(slot.epoch);
                    bytes.extend(slot.ordinal.to_le_bytes());
                    continue;
                }
            };
            bytes.push(flag | kind);
            bytes.extend(id);
        }
        storage::seal(key, bytes)
    }
}

// Only full pages are immutable. A cached tail is a speculative CAS input,
// never a fresh read. Positive witnesses are valid across all gate epochs.
struct Cache {
    pages: LruCache<(Graph, u64), Arc<Page>>,
    tails: LruCache<Graph, u64>,
    known: LruCache<(Graph, Event), u64>,
    serial: u64,
}

pub(super) struct Routes(Mutex<Cache>);

impl Default for Routes {
    fn default() -> Self {
        Self(Mutex::new(Cache {
            pages: LruCache::new(NonZeroUsize::new(128).unwrap()),
            tails: LruCache::new(NonZeroUsize::new(1024).unwrap()),
            known: LruCache::new(NonZeroUsize::new(8192).unwrap()),
            serial: 0,
        }))
    }
}

impl Routes {
    pub(super) fn confirm(&self, g: Graph, event: Event) {
        let mut c = self.0.lock().unwrap();
        if c.known.get(&(g, event)).is_none() {
            c.serial = c.serial.checked_add(1).expect("routing witness overflow");
            let serial = c.serial;
            c.known.put((g, event), serial);
        }
    }

    fn cache(&self, g: Graph, n: u64, page: Arc<Page>) {
        let mut c = self.0.lock().unwrap();
        let tail = c.tails.get_or_insert_mut(g, || 0);
        *tail = (*tail).max(n);
        if c.pages
            .peek(&(g, n))
            .is_none_or(|v| v.entries.len() <= page.entries.len())
        {
            c.pages.put((g, n), page);
        }
    }

    fn page(&self, db: &GraphDatabase, g: Graph, n: u64) -> Result<Arc<Page>> {
        if let Some(page) = self.0.lock().unwrap().pages.get(&(g, n))
            && page.entries.len() == ENTRIES
        {
            return Ok(page.clone());
        }
        let key = name(g, n);
        let Some((raw, tag)) = db.db.read_physical(&key, ROUTE_LIMIT)? else {
            return Ok(Arc::default());
        };
        let page = Arc::new(Page::decode(&key, raw, tag)?);
        self.cache(g, n, page.clone());
        Ok(page)
    }

    pub(super) fn reserve_all(
        &self,
        db: &GraphDatabase,
        owners: &[Graph],
        event: Event,
    ) -> Result<()> {
        ensure!(!owners.is_empty(), "missing graph routes");
        for group in owners.chunks(8) {
            group
                .par_iter()
                .try_for_each(|&g| self.reserve(db, g, event))?;
        }
        Ok(())
    }

    pub(super) fn reserve(&self, db: &GraphDatabase, g: Graph, event: Event) -> Result<()> {
        let (mut n, mut old) = {
            let mut c = self.0.lock().unwrap();
            let n = c.tails.get(&g).copied().unwrap_or_default();
            (n, c.pages.get(&(g, n)).cloned().unwrap_or_default())
        };
        let mut collisions = 0;
        loop {
            if old.entries.iter().any(|&(e, _)| e == event) {
                return Ok(());
            }
            if old.entries.len() == ENTRIES {
                n = n.checked_add(1).context("route page overflow")?;
                old = self.page(db, g, n)?;
                continue;
            }
            let mut page = (*old).clone();
            {
                let c = self.0.lock().unwrap();
                for (e, known) in &mut page.entries {
                    *known |= c.known.contains(&(g, *e));
                }
            }
            page.entries.push((event, false));
            let key = name(g, n);
            let bytes = page.encode(&key);
            let put = db.db.put_route(&key, bytes.clone(), old.tag.as_deref())?;
            if put.written {
                page.tag = if db.remote() {
                    put.head_tag
                } else {
                    Some(super::super::backend::sha(&bytes))
                };
                if page.tag.is_some() {
                    self.cache(g, n, Arc::new(page));
                }
                return Ok(());
            }
            collisions += 1;
            db.db.count(|io| io.conflicts += 1);
            ensure!(collisions < 64, Conflict);
            if collisions > 1 {
                pause(collisions - 2)
            }
            // Back off before fetching the new CAS validator. Delaying after
            // the GET practically guarantees a stale validator under load.
            old = self.page(db, g, n)?;
        }
    }

    pub(super) fn discover(
        &self,
        db: &GraphDatabase,
        gate: Gate,
        g: Graph,
        cut: &mut Cut,
    ) -> Result<()> {
        let mut established = HashSet::new();
        for _ in 0..8 {
            let start = self.0.lock().unwrap().serial;
            let mut pending = Vec::new();
            for n in 0.. {
                let page = self.page(db, g, n)?;
                let c = self.0.lock().unwrap();
                for &(event, known) in &page.entries {
                    if matches!(event, Event::Tip(slot) if slot.epoch != gate.epoch) {
                        continue;
                    }
                    if known || c.known.peek(&(g, event)).is_some_and(|&s| s <= start) {
                        established.insert(event);
                    } else if !established.contains(&event) {
                        pending.push(event);
                    }
                }
                if page.entries.len() < ENTRIES {
                    break;
                }
            }
            let mut learned = false;
            for group in pending.chunks(8) {
                let hits = group
                    .par_iter()
                    .map(|&e| e.visible(db, g))
                    .collect::<Result<Vec<_>>>()?;
                for (&e, hit) in group.iter().zip(hits) {
                    if hit {
                        self.confirm(g, e);
                        established.insert(e);
                        learned = true;
                    }
                }
            }
            // All positives must precede the last tail GET. A new receipt
            // could have appeared after a later, unseen reservation. Re-read
            // the tail and re-probe absences after learning any new positive.
            if !learned {
                for e in established {
                    e.apply(gate, g, cut);
                }
                return Ok(());
            }
        }
        Err(Conflict.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_bytes_are_bound_to_the_owner_and_page() -> Result<()> {
        let key = name(graph("urn:a"), 0);
        let entries = vec![
            (Event::Insert([1; 32]), true),
            (Event::Remove([2; 32]), false),
            (Event::Shared([3; 32]), true),
            (
                Event::Tip(Slot {
                    epoch: [4; 16],
                    ordinal: 47,
                }),
                false,
            ),
        ];
        let page = Page { entries, tag: None };
        let bytes = page.encode(&key);
        assert_eq!(bytes.len(), 40 + 3 * 33 + 25);
        assert_eq!(
            Page::decode(&key, bytes.clone(), "v1".into())?.entries,
            page.entries
        );
        for wrong in [name(graph("urn:b"), 0), name(graph("urn:a"), 1)] {
            assert!(Page::decode(&wrong, bytes.clone(), "v1".into()).is_err());
        }
        for data in [
            vec![],
            vec![0; 32],
            vec![3; 20],
            vec![4; 33],
            vec![0; (ENTRIES + 1) * 33],
        ] {
            let mut bad = MAGIC.to_vec();
            bad.extend(data);
            assert!(Page::decode(&key, storage::seal(&key, bad), "v1".into()).is_err());
        }
        Ok(())
    }
}
