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
            ensure!(len < 65535, super::RequestError::TermTooLong);
            let next = u32::try_from(self.ids.len())?;
            *slot = *self.ids.entry(term).or_insert_with(|| {
                bytes += len;
                next
            });
        }
        self.rows.push(row);
        Ok(bytes)
    }

    /// Translate each distinct local ID once, then filter in that ID space.
    /// Keep the translated rows to seed the next cache entry without a GET.
    pub(super) fn filter(
        &mut self,
        mut intern: impl FnMut(&[u8]) -> Option<u32>,
        visible: &std::collections::HashSet<Row>,
    ) -> Option<Vec<Row>> {
        let mut ids = vec![0; self.ids.len()];
        for (word, &id) in &self.ids {
            ids[id as usize] = intern(word.as_ref().as_bytes())?;
        }
        let len = self.len();
        let mut staged = Vec::new();
        self.rows.retain(|row| {
            let key = row.map(|i| ids[i as usize]);
            if visible.contains(&key) {
                return false;
            }
            staged.push(key);
            true
        });
        if self.len() != len && !self.rows.is_empty() {
            self.prune(&mut ids);
        }
        Some(staged)
    }

    fn prune(&mut self, ids: &mut [u32]) {
        // Drop terms used solely by removed rows and restore dense IDs.
        ids.fill(u32::MAX);
        let mut next = 0;
        for id in self.rows.iter_mut().flatten() {
            let slot = &mut ids[*id as usize];
            if *slot == u32::MAX {
                *slot = next;
                next += 1;
            }
            *id = *slot;
        }
        self.ids.retain(|_, id| {
            *id = ids[*id as usize];
            *id != u32::MAX
        });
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

impl Batch<String> {
    /// Incoming frames can be dropped immediately. Only previously unseen
    /// terms are copied from borrowed parser tokens into this batch.
    pub(super) fn push_tokens(&mut self, words: [std::borrow::Cow<'_, str>; 3]) -> Result<usize> {
        let mut row = [0; 3];
        let mut bytes = size_of::<Row>();
        for (word, id) in words.into_iter().zip(&mut row) {
            if let Some(&known) = self.ids.get(word.as_ref()) {
                *id = known;
            } else {
                ensure!(word.len() < 65535, super::RequestError::TermTooLong);
                *id = self.ids.len().try_into()?;
                bytes += word.len() + 48;
                self.ids.insert(word.into_owned(), *id);
            }
        }
        self.rows.push(row);
        Ok(bytes)
    }

    pub(super) fn from_sorted(terms: Vec<String>, rows: Vec<Row>) -> Self {
        Self {
            ids: terms
                .into_iter()
                .enumerate()
                .map(|(i, t)| (t, i as u32))
                .collect(),
            rows,
        }
    }

    pub(super) fn from_visible(
        terms: HashMap<Box<[u8]>, u32>,
        rows: std::collections::HashSet<Row>,
    ) -> Result<Self> {
        let mut remap = vec![0; terms.len()];
        let mut batch = Self {
            ids: terms
                .into_iter()
                .map(|(term, id)| Ok((String::from_utf8(term.into_vec())?, id)))
                .collect::<Result<_>>()?,
            rows: rows.into_iter().collect(),
        };
        batch.prune(&mut remap);
        Ok(batch)
    }
}
