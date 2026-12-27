//! Role-aware negative probes. Only verified, complete scans can produce a
//! filter. A match is never evidence of membership and still needs RDF lookup.
use super::*;
use sha2::{Digest, Sha256};

mod prepared;

const HASHES: usize = 7;

pub(super) fn positions(hash: u64, width: usize) -> [usize; HASHES] {
    let step = hash.rotate_left(32) | 1;
    std::array::from_fn(|i| {
        let h = hash.wrapping_add((i as u64).wrapping_mul(step));
        ((h as u128 * width as u128) >> 64) as usize
    })
}

// Quantize widths so sections with similar cardinalities can share bit planes.
pub(super) fn words(count: usize) -> usize {
    let n = (count * 10).div_ceil(64).max(1);
    n.next_multiple_of((n.next_power_of_two() / 32).max(1))
}

/// Scratch representation before transposition. Bound to both the SPO root
/// and the dictionary. Masks can only remove rows and cannot invalidate a miss.
pub struct SectionFilters {
    dictionary: Arc<DictionaryFilter>,
    spo: [u8; 32],
    roles: [Vec<u64>; 3],
}

impl View<'_> {
    pub(super) fn role_flags(&self, terms: usize) -> Result<Vec<u8>> {
        let mut seen = vec![0u8; terms];
        let mut previous = None;
        let mut count = 0;
        let leaves = self.leaves(0, [0; 3], [u32::MAX; 3])?;
        for group in leaves.chunks(64) {
            self.rd.check_cancelled()?;
            self.gather(
                &group.iter().map(|e| &e.pin).collect::<Vec<_>>(),
                Kind::Index,
            )?;
            for leaf in group {
                let data = self.page(&leaf.pin, Kind::Index)?;
                ensure!(data.len() >= 12 && pack::row(&data[..12]) == leaf.first);
                for row in data.chunks_exact(12) {
                    let ids = pack::row(row);
                    ensure!(previous.is_none_or(|prev| prev < ids), "unordered SPO page");
                    for (role, id) in ids.into_iter().enumerate() {
                        *seen.get_mut(id as usize).context("invalid SPO ID")? |= 1 << role;
                    }
                    previous = Some(ids);
                    count += 1;
                }
            }
        }
        ensure!(count == self.s.triples, "incomplete SPO scan");
        Ok(seen)
    }
    /// Build filters from all physical triples, including any deleted rows.
    pub fn section_filters(&self) -> Result<SectionFilters> {
        let mut hashes = Vec::new();
        let dictionary = self.scan_hashed(|_, hash| {
            hashes.push(hash);
            Ok(())
        })?;
        let seen = self.role_flags(hashes.len())?;
        let roles = std::array::from_fn(|role| {
            let mask = 1 << role;
            let n = seen.iter().filter(|&&v| v & mask != 0).count();
            let mut bits = vec![0u64; words(n)];
            for (&v, &hash) in seen.iter().zip(&hashes) {
                if v & mask != 0 {
                    for bit in positions(hash, bits.len() * 64) {
                        bits[bit / 64] |= 1 << (bit % 64);
                    }
                }
            }
            bits
        });
        Ok(SectionFilters {
            dictionary: Arc::new(dictionary),
            spo: self.s.index(0).3,
            roles,
        })
    }
}

impl SectionFilters {
    pub(super) fn uncovered(s: SectionRef<'_>) -> Self {
        Self {
            dictionary: Arc::new(DictionaryFilter {
                root: s.root().3,
                bits: vec![u64::MAX],
            }),
            spo: s.index(0).3,
            roles: std::array::from_fn(|_| vec![u64::MAX]),
        }
    }
    /// Local, same-build scratch only. Keep the SHA-256 pin with trusted
    /// metadata, separately from these bytes. Not part of the RDF wire format.
    pub fn scratch(&self) -> (Vec<u8>, [u8; 32]) {
        let mut out = b"S3IBF001".to_vec();
        out.extend(DictionaryFilter::hash(b"IBF").to_le_bytes());
        out.extend(self.dictionary.root);
        out.extend(self.spo);
        for bits in std::iter::once(&self.dictionary.bits).chain(&self.roles) {
            out.extend((bits.len() as u64).to_le_bytes());
            out.extend(bits.iter().flat_map(|v| v.to_le_bytes()));
        }
        let digest = Sha256::digest(&out).into();
        (out, digest)
    }

    /// The caller must authenticate the pin from the original verified scan.
    pub fn from_scratch(mut data: &[u8], pin: [u8; 32]) -> Result<Self> {
        ensure!(
            <[u8; 32]>::from(Sha256::digest(data)) == pin,
            "invalid filter pin"
        );
        ensure!(data.len() >= 80 && &data[..8] == b"S3IBF001");
        ensure!(data[8..16] == DictionaryFilter::hash(b"IBF").to_le_bytes());
        let root = data[16..48].try_into()?;
        let spo = data[48..80].try_into()?;
        data = &data[80..];
        let mut read = || -> Result<Vec<u64>> {
            let (n, rest) = data.split_at_checked(8).context("missing filter length")?;
            let n = usize::try_from(u64::from_le_bytes(n.try_into()?))?;
            ensure!(n > 0 && n <= rest.len() / 8);
            let (words, tail) = rest.split_at(n * 8);
            data = tail;
            Ok(words
                .chunks_exact(8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                .collect())
        };
        let dictionary = DictionaryFilter {
            root,
            bits: read()?,
        };
        let roles = [read()?, read()?, read()?];
        ensure!(data.is_empty());
        Ok(Self {
            dictionary: Arc::new(dictionary),
            spo,
            roles,
        })
    }

    /// Retain the legacy negative filter separately for controlled replays.
    pub fn dictionary(&self) -> Arc<DictionaryFilter> {
        self.dictionary.clone()
    }
}

use std::{collections::BTreeMap, sync::Arc};

// Pack 1, 2, 4, ..., 64 equal-width filters in a group. Every bit position
// occupies exactly one lane per section, including the final partial group.
pub(super) struct Planes<T = Vec<u64>> {
    ordinals: Vec<usize>,
    pub(super) bits: T,
}
impl Planes {
    pub(super) fn transpose(columns: &[(usize, Vec<u64>)]) -> Self {
        let lanes = columns.len();
        debug_assert!(lanes.is_power_of_two() && lanes <= 64);
        let mut bits = vec![0; columns[0].1.len() * lanes];
        for (lane, (_, col)) in columns.iter().enumerate() {
            for (i, &word) in col.iter().enumerate() {
                let mut w = word;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize * lanes + lane;
                    bits[i * lanes + bit / 64] |= 1u64 << (bit % 64);
                    w &= w - 1;
                }
            }
        }
        Self {
            ordinals: columns.iter().map(|c| c.0).collect(),
            bits,
        }
    }
}
pub(super) trait Words {
    fn len_words(&self) -> usize;
    fn word(&self, index: usize) -> u64;
}
impl Words for Vec<u64> {
    fn len_words(&self) -> usize {
        self.len()
    }
    fn word(&self, index: usize) -> u64 {
        self[index]
    }
}
impl Words for Bytes {
    fn len_words(&self) -> usize {
        self.len() / 8
    }
    fn word(&self, index: usize) -> u64 {
        let start = index * 8;
        u64::from_le_bytes(self[start..start + 8].try_into().unwrap())
    }
}
impl<T: Words> Planes<T> {
    fn lookup(&self, hash: u64, out: &mut Vec<usize>) {
        let lanes = self.ordinals.len();
        let mut mask = u64::MAX >> (64 - lanes);
        for pos in positions(hash, self.bits.len_words() / lanes * 64) {
            let offset = pos * lanes;
            mask &= self.bits.word(offset / 64) >> (offset % 64);
            if mask == 0 {
                return;
            }
        }
        while mask != 0 {
            out.push(self.ordinals[mask.trailing_zeros() as usize]);
            mask &= mask - 1;
        }
    }
}

struct Slot {
    segment: usize,
    section: usize,
    dictionary: [u8; 32],
    spo: [u8; 32],
}

enum Bank {
    Built([Vec<Planes>; 3]),
    Prepared([Vec<Planes<Bytes>>; 3]),
}
/// Read-only, snapshot-checked dispatch index. No RDF term or triple is stored.
pub struct Interleaved {
    slots: Vec<Slot>,
    roles: Bank,
    bytes: usize,
}

impl Interleaved {
    /// Consumes one verified filter per section in physical catalog order.
    /// The budget covers retained bit arrays, not the temporary transposition.
    pub fn build(
        rd: &Reader,
        filters: impl IntoIterator<Item = Result<SectionFilters>>,
        budget: usize,
    ) -> Result<Self> {
        let mut filters = filters.into_iter();
        let mut slots = vec![];
        let mut bytes = 0usize;
        let mut roles: [Vec<Planes>; 3] = Default::default();
        let mut groups: [BTreeMap<usize, Vec<_>>; 3] = Default::default();
        for i in 0..rd.catalog.segment_count() {
            for (j, s) in rd.catalog.sections(i).enumerate() {
                rd.check_cancelled()?;
                let f = filters.next().context("missing section filter")??;
                ensure!(
                    s.root().3 == f.dictionary.root && s.index(0).3 == f.spo,
                    "mismatched section filter"
                );
                let id = slots.len();
                slots.push(Slot {
                    segment: i,
                    section: j,
                    dictionary: f.dictionary.root,
                    spo: f.spo,
                });
                for (role, column) in f.roles.into_iter().enumerate() {
                    bytes = bytes.checked_add(column.len() * 8).context("filter size")?;
                    ensure!(bytes <= budget, "interleaved filter budget exceeded");
                    let group = groups[role].entry(column.len()).or_default();
                    group.push((id, column));
                    if group.len() == 64 {
                        roles[role].push(Planes::transpose(group));
                        group.clear();
                    }
                }
            }
        }
        ensure!(filters.next().is_none(), "extra section filter");
        for (r, group) in groups.into_iter().enumerate() {
            for mut cols in group.into_values() {
                while !cols.is_empty() {
                    let split = cols.len() - (1 << cols.len().ilog2());
                    roles[r].push(Planes::transpose(&cols[split..]));
                    cols.truncate(split);
                }
            }
        }
        Ok(Self {
            slots,
            roles: Bank::Built(roles),
            bytes,
        })
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn candidates(
        &self,
        pat: &[Option<String>; 3],
    ) -> Option<Vec<(usize, usize, usize)>> {
        let mut hits: Option<Vec<usize>> = None;
        for (role, term) in pat.iter().enumerate() {
            let Some(term) = term else { continue };
            let hash = DictionaryFilter::hash(term.as_bytes());
            let mut found = vec![];
            match &self.roles {
                Bank::Built(groups) => {
                    for group in &groups[role] {
                        group.lookup(hash, &mut found)
                    }
                }
                Bank::Prepared(groups) => {
                    for group in &groups[role] {
                        group.lookup(hash, &mut found)
                    }
                }
            }
            found.sort_unstable();
            if let Some(prev) = &mut hits {
                let mut pos = 0;
                prev.retain(|id| {
                    while found.get(pos).is_some_and(|v| v < id) {
                        pos += 1;
                    }
                    found.get(pos) == Some(id)
                });
            } else {
                hits = Some(found);
            }
            if hits.as_ref().is_some_and(Vec::is_empty) {
                break;
            }
        }
        hits.map(|ids| {
            ids.into_iter()
                .map(|id| {
                    let slot = &self.slots[id];
                    (slot.segment, slot.section, id)
                })
                .collect()
        })
    }
}

impl Reader {
    /// Recheck the complete ordering on every attach, including when another
    /// reader shares bit planes. A failed attach never changes routing.
    pub fn set_interleaved(&mut self, index: Option<Arc<Interleaved>>) -> Result<()> {
        if let Some(bank) = &index {
            let mut slots = bank.slots.iter();
            for i in 0..self.catalog.segment_count() {
                for (j, s) in self.catalog.sections(i).enumerate() {
                    let slot = slots.next().context("missing filter")?;
                    ensure!(
                        (i, j) == (slot.segment, slot.section)
                            && slot.spo == s.index(0).3
                            && slot.dictionary == s.root().3,
                        "filter belongs to another snapshot"
                    );
                }
            }
            ensure!(slots.next().is_none(), "unmatched filter");
        }
        self.interleaved = index;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lane_including_bit_63_agrees_with_scalar_membership() {
        for lanes in [1, 2, 4, 8, 16, 32, 64] {
            let columns: Vec<_> = (0..lanes)
                .map(|i| {
                    let mut col = vec![0u64; 11];
                    for id in i * 19..(i + 1) * 19 {
                        for pos in positions(DictionaryFilter::hash(&usize::to_le_bytes(id)), 704) {
                            col[pos / 64] |= 1 << (pos % 64);
                        }
                    }
                    (i, col)
                })
                .collect();
            let planes = Planes::transpose(&columns);
            assert_eq!(planes.bits.len(), lanes * 11);
            for id in 0usize..1300 {
                let hash = DictionaryFilter::hash(&id.to_le_bytes());
                let mut actual = vec![];
                planes.lookup(hash, &mut actual);
                let expected = columns
                    .iter()
                    .filter_map(|(i, col)| {
                        positions(hash, 704)
                            .into_iter()
                            .all(|pos| col[pos / 64] & (1 << (pos % 64)) != 0)
                            .then_some(*i)
                    })
                    .collect::<Vec<_>>();
                assert_eq!(actual, expected);
                if id < lanes * 19 {
                    assert!(actual.contains(&(id / 19)));
                }
            }
        }
    }
}
