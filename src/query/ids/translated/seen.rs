//! Online set of (subject, object) pairs for one fixed-predicate scan.
use super::{Id, Reader};
use anyhow::Result;
use redb::{Database, Durability, TableDefinition, WriteTransaction};
use std::collections::HashSet;

const PAIRS: TableDefinition<u64, ()> = TableDefinition::new("pairs");
const MEMORY: usize = 8 << 20;
const BATCH: usize = 32_768;

#[derive(Default)]
pub(super) struct Seen {
    memory: HashSet<u64>,
    disk: Option<Spill>,
}

struct Spill {
    active: Option<WriteTransaction>,
    db: Database,
    pending: usize,
}

impl Seen {
    pub(super) fn insert(&mut self, s: Id, o: Id, rd: &Reader) -> Result<bool> {
        let key = u64::from(s.get()) << 32 | u64::from(o.get());
        if self.disk.is_none() {
            // Allow for table slack and control bytes before growing again.
            if self.memory.len() < self.memory.capacity()
                || (self.memory.len() + 1) * 3 * size_of::<u64>() <= MEMORY
            {
                return Ok(self.memory.insert(key));
            }
            self.spill()?;
            rd.stats.borrow_mut().planning.translation_spills += 1;
        }
        self.disk.as_mut().unwrap().insert(key)
    }

    fn spill(&mut self) -> Result<()> {
        let db = Database::builder()
            .set_cache_size(MEMORY)
            .create_file(tempfile::tempfile()?)?;
        let mut disk = Spill {
            active: None,
            db,
            pending: 0,
        };
        for key in std::mem::take(&mut self.memory) {
            disk.insert(key)?;
        }
        self.disk = Some(disk);
        Ok(())
    }
}

impl Spill {
    fn insert(&mut self, key: u64) -> Result<bool> {
        if self.active.is_none() {
            let mut txn = self.db.begin_write()?;
            txn.set_durability(Durability::None)?;
            self.active = Some(txn);
        }
        let fresh = self
            .active
            .as_ref()
            .unwrap()
            .open_table(PAIRS)?
            .insert(key, ())?
            .is_none();
        self.pending += 1;
        if self.pending == BATCH {
            self.active.take().unwrap().commit()?;
            self.pending = 0;
        }
        Ok(fresh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicates_survive_spill_and_batch_boundaries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::tx::Database::local(tmp.path())?;
        let snapshot = db.snapshot(None)?;
        let rd = &snapshot.reader;
        let mut seen = Seen::default();
        let a = Id::new(1).unwrap();
        let b = Id::new(u32::MAX).unwrap();
        assert!(seen.insert(a, b, rd)?);
        assert!(!seen.insert(a, b, rd)?);
        seen.spill()?;
        assert!(!seen.insert(a, b, rd)?);
        assert!(seen.insert(b, a, rd)?);
        for i in 2..=BATCH as u32 {
            assert!(seen.insert(Id::new(i).unwrap(), b, rd)?);
        }
        assert!(!seen.insert(b, a, rd)?);
        assert!(!seen.insert(a, b, rd)?);
        Ok(())
    }
}
