//! Exact query-local IDs shared by the sections of one graph.
//! Fingerprints locate candidates. Only a byte comparison can merge two IDs.
use super::{Id, IndexRange, Item};
use crate::{
    catalog::SectionRef,
    dict::Dict,
    format::TERMS,
    predicates::Match,
    reader::{Reader, View},
    routing::Scope,
};
use anyhow::{Context, Result, ensure};
use genawaiter::rc::Co;
use hashbrown::HashTable;
use lru::LruCache;
use oxrdf::Term;
use spareval::InternalQuad;
use std::{borrow::Cow, cell::RefCell, num::NonZeroU32};
use xxhash_rust::xxh3::xxh3_64;

mod seen;
use seen::Seen;

// Store small, frequently compared spellings contiguously. Once full, keep
// only dictionary locations. Neither path pins decompressed dictionary pages.
const TEXT_BYTES: usize = 4 << 20;
const BLOCK: u32 = 128;
const BLOCKS: usize = (8 << 20) / size_of::<Translations>();
const REVERSE: usize = 16_384;
type Translations = [Option<Id>; BLOCK as usize];

#[derive(Clone, Copy)]
struct Part<'a> {
    segment: usize,
    section: SectionRef<'a>,
    ordinal: usize,
}

// Each bucket contains a four-byte ID. Keep the complete fingerprint next
// to a compact reference so growth never requires fetching RDF pages.
#[derive(Clone, Copy)]
struct Key {
    // One-based section number, or None for a length-prefixed byte offset.
    part: Option<NonZeroU32>,
    offset: u32,
}

struct Entry {
    hash: u64,
    key: Key,
}
const _: () = assert!(size_of::<Entry>() == 16);

#[derive(Default)]
struct Terms {
    index: HashTable<Id>,
    entries: Vec<Entry>,
    bytes: Vec<u8>,
}

fn word<'a>(rd: &Reader, parts: &[Part<'_>], pool: &'a [u8], key: Key) -> Result<Cow<'a, [u8]>> {
    match key.part {
        None => {
            let text = &pool[key.offset as usize..];
            let len = u32::from_le_bytes(text[..4].try_into()?) as usize;
            Ok(Cow::Borrowed(&text[4..][..len]))
        }
        Some(part) => {
            let p = parts[part.get() as usize - 1];
            let local = key.offset;
            let view = rd.section(p.segment, p.section);
            let d = view.dict()?;
            let n = local as usize;
            let data = view.dictionary_block(&d, n)?;
            let page = d.block(n / TERMS, n % TERMS / d.frame_terms, &data)?;
            let bytes = page.word(n % d.frame_terms)?;
            rd.stats.borrow_mut().prefix_lookups += d.lookups.replace(0);
            Ok(Cow::Owned(bytes.into_owned()))
        }
    }
}

impl Terms {
    fn key(&self, id: Id) -> Key {
        self.entries[id.get() as usize - 1].key
    }

    fn intern(
        &mut self,
        rd: &Reader,
        parts: &[Part<'_>],
        spelling: &[u8],
        location: Option<(u32, u32)>,
        hash: u64,
    ) -> Result<Id> {
        for &id in self.index.iter_hash(hash) {
            let entry = &self.entries[id.get() as usize - 1];
            if entry.hash != hash {
                continue;
            }
            rd.stats.borrow_mut().planning.translation_checks += 1;
            if word(rd, parts, &self.bytes, entry.key)?.as_ref() == spelling {
                return Ok(id);
            }
        }
        let id = Id::try_from(u32::try_from(self.entries.len() + 1)?)?;
        let key = match location {
            Some((part, local))
                if spelling.len() > 1024 || self.bytes.len() + 4 + spelling.len() > TEXT_BYTES =>
            {
                Key {
                    part: Some(NonZeroU32::try_from(
                        part.checked_add(1).context("section ID overflow")?,
                    )?),
                    offset: local,
                }
            }
            _ => {
                // Query constants have no section and must remain available.
                let offset = u32::try_from(self.bytes.len())?;
                let len = u32::try_from(spelling.len())?;
                self.bytes.extend_from_slice(&len.to_le_bytes());
                self.bytes.extend_from_slice(spelling);
                Key { part: None, offset }
            }
        };
        self.entries.push(Entry { hash, key });
        self.index
            .insert_unique(hash, id, |i| self.entries[i.get() as usize - 1].hash);
        rd.stats.borrow_mut().planning.translation_terms += 1;
        Ok(id)
    }
}

struct Cache {
    forward: LruCache<(u32, u32), Box<Translations>>,
    reverse: LruCache<(u32, Id), Option<u32>>,
}

impl Cache {
    fn get(&mut self, part: u32, local: u32) -> Option<Id> {
        self.forward.get(&(part, local / BLOCK))?[(local % BLOCK) as usize]
    }

    fn put(&mut self, part: u32, local: u32, id: Id) {
        let group = (part, local / BLOCK);
        if self.forward.len() == BLOCKS && !self.forward.contains(&group) {
            self.forward.pop_lru();
        }
        self.forward
            .get_or_insert_mut(group, || Box::new([None; BLOCK as usize]))
            [(local % BLOCK) as usize] = Some(id);
    }
}

pub(super) struct Translated<'a> {
    pub(super) rd: &'a Reader,
    parts: Vec<Part<'a>>,
    terms: RefCell<Terms>,
    cache: RefCell<Cache>,
    cycle_budget: std::cell::Cell<usize>,
}

impl<'a> Translated<'a> {
    pub(super) fn new(rd: &'a Reader, scope: Option<u32>) -> Self {
        let parts = rd
            .segments_for(Scope::One(scope), false)
            .flat_map(|(segment, base)| {
                rd.catalog
                    .sections(segment)
                    .enumerate()
                    .map(move |(j, section)| Part {
                        segment,
                        section,
                        ordinal: base + j,
                    })
            })
            .collect();
        let budget = if rd.source.remote() && rd.stats.borrow().planning.cycle_edges > 0 {
            rd.cache_limit() / 4
        } else {
            0
        };
        Self {
            cycle_budget: std::cell::Cell::new(budget),
            rd,
            parts,
            terms: RefCell::default(),
            // Allocate only for blocks and bindings actually visited.
            cache: RefCell::new(Cache {
                forward: LruCache::unbounded(),
                reverse: LruCache::unbounded(),
            }),
        }
    }

    pub(super) fn encode(&self, term: Term) -> Result<Id> {
        let text = term.to_string();
        self.intern(text.as_bytes(), None)
    }

    fn intern(&self, text: &[u8], location: Option<(u32, u32)>) -> Result<Id> {
        self.rd.stats.borrow_mut().planning.translation_hashes += 1;
        self.terms
            .borrow_mut()
            .intern(self.rd, &self.parts, text, location, xxh3_64(text))
    }

    pub(super) fn decode(&self, id: Id) -> Result<Term> {
        let terms = self.terms.borrow();
        let text = word(self.rd, &self.parts, &terms.bytes, terms.key(id))?;
        Ok(std::str::from_utf8(&text)?.parse()?)
    }

    fn translate(&self, part: u32, view: &View<'_>, dict: &Dict, local: u32) -> Result<Id> {
        if let Some(id) = self.cache.borrow_mut().get(part, local) {
            self.rd.stats.borrow_mut().planning.translation_hits += 1;
            return Ok(id);
        }
        let n = local as usize;
        let data = view.dictionary_block(dict, n)?;
        let page = dict.block(n / TERMS, n % TERMS / dict.frame_terms, &data)?;
        let text = page.word(n % dict.frame_terms)?;
        self.rd.stats.borrow_mut().prefix_lookups += dict.lookups.replace(0);
        let id = self.intern(&text, Some((part, local)))?;
        self.cache.borrow_mut().put(part, local, id);
        Ok(id)
    }

    // A lateral probe can bring a binding from any other dictionary.
    fn lookup(&self, part: u32, view: &View<'_>, dict: &Dict, id: Id) -> Result<Option<u32>> {
        let mut cache = self.cache.borrow_mut();
        if let Some(local) = cache.reverse.get(&(part, id)) {
            return Ok(*local);
        }
        let terms = self.terms.borrow();
        let text = word(self.rd, &self.parts, &terms.bytes, terms.key(id))?;
        let local = view.lookup(dict, &text)?;
        if let Some(local) = local {
            cache.put(part, local, id);
        }
        if cache.reverse.len() == REVERSE {
            cache.reverse.pop_lru();
        }
        cache.reverse.put((part, id), local);
        Ok(local)
    }

    fn candidates(&self, bound: [Option<Id>; 3]) -> Result<Vec<(u32, Option<u32>)>> {
        let terms = self.terms.borrow();
        let mut words = [None, None, None];
        for (slot, id) in words.iter_mut().zip(bound) {
            if let Some(id) = id {
                *slot = Some(word(self.rd, &self.parts, &terms.bytes, terms.key(id))?);
            }
        }
        let mut pat = [None; 3];
        for (slot, bytes) in pat.iter_mut().zip(&words) {
            *slot = bytes.as_deref().map(std::str::from_utf8).transpose()?;
        }
        let postings = self
            .rd
            .catalog
            .lookup(pat[1].context("expected bound predicate")?);
        let mut candidates = Vec::new();
        for (n, p) in self.parts.iter().enumerate() {
            self.rd.check_cancelled()?;
            if !p.section.matches_ref(pat, self.rd.policy.full) {
                continue;
            }
            let local = match postings.as_ref().map(|post| post.section(p.ordinal)) {
                Some(Match::Absent) => {
                    self.rd.stats.borrow_mut().predicate_skips += 1;
                    continue;
                }
                Some(Match::Local(id)) => Some(id),
                _ => None,
            };
            candidates.push((u32::try_from(n)?, local));
        }
        Ok(candidates)
    }

    pub(super) async fn scan(
        &self,
        bound: [Option<Id>; 3],
        graph_name: Option<Id>,
        co: &Co<Item>,
    ) -> Result<()> {
        let predicate = bound[1].context("expected bound predicate")?;
        let candidates = self.candidates(bound)?;
        let batch: Vec<_> = candidates
            .iter()
            .map(|&(n, _)| {
                let p = self.parts[n as usize];
                (p.segment, p.section)
            })
            .collect();
        let mut seen = Seen::default();
        let mut prefetched = 0;
        'part: for (i, &(n, pred)) in candidates.iter().enumerate() {
            self.rd.check_cancelled()?;
            if i == prefetched {
                prefetched += self.rd.prefetch_batch(&batch[i..])?;
            }
            let (segment, section) = batch[i];
            let view = self.rd.section(segment, section);
            let deleted = self.rd.deleted.get(segment, section.start);
            let d = view.dict()?;
            let mut ids = [None; 3];
            for (j, id) in bound.into_iter().enumerate() {
                let Some(id) = id else { continue };
                if j == 1 {
                    if let Some(p) = pred {
                        ensure!(
                            (p as usize) < d.n,
                            "catalog predicate ID outside dictionary"
                        );
                        self.rd.stats.borrow_mut().predicate_id_hits += 1;
                        ids[j] = Some(p);
                        continue;
                    }
                    self.rd.stats.borrow_mut().predicate_lookups += 1;
                }
                let Some(local) = self.lookup(n, &view, &d, id)? else {
                    continue 'part;
                };
                ids[j] = Some(local);
            }
            let range = IndexRange::new(ids);
            for page in range.pages(&view, &d, None)? {
                let (bytes, _) = page?;
                range.gather_words(&view, &d, &bytes, ids[1], Some(&self.cycle_budget))?;
                for row in range.rows(&bytes) {
                    if deleted.is_some_and(|mask| mask.contains(&row)) {
                        continue;
                    }
                    let binding = |j: usize| {
                        bound[j].map_or_else(|| self.translate(n, &view, &d, row[j]), Ok)
                    };
                    let subject = binding(0)?;
                    let object = binding(2)?;
                    // This scan fixes both graph and predicate. Deduplicate
                    // input triples only, never projected solution mappings.
                    if candidates.len() > 1 {
                        self.rd.stats.borrow_mut().dedup_checks += 1;
                        if !seen.insert(subject, object, self.rd)? {
                            continue;
                        }
                    }
                    self.rd.stats.borrow_mut().yielded += 1;
                    co.yield_(Ok(InternalQuad {
                        subject,
                        predicate,
                        object,
                        graph_name,
                    }))
                    .await;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_fingerprints_are_not_equality_and_survive_table_growth() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = crate::tx::Database::local(dir.path())?;
        let snapshot = db.snapshot(None)?;
        let rd = &snapshot.reader;
        let mut pool = Terms::default();
        let first = pool.intern(rd, &[], b"<urn:a>", None, 17)?;
        let second = pool.intern(rd, &[], b"<urn:b>", None, 17)?;
        assert_ne!(first, second);
        for n in 0..2048 {
            let spelling = format!("<urn:term:{n}>");
            pool.intern(
                rd,
                &[],
                spelling.as_bytes(),
                None,
                xxh3_64(spelling.as_bytes()),
            )?;
        }
        assert_eq!(first, pool.intern(rd, &[], b"<urn:a>", None, 17)?);
        assert_eq!(second, pool.intern(rd, &[], b"<urn:b>", None, 17)?);
        Ok(())
    }
}
