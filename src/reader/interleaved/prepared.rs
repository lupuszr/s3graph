//! An immutable cache of the three transposed role banks. Trust the digest
//! separately, just as for the original section filters. Only the directory
//! and lane numbers are materialized on open. The bit planes borrow Bytes.
use super::*;
use std::io::Write;

const MAGIC: &[u8; 8] = b"S3IBFR01";

fn layout(slots: &[Slot]) -> [u8; 32] {
    let mut digest = Sha256::new();
    for slot in slots {
        digest.update((slot.segment as u64).to_le_bytes());
        digest.update((slot.section as u64).to_le_bytes());
        digest.update(slot.dictionary);
        digest.update(slot.spo);
    }
    digest.finalize().into()
}

fn write_groups<T: Words>(
    roles: &[Vec<Planes<T>>; 3],
    mut emit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut buf = Vec::with_capacity(64 * 1024);
    for groups in roles {
        emit(&u32::try_from(groups.len())?.to_le_bytes())?;
        for g in groups {
            let lanes = g.ordinals.len();
            emit(&[u8::try_from(lanes)?])?;
            emit(&u32::try_from(g.bits.len_words() / lanes)?.to_le_bytes())?;
            for &i in &g.ordinals {
                emit(&u32::try_from(i)?.to_le_bytes())?;
            }
            for i in 0..g.bits.len_words() {
                buf.extend(g.bits.word(i).to_le_bytes());
                if buf.len() == 64 * 1024 {
                    emit(&buf)?;
                    buf.clear();
                }
            }
            if !buf.is_empty() {
                emit(&buf)?;
                buf.clear();
            }
        }
    }
    Ok(())
}

impl Interleaved {
    /// Write a complete cache without constructing a second copy of the bank.
    /// Retain the returned SHA-256 in trusted metadata after flushing the file.
    pub fn write_prepared(&self, mut out: impl Write) -> Result<[u8; 32]> {
        let mut digest = Sha256::new();
        let mut emit = |bytes: &[u8]| -> Result<()> {
            out.write_all(bytes)?;
            digest.update(bytes);
            Ok(())
        };
        emit(MAGIC)?;
        emit(&DictionaryFilter::hash(b"IBF").to_le_bytes())?;
        emit(&layout(&self.slots))?;
        emit(&u32::try_from(self.slots.len())?.to_le_bytes())?;
        match &self.roles {
            Bank::Built(groups) => write_groups(groups, emit)?,
            Bank::Prepared(groups) => write_groups(groups, emit)?,
        }
        Ok(digest.finalize().into())
    }

    /// Open a caller-pinned cache. The byte budget covers the retained bit
    /// planes, exactly as in build(). The data owner must keep the bytes stable.
    pub fn from_prepared(rd: &Reader, bytes: Bytes, pin: [u8; 32], budget: usize) -> Result<Self> {
        let mut slots = vec![];
        for segment in 0..rd.catalog.segment_count() {
            for (section, s) in rd.catalog.sections(segment).enumerate() {
                slots.push(Slot {
                    segment,
                    section,
                    dictionary: s.root().3,
                    spo: s.index(0).3,
                });
            }
        }
        Self::parse(slots, bytes, pin, budget)
    }

    fn parse(slots: Vec<Slot>, bytes: Bytes, pin: [u8; 32], budget: usize) -> Result<Self> {
        fn number(buf: &mut &[u8]) -> Result<usize> {
            Ok(u32::from_le_bytes(take(buf)?) as usize)
        }
        let mut input = bytes.as_ref();
        ensure!(take::<8>(&mut input)? == *MAGIC, "wrong IBF cache version");
        ensure!(
            take::<8>(&mut input)? == DictionaryFilter::hash(b"IBF").to_le_bytes(),
            "different IBF hash"
        );
        ensure!(
            take::<32>(&mut input)? == layout(&slots) && number(&mut input)? == slots.len(),
            "IBF snapshot mismatch"
        );
        // At most one 5-byte group header and one 4-byte ordinal per slot per role.
        let limit = budget
            .saturating_add(64)
            .saturating_add(slots.len().saturating_mul(27));
        ensure!(
            bytes.len() <= limit && <[u8; 32]>::from(Sha256::digest(bytes.as_ref())) == pin,
            "invalid IBF digest or size"
        );
        let mut roles: [Vec<Planes<Bytes>>; 3] = Default::default();
        let mut used = 0usize;
        for groups in &mut roles {
            let mut seen = vec![false; slots.len()];
            let n = number(&mut input)?;
            ensure!(n <= slots.len(), "invalid IBF group count");
            for _ in 0..n {
                let lanes = usize::from(take::<1>(&mut input)?[0]);
                let width = number(&mut input)?;
                ensure!(
                    lanes.is_power_of_two() && lanes <= 64 && width > 0,
                    "invalid IBF dimensions"
                );
                let len = width
                    .checked_mul(lanes * 8)
                    .context("oversized IBF group")?;
                used = used.checked_add(len).context("IBF size overflow")?;
                ensure!(
                    used <= budget && len <= usize::MAX / 8,
                    "IBF bit budget exceeded"
                );
                let mut ordinals = Vec::with_capacity(lanes);
                for _ in 0..lanes {
                    let i = number(&mut input)?;
                    let flag = seen.get_mut(i).context("invalid IBF ordinal")?;
                    ensure!(!*flag, "duplicate IBF lane");
                    *flag = true;
                    ordinals.push(i);
                }
                let start = bytes.len() - input.len();
                input = input.get(len..).context("truncated IBF planes")?;
                groups.push(Planes {
                    ordinals,
                    bits: bytes.slice(start..start + len),
                });
            }
            ensure!(seen.iter().all(|&ok| ok), "missing IBF lane");
        }
        ensure!(input.is_empty(), "trailing IBF bytes");
        Ok(Self {
            slots,
            roles: Bank::Prepared(roles),
            bytes: used,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn build(n: usize) -> Interleaved {
        let mut bytes = 0;
        let roles = std::array::from_fn(|role| {
            let mut groups = vec![];
            let mut i = 0;
            while i < n {
                let lanes = 1usize << (n - i).min(64).ilog2();
                let columns: Vec<_> = (i..i + lanes)
                    .map(|j| {
                        let words = 2 + role;
                        let mut v = vec![0; words];
                        for p in positions(
                            DictionaryFilter::hash(format!("t-{j}").as_bytes()),
                            words * 64,
                        ) {
                            v[p / 64] |= 1 << (p % 64);
                        }
                        bytes += words * 8;
                        (j, v)
                    })
                    .collect();
                groups.push(Planes::transpose(&columns));
                i += lanes;
            }
            groups
        });
        Interleaved {
            slots: slots(n),
            roles: Bank::Built(roles),
            bytes,
        }
    }
    fn slots(n: usize) -> Vec<Slot> {
        (0..n)
            .map(|i| Slot {
                segment: i / 3,
                section: i % 3,
                dictionary: [i as u8; 32],
                spo: [9; 32],
            })
            .collect()
    }
    #[test]
    fn prepared_borrows_unaligned_words_and_matches_all_roles_and_tails() -> Result<()> {
        for n in [0, 1, 2, 3, 5, 16, 63, 64, 65, 127, 129] {
            let reference = build(n);
            let mut data = vec![0];
            let sha = reference.write_prepared(&mut data)?;
            let data = Bytes::from(data).slice(1..);
            let mapped = Interleaved::parse(slots(n), data.clone(), sha, reference.bytes())?;
            let Bank::Prepared(groups) = &mapped.roles else {
                panic!()
            };
            let mut metadata = 64;
            for role in groups {
                for g in role {
                    metadata += 5 + 4 * g.ordinals.len();
                    assert!(data.as_ptr_range().contains(&g.bits.as_ptr()));
                }
            }
            assert_eq!(data.len(), metadata + reference.bytes());
            let mut again = vec![];
            assert_eq!(mapped.write_prepared(&mut again)?, sha);
            assert_eq!(again, data);
            for i in 0..n + 12 {
                for subset in 0..8 {
                    let pat =
                        std::array::from_fn(|k| (subset & (1 << k) != 0).then(|| format!("t-{i}")));
                    let a = reference.candidates(&pat);
                    assert_eq!(mapped.candidates(&pat), a);
                    if i < n && subset != 0 {
                        assert!(a.unwrap().contains(&(i / 3, i % 3, i)));
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn prepared_rejects_damaged_or_incomplete_coverage_even_with_valid_digest() -> Result<()> {
        let reference = build(2);
        let mut data = vec![];
        let pin = reference.write_prepared(&mut data)?;
        let bad = |b: &[u8]| {
            Interleaved::parse(
                slots(2),
                Bytes::copy_from_slice(b),
                Sha256::digest(b).into(),
                1 << 20,
            )
            .is_err()
        };
        for end in 0..data.len() {
            assert!(bad(&data[..end]));
        }
        let mut surplus = data.clone();
        surplus.push(0);
        assert!(bad(&surplus));
        for (pos, value) in [
            (0, 0),
            (8, 32),
            (16, 51),
            (48, 1),
            (52, 3),
            (56, 3),
            (56, 0),
            (57, 0),
            (61, 2),
            (65, 0),
        ] {
            let mut altered = data.clone();
            altered[pos] = value;
            assert!(bad(&altered), "{pos}/{value}");
        }
        assert!(
            Interleaved::parse(slots(2), data.clone().into(), pin, reference.bytes() - 1).is_err()
        );
        let mut swapped = slots(2);
        swapped.swap(0, 1);
        assert!(Interleaved::parse(swapped, data.clone().into(), pin, 1 << 20).is_err());
        *data.last_mut().unwrap() ^= 1;
        assert!(Interleaved::parse(slots(2), data.into(), pin, 1 << 20).is_err());
        Ok(())
    }
}
