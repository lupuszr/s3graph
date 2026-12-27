//! Private, digest-pinned scratch for repeated experiments on the same snapshot.
//! Every posting owns a contiguous range of pages in wire order.
use super::*;

impl EntityIndex {
    #[doc(hidden)]
    pub fn prepared_bytes(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend(b"S3ENT001");
        out.extend(self.snapshot);
        fn count(out: &mut Vec<u8>, n: usize) -> Result<()> {
            out.extend(u32::try_from(n)?.to_le_bytes());
            Ok(())
        }
        count(&mut out, self.keys.len())?;
        for e in &self.keys {
            count(&mut out, e.key.len())?;
            out.extend(e.key.as_bytes());
            for list in &e.lists {
                count(&mut out, list.len())?;
                for p in list {
                    for v in [p.segment, p.section, p.ordinal, p.id, p.end - p.first] {
                        out.extend(v.to_le_bytes());
                    }
                    for page in &self.pages[p.first as usize..p.end as usize] {
                        for v in page.first {
                            out.extend(v.to_le_bytes());
                        }
                        page.pin.write(&mut out)?;
                    }
                }
            }
        }
        Ok(out)
    }
}

impl EntityIndex {
    /// Load only a caller-trusted scratch digest. The index is scoped to this
    /// immutable snapshot. A miss for an unknown name retains the ordinary path.
    #[doc(hidden)]
    pub fn from_prepared(
        rd: &Reader,
        mut data: &[u8],
        pin: [u8; 32],
        budget: usize,
    ) -> Result<Self> {
        ensure!(
            data.len() <= budget && <[u8; 32]>::from(Sha256::digest(data)) == pin,
            "wrong prepared index digest"
        );
        ensure!(take::<8>(&mut data)? == *b"S3ENT001", "bad prepared index");
        let snapshot = take(&mut data)?;
        ensure!(snapshot == fingerprint(rd), "wrong prepared index snapshot");
        fn word(r: &mut &[u8]) -> Result<u32> {
            Ok(u32::from_le_bytes(take(r)?))
        }
        let slots: Vec<_> = (0..rd.catalog.segment_count())
            .flat_map(|i| {
                rd.catalog
                    .sections(i)
                    .enumerate()
                    .map(move |(j, s)| (i, j, s))
            })
            .collect();
        let mut used = 0usize;
        let mut charge = |n: usize| -> Result<()> {
            used = used.saturating_add(n);
            ensure!(used <= budget, "prepared index budget exceeded");
            Ok(())
        };
        let count = word(&mut data)? as usize;
        ensure!(count <= data.len() / 12);
        charge(count.saturating_mul(size_of::<Entity>()))?;
        let mut keys = Vec::<Entity>::with_capacity(count);
        let mut pages = Vec::<Entry>::new();
        for _ in 0..count {
            let len = word(&mut data)? as usize;
            charge(len)?;
            let (bytes, rest) = data.split_at_checked(len).context("truncated name")?;
            data = rest;
            let key = std::str::from_utf8(bytes)?;
            ensure!(
                key.parse::<NamedNode>().is_ok() && keys.last().is_none_or(|k| &*k.key < key),
                "invalid entity order"
            );
            let mut entity = Entity {
                key: key.into(),
                lists: Default::default(),
            };
            for (side, list) in entity.lists.iter_mut().enumerate() {
                let count = word(&mut data)? as usize;
                ensure!(count <= slots.len() && count <= data.len() / 80);
                charge(count.saturating_mul(size_of::<Posting>()))?;
                list.reserve_exact(count);
                for _ in 0..count {
                    let segment = word(&mut data)?;
                    let section = word(&mut data)?;
                    let ordinal = word(&mut data)?;
                    let id = word(&mut data)?;
                    let n = word(&mut data)? as usize;
                    let &(i, j, s) = slots.get(ordinal as usize).context("bad ordinal")?;
                    ensure!(
                        (segment as usize, section as usize) == (i, j)
                            && list.last().is_none_or(|p| p.ordinal < ordinal)
                    );
                    ensure!(n > 0 && n <= data.len() / 60);
                    charge(n.saturating_mul(size_of::<Entry>()))?;
                    let first = pages.len().try_into()?;
                    let mut last = None;
                    let mut lo = if side == 0 {
                        s.start
                    } else {
                        s.index(1).end()?
                    };
                    for _ in 0..n {
                        let row = pack::row(&take::<12>(&mut data)?);
                        let pin = Pin::read(&mut data)?;
                        pin.check_metadata(lo, s.index(2 * side).0)?;
                        ensure!(
                            pin.2 as usize <= ROWS * 12
                                && pin.2 % 12 == 0
                                && pin.1 <= pin.2
                                && row[0] <= id
                                && last.is_none_or(|v| v < row),
                            "invalid prepared page"
                        );
                        lo = pin.end()?;
                        last = Some(row);
                        pages.push(Entry { first: row, pin });
                    }
                    list.push(Posting {
                        segment,
                        section,
                        ordinal,
                        id,
                        start: s.start,
                        first,
                        end: pages.len().try_into()?,
                    });
                }
            }
            keys.push(entity);
        }
        ensure!(data.is_empty(), "trailing bytes");
        pages.shrink_to_fit();
        let index = Self {
            keys,
            pages,
            inventory: None,
            snapshot,
        };
        ensure!(index.bytes() <= budget);
        Ok(index)
    }
}

impl EntityIndex {
    pub fn terms(&self) -> usize {
        self.keys.len()
    }
}
