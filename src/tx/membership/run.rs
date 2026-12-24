//! A private section owns the ID rows left by the index writer. Its lifetime
//! can outlast the caller's &str and includes retries after a lost HEAD CAS.
use crate::format::Row;
use anyhow::{Result, ensure};
use bytes::Bytes;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, hash_map::RandomState},
    hash::BuildHasher,
    sync::OnceLock,
};

const COMPRESSED: u32 = 1 << 31;
const LONG: usize = 1024;

// Each candidate costs two u32s, with the section implicit in the owning run.
// A fingerprint is only a search hint. It never decides RDF equality.
pub(super) fn fingerprint(state: &RandomState, words: [&[u8]; 3]) -> u32 {
    state.hash_one(words) as u32
}

pub(super) struct Run {
    stamp: u64,
    rows: Vec<Row>,
    candidates: OnceLock<Vec<[u32; 2]>>,
    offsets: Vec<u32>,
    data: Vec<u8>,
}

impl Run {
    pub(super) fn build<T: AsRef<str>>(
        stamp: u64,
        terms: &[T],
        rows: &mut Vec<Row>,
        limit: usize,
    ) -> Result<Option<Self>> {
        // write_sorted ends with OSP order but all rows are back in SPO orientation.
        if !rows.is_sorted() {
            rows.sort_unstable();
        }
        let fixed = size_of::<Self>()
            + rows.capacity() * size_of::<Row>()
            + rows.len() * 8
            + (terms.len() + 1) * 4;
        if fixed > limit {
            return Ok(None);
        }
        let mut data = Vec::new();
        let mut offsets = Vec::with_capacity(terms.len() + 1);
        let mut encoder = None;
        let mut scratch = Vec::new();
        for term in terms {
            let word = term.as_ref().as_bytes();
            let mut encoded = word;
            let mut offset = data.len() as u32;
            if word.len() >= LONG {
                if encoder.is_none() {
                    encoder = Some(zstd::bulk::Compressor::new(1)?);
                }
                scratch.resize(zstd::zstd_safe::compress_bound(word.len()), 0);
                let n = encoder
                    .as_mut()
                    .unwrap()
                    .compress_to_buffer(word, &mut scratch[..])?;
                if n < word.len() {
                    encoded = &scratch[..n];
                    offset |= COMPRESSED;
                }
            }
            if fixed + data.len() + encoded.len() > limit {
                return Ok(None);
            }
            offsets.push(offset);
            data.extend_from_slice(encoded);
        }
        offsets.push(data.len() as u32);
        data.shrink_to_fit();
        Ok(Some(Self {
            stamp,
            rows: std::mem::take(rows),
            candidates: OnceLock::new(),
            offsets,
            data,
        }))
    }

    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.rows.capacity() * size_of::<Row>()
            + self.rows.len() * 8 // Reserve space even before the first probe.
            + self.offsets.capacity() * 4
            + self.data.capacity()
    }

    fn word(&self, id: u32) -> Result<std::borrow::Cow<'_, [u8]>> {
        let i = id as usize;
        let start = self.offsets[i];
        let bytes = &self.data
            [(start & !COMPRESSED) as usize..(self.offsets[i + 1] & !COMPRESSED) as usize];
        if start & COMPRESSED == 0 {
            return Ok(bytes.into());
        }
        let len = crate::frames::decoded_len(bytes)?;
        ensure!(len < u16::MAX as usize);
        Ok(zstd::bulk::decompress(bytes, len)?.into())
    }

    // The usual one-request transaction never probes its own writes. Only
    // build this index when a later batch touches the same private graph.
    fn candidates(&self, state: &RandomState) -> Result<&[[u32; 2]]> {
        if let Some(v) = self.candidates.get() {
            return Ok(v);
        }
        let mut entries = Vec::with_capacity(self.rows.len());
        for (i, &[s, p, o]) in self.rows.iter().enumerate() {
            let hash = fingerprint(state, [&self.word(s)?, &self.word(p)?, &self.word(o)?]);
            entries.push([hash, i as u32]);
        }
        entries.sort_unstable();
        Ok(self.candidates.get_or_init(|| entries))
    }

    pub(super) fn lookup(
        &self,
        state: &RandomState,
        hash: u32,
        words: [&[u8]; 3],
    ) -> Result<Option<u64>> {
        let candidates = self.candidates(state)?;
        let first = candidates.partition_point(|item| item[0] < hash);
        'candidate: for &[h, i] in &candidates[first..] {
            if h != hash {
                break;
            }
            for (id, word) in self.rows[i as usize].into_iter().zip(words) {
                if self.word(id)?.as_ref() != word {
                    continue 'candidate;
                }
            }
            return Ok(Some(self.stamp));
        }
        Ok(None)
    }

    fn key(&self, i: usize) -> Result<Bytes> {
        let [s, p, o] = self.rows[i];
        Ok(super::key([&self.word(s)?, &self.word(p)?, &self.word(o)?]))
    }
}

/// Merge in lexical order with one current key per section. Comparing IDs
/// across sections would conflate unrelated terms. A stamp breaks ties.
pub(super) struct Merge<'a> {
    runs: &'a [Run],
    heap: BinaryHeap<Reverse<(Bytes, usize, usize)>>,
}

impl<'a> Merge<'a> {
    pub(super) fn new(runs: &'a [Run]) -> Result<Self> {
        let mut heap = BinaryHeap::new();
        for (i, r) in runs.iter().enumerate() {
            heap.push(Reverse((r.key(0)?, i, 0)));
        }
        Ok(Self { runs, heap })
    }
    pub(super) fn next(&mut self) -> Result<Option<(Bytes, u64)>> {
        let Some(Reverse((key, mut run, mut i))) = self.heap.pop() else {
            return Ok(None);
        };
        let mut stamp = 0;
        loop {
            let r = &self.runs[run];
            stamp = stamp.max(r.stamp);
            if i + 1 < r.rows.len() {
                self.heap.push(Reverse((r.key(i + 1)?, run, i + 1)));
            }
            if self.heap.peek().is_none_or(|Reverse((k, _, _))| k != &key) {
                break;
            }
            let Reverse((_, j, k)) = self.heap.pop().unwrap();
            (run, i) = (j, k);
        }
        Ok(Some((key, stamp)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collisions_require_all_three_terms_even_with_long_objects() -> Result<()> {
        let words = [
            "<a>".to_owned(),
            "<b>".to_owned(),
            "<p>".to_owned(),
            "z".repeat(50_000),
        ];
        let state = RandomState::new();
        let r = Run::build(
            3,
            &words,
            &mut vec![[0, 2, 1], [1, 2, 3]],
            super::super::MEMORY,
        )?
        .unwrap();
        assert!(r.candidates.set(vec![[7, 0], [7, 1]]).is_ok());
        assert_eq!(r.lookup(&state, 7, [b"<a>", b"<p>", b"<b>"])?, Some(3));
        assert_eq!(
            r.lookup(&state, 7, [b"<b>", b"<p>", words[3].as_bytes()])?,
            Some(3)
        );
        assert_eq!(r.lookup(&state, 7, [b"<b>", b"<p>", b"<b>"])?, None);
        assert_eq!(r.lookup(&state, 7, [b"<a>", b"<q>", b"<b>"])?, None);
        assert_eq!(
            r.lookup(&state, 7, [b"<b>", b"<p>", &words[3].as_bytes()[..49_999]])?,
            None
        );
        Ok(())
    }
}
