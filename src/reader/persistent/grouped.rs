//! One immutable INSERT can contain many independently encoded sections.
//! Collect only their external filter pages. Write a bounded window before
//! its final SPO so neither the staged RDF nor its running hash needs a rewrite.
use super::*;
use crate::format::{ObjectRange, Pin, Segment};
use bytes::Bytes;

const WINDOW: usize = crate::reader::DEFAULT_RANGE as usize;

#[derive(Default)]
pub(crate) struct FilterGroups {
    pages: Vec<Page>,
    bytes: usize,
}

struct Page {
    segment: usize,
    buckets: usize,
    slot: usize,
    bytes: Bytes,
}

impl FilterGroups {
    pub(crate) fn prepare(
        &mut self,
        previous: &mut [Segment],
        base: usize,
        last: bool,
        (mut dir, data): (Vec<u8>, Vec<u8>),
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        if !data.is_empty() {
            let buckets = (dir.len() - HEADER) / (2 * ENTRY);
            let bytes = Bytes::from(data);
            self.bytes += bytes.len();
            let mut start = 0;
            for (slot, entry) in dir[HEADER..].chunks_exact(ENTRY).enumerate() {
                let end = usize::try_from(u64::from_le_bytes(entry[..8].try_into()?))?;
                self.pages.push(Page {
                    segment: previous.len(),
                    buckets,
                    slot,
                    bytes: bytes.slice(start..end),
                });
                start = end;
            }
            dir[8] = GROUPED;
        }
        if !last && self.bytes < WINDOW {
            return Ok((dir, Vec::new()));
        }
        // Equal bucket counts use the same high hash bits. Keep hits in
        // segment order inside each (role, bucket count, bucket) run.
        self.pages.sort_unstable_by_key(|p| {
            (p.slot / p.buckets, p.buckets, p.slot % p.buckets, p.segment)
        });
        let mut prefix = Vec::with_capacity(std::mem::take(&mut self.bytes));
        for p in self.pages.drain(..) {
            let target = if p.segment == previous.len() {
                &mut dir
            } else {
                &mut previous[p.segment].sections[0].ibf
            };
            let at = HEADER + p.slot * ENTRY;
            target[at..at + 4].copy_from_slice(&u32::try_from(base + prefix.len())?.to_le_bytes());
            target[at + 4..at + 8].copy_from_slice(&u32::try_from(p.bytes.len())?.to_le_bytes());
            prefix.extend_from_slice(&p.bytes);
        }
        Ok((dir, prefix))
    }
}

struct Candidate<'a> {
    hit: Hit,
    dir: Directory<'a>,
    object: ObjectRange,
    keep: bool,
}

#[derive(Default)]
pub(super) struct Probes<'a>(Vec<Candidate<'a>>);

impl<'a> Probes<'a> {
    pub(super) fn push(&mut self, reader: &Reader, hit: Hit, dir: Directory<'a>) -> Result<()> {
        self.0.push(Candidate {
            hit,
            dir,
            object: reader.catalog.range(hit.0, 0, 1)?,
            keep: true,
        });
        Ok(())
    }

    pub(super) fn full(&self) -> bool {
        self.0.len() >= 1024
    }

    pub(super) fn flush(
        &mut self,
        reader: &Reader,
        keys: &[Option<u64>; 2],
        hits: &mut Vec<Hit>,
    ) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        // Do not read object filters for sections ruled out by the subject.
        for (role, &key) in keys.iter().enumerate() {
            if let Some(h) = key {
                self.probe_role(reader, role, h)?;
            }
        }
        hits.extend(self.0.drain(..).filter(|c| c.keep).map(|c| c.hit));
        Ok(())
    }

    fn probe_role(&mut self, reader: &Reader, role: usize, h: u64) -> Result<()> {
        let mut missing = Vec::new();
        for (index, c) in self.0.iter_mut().enumerate().filter(|(_, c)| c.keep) {
            let (start, n, digest) = c.dir.range(role, h);
            ensure!(
                start <= c.object.total && n as u64 <= c.object.total - start,
                "grouped IBF outside object"
            );
            c.keep = false;
            if n == 0 {
                ensure!(digest == &Sha256::digest([])[..], "bad empty IBF digest");
                continue;
            }
            // The immutable directory ordinal and slot identify the pin.
            // Never let a second entry reuse a cached proof by aliasing its offset.
            let slot = role * c.dir.buckets + bucket(h, c.dir.buckets);
            let key = (c.hit.2, slot as u64, n as u32 | 0xc000_0000);
            if let Some(bytes) = reader.cache.borrow_mut().get(key) {
                reader.record(|m| m.ibf_page_hits += 1);
                probe(&bytes, 1, h, |_| c.keep = true)?;
            } else {
                let pin = Pin(start, n as u32, n as u32, digest.try_into()?);
                missing.push((index, key, pin));
            }
        }
        let mut rest = missing.as_slice();
        while let Some((index, _, pin)) = rest.first() {
            let mut range = self.0[*index].object;
            range.start = pin.0;
            range.end = pin.end()?;
            let mut count = 1;
            for (i, _, next) in &rest[1..] {
                if self.0[*i].object.id != range.id
                    || range.end != next.0
                    || next.end()? - range.start
                        > reader
                            .policy
                            .max_range_bytes
                            .min(crate::reader::PREFETCH_BYTES)
                {
                    break;
                }
                range.end = next.end()?;
                count += 1;
            }
            reader.check_cancelled()?;
            let len = usize::try_from(range.end - range.start)?;
            // Subject pruning can reduce a previous object run to just
            // one page. Borrow that page without retaining its parent twice.
            let cached = if role == 1 && count < self.0.len() {
                reader.source.cached_subrange(
                    &crate::format::object(range.id),
                    range.start,
                    len,
                    range.total,
                )
            } else {
                None
            };
            let borrowed = cached.is_some();
            let data = match cached {
                Some(range) => range,
                None => {
                    reader.account(Some(range.id), len)?;
                    Reader::fetch(&*reader.source, range)?
                }
            };
            let mut slices = Vec::with_capacity(count);
            for (i, key, page) in &rest[..count] {
                let bytes = data.verified_slice((page.0 - range.start) as usize, page)?;
                let c = &mut self.0[*i];
                probe(&bytes, 1, h, |_| c.keep = true)?;
                slices.push((*key, bytes));
            }
            reader.record(|m| {
                if borrowed {
                    m.ibf_page_hits += count as u64;
                    return;
                }
                m.ibf_page_reads += 1;
                m.ibf_page_bytes += len as u64;
                m.ibf_batches += u64::from(count > 1);
                m.segments
                    .extend(rest[..count].iter().map(|(i, _, _)| self.0[*i].hit.0));
            });
            if !borrowed {
                reader.cache.borrow_mut().put_shared(len, slices);
            }
            rest = &rest[count..];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Section;

    #[test]
    fn grouped_windows_preserve_every_role_and_hash_bucket() -> Result<()> {
        // 32,769 rows force two buckets per role and several windows.
        let words: Vec<_> = (0..32769).map(|i| format!("<urn:{i:05}>")).collect();
        let rows: Vec<_> = (0..32769).map(|i| [i, 0, 32768 - i]).collect();
        let (dir, prefix) = local(&words, &rows)?;
        let mut filters = FilterGroups::default();
        let mut segments = vec![];
        let mut blob = Vec::new();
        let mut windows = 0;
        for i in 0..30 {
            let (ibf, data) = filters.prepare(
                &mut segments,
                blob.len(),
                i == 29,
                (dir.clone(), prefix.clone()),
            )?;
            windows += usize::from(!data.is_empty());
            blob.extend(data);
            blob.push(0); // stand-in for the segment's RDF bytes
            let mut section = Section {
                ibf,
                start: 0,
                root: Pin(0, 1, 1, [i; 32]),
                indexes: std::array::from_fn(|_| Pin(0, 1, 1, [i; 32])),
                triples: rows.len() as u64,
                predicates: vec![],
                subjects: None,
                objects: vec![],
            };
            seal(&mut section);
            segments.push(Segment {
                graph_id: Some(0),
                placement: None,
                bytes: 1,
                sections: vec![section],
            });
        }
        assert!(windows >= 3);
        assert_eq!(blob.len(), (prefix.len() + 1) * segments.len());
        for segment in &segments {
            let section = &segment.sections[0];
            let pages = Directory::local(section.into(), None)?;
            assert_eq!(pages.buckets, 2);
            let mut off = 0;
            for role in 0..2 {
                for h in [0, u64::MAX] {
                    let (start, len, pin) = pages.range(role, h);
                    let bytes = &blob[start as usize..][..len];
                    assert_eq!(bytes, &prefix[off..off + len]);
                    assert_eq!(&Sha256::digest(bytes)[..], pin);
                    off += len;
                }
            }
            assert_eq!(off, prefix.len());
        }
        Ok(())
    }
}
