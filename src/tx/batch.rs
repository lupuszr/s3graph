//! Local dictionary for one graph. Only the IDs are repeated per triple.
//! INSERT DATA uses Cow to borrow canonical tokens from the request.
use crate::format::Row;
use anyhow::{Result, ensure};
use std::{collections::HashMap, hash::Hash};

#[derive(Default)]
pub(super) struct Batch<T> {
    ids: HashMap<T, u32>,
    rows: Vec<Row>,
}

impl<T: AsRef<str> + Hash + Ord> Batch<T> {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn push(&mut self, terms: [T; 3]) -> Result<usize> {
        let mut row = [0; 3];
        let mut bytes = size_of::<Row>();
        for (term, slot) in terms.into_iter().zip(&mut row) {
            let len = term.as_ref().len();
            ensure!(len < 65535, "term exceeds dictionary contract");
            let next = u32::try_from(self.ids.len())?;
            *slot = *self.ids.entry(term).or_insert_with(|| {
                bytes += len;
                next
            });
        }
        self.rows.push(row);
        Ok(bytes)
    }

    /// The reverse lookup index requires lexical dictionary order. Sort the
    /// handles once, then translate temporary IDs in place before sorting SPO.
    pub fn finish(self) -> (Vec<T>, Vec<Row>) {
        let mut terms: Vec<_> = self.ids.into_iter().collect();
        terms.sort_unstable();
        let mut remap = vec![0; terms.len()];
        let words = terms
            .into_iter()
            .enumerate()
            .map(|(id, (word, tmp))| {
                remap[tmp as usize] = id as u32;
                word
            })
            .collect();
        let mut rows = self.rows;
        for row in &mut rows {
            *row = row.map(|id| remap[id as usize]);
        }
        rows.sort_unstable();
        rows.dedup();
        (words, rows)
    }
}
