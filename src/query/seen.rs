//! Cross-section set semantics. A hash is only a probe position. Resolve
//! collisions against the original immutable section, including its dictionary.
use crate::{
    catalog::SectionRef,
    format::{Row, TERMS},
    memory::Reservation,
    reader::Reader,
};
use anyhow::{Result, ensure};
use oxrdf::Term;
use redb::{Database, Durability, ReadableTable, TableDefinition, WriteTransaction};
use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher, RandomState},
};

type Location = [u32; 4];
type Parts<'a> = [(usize, SectionRef<'a>)];
const DISK: TableDefinition<u64, u128> = TableDefinition::new("positions");

pub(super) struct Seen<'a> {
    reader: &'a Reader,
    parts: &'a Parts<'a>,
    hash: RandomState,
    full: HashSet<(Option<Term>, [Term; 3])>,
    compact: HashMap<u64, Location>,
    charge: Reservation,
    bytes: usize,
    disk: Option<Disk>,
}

struct Disk {
    active: Option<WriteTransaction>,
    db: Database,
    pending: usize,
}

impl Disk {
    fn new() -> Result<Self> {
        Ok(Self {
            active: None,
            db: Database::builder()
                .set_cache_size(512 << 10)
                .create_file(tempfile::tempfile()?)?,
            pending: 0,
        })
    }

    fn probe(&mut self, hash: u64, location: Location) -> Result<Option<Location>> {
        if self.active.is_none() {
            let mut tx = self.db.begin_write()?;
            tx.set_durability(Durability::None)?;
            self.active = Some(tx);
        }
        {
            let mut table = self.active.as_ref().unwrap().open_table(DISK)?;
            if let Some(hit) = table.get(hash)? {
                let n = hit.value();
                return Ok(Some(std::array::from_fn(|i| (n >> (32 * i)) as u32)));
            }
            let n = location
                .into_iter()
                .rev()
                .fold(0u128, |n, v| (n << 32) | u128::from(v));
            table.insert(hash, n)?;
        }
        self.pending += 1;
        if self.pending == 8192 {
            self.active.take().unwrap().commit()?;
            self.pending = 0;
        }
        Ok(None)
    }
}

pub(super) fn payload(t: &Term) -> usize {
    match t {
        Term::NamedNode(t) => t.as_str().len(),
        Term::BlankNode(t) => t.as_str().len(),
        Term::Literal(t) => {
            t.value().len() + t.datatype().as_str().len() + t.language().map_or(0, str::len)
        }
    }
}

impl<'a> Seen<'a> {
    pub fn new(reader: &'a Reader, parts: &'a Parts<'a>) -> Self {
        Self {
            reader,
            parts,
            hash: RandomState::new(),
            full: HashSet::new(),
            compact: HashMap::new(),
            charge: reader.memory.working(),
            bytes: 0,
            disk: None,
        }
    }

    fn equal(&self, old: Location, graph: Option<u32>, terms: &[Term; 3]) -> Result<bool> {
        let (i, section) = self.parts[old[0] as usize];
        if graph.is_some() && self.reader.catalog.segment_graph(i) != graph {
            return Ok(false);
        }
        let view = self.reader.section(i, section);
        let dict = view.dict()?;
        for (&local, term) in old[1..].iter().zip(terms) {
            let n = local as usize;
            let data = view.dictionary_block(&dict, n)?;
            let page = dict.block(n / TERMS, n % TERMS / dict.frame_terms, &data)?;
            let word = page.word(n % dict.frame_terms)?;
            if &std::str::from_utf8(&word)?.parse::<Term>()? != term {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn insert(
        &mut self,
        part: usize,
        row: Row,
        graph: &Option<Term>,
        terms: &[Term; 3],
    ) -> Result<bool> {
        let opts = self.reader.memory.options;
        if !opts.compact_seen {
            let key = (graph.clone(), terms.clone());
            if opts.workspace_bytes == 0 {
                let fresh = self.full.insert(key);
                ensure!(
                    self.full.len() <= super::MAX_SEEN,
                    "cross-section deduplication budget exceeded"
                );
                return Ok(fresh);
            }
            if self.full.contains(&key) {
                return Ok(false);
            }
            let next = self.bytes
                + 3 * size_of_val(&key)
                + 128
                + graph.iter().chain(terms).map(payload).sum::<usize>();
            if self.disk.is_none() && self.charge.resize(next) {
                self.bytes = next;
                return Ok(self.full.insert(key));
            }
        }
        let scope = graph
            .as_ref()
            .and_then(|_| self.reader.catalog.segment_graph(self.parts[part].0));
        let hash = self.hash.hash_one((scope, terms));
        self.probe(
            hash,
            [part.try_into()?, row[0], row[1], row[2]],
            scope,
            terms,
        )
    }

    fn probe(
        &mut self,
        mut hash: u64,
        location: Location,
        scope: Option<u32>,
        terms: &[Term; 3],
    ) -> Result<bool> {
        loop {
            if let Some(&old) = self.compact.get(&hash) {
                if self.equal(old, scope, terms)? {
                    return Ok(false);
                }
            } else {
                if self.disk.is_none() && self.reader.memory.options.compact_seen {
                    // Include table slack, control bytes and temporary growth.
                    let next = (self.compact.len() + 1) * 80;
                    if (self.reader.memory.options.workspace_bytes > 0 || next <= 32 << 20)
                        && self.charge.resize(next)
                    {
                        self.compact.insert(hash, location);
                        return Ok(true);
                    }
                }
                // Freeze the memory prefix. Every subsequent probe checks both
                // tiers, including records predating the first spill.
                if self.disk.is_none() {
                    self.disk = Some(Disk::new()?);
                    self.reader.memory.spill();
                }
                let Some(old) = self.disk.as_mut().unwrap().probe(hash, location)? else {
                    self.reader.memory.spilled_row();
                    return Ok(true);
                };
                if self.equal(old, scope, terms)? {
                    return Ok(false);
                }
            }
            hash = hash.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::{Database as GraphDatabase, MemoryOptions};

    #[test]
    fn collisions_never_merge_different_rdf_terms() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for budget in [0, 1] {
            let db = GraphDatabase::local(dir.path())?.with_memory_options(MemoryOptions {
                compact_seen: true,
                workspace_bytes: budget,
                ..Default::default()
            })?;
            db.update(
                "ab",
                "INSERT DATA { <urn:a> <urn:p> <urn:o> . <urn:b> <urn:p> <urn:o> }",
            )?;
            let snapshot = db.snapshot(None)?;
            let rd = &snapshot.reader;
            let parts = [(0, rd.catalog.sections(0).next().unwrap())];
            let view = rd.section(0, parts[0].1);
            let dict = view.dict()?;
            let mut seen = Seen::new(rd, &parts);
            for (s, fresh) in [
                ("<urn:a>", true),
                ("<urn:b>", true),
                ("<urn:b>", false),
                ("<urn:a>", false),
            ] {
                let terms = [s, "<urn:p>", "<urn:o>"];
                let [s, p, o] = terms.map(|v| view.lookup(&dict, v.as_bytes()).unwrap().unwrap());
                assert_eq!(
                    seen.probe(
                        u64::MAX,
                        [0, s, p, o],
                        None,
                        &terms.map(|t| t.parse().unwrap())
                    )?,
                    fresh
                );
            }
        }
        Ok(())
    }
}
