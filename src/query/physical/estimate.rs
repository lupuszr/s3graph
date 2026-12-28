//! Physical estimates only. A Bloom positive never establishes a solution.
use super::{FANOUT, IoCost, Keys, ROWS, Reader, Result, SectionRef, TERMS};
use crate::{planner::cost::JoinPrice, query::Pattern, reader::SMALL};
use std::ops::Range;

pub(super) struct Candidate<'a> {
    pub i: usize,
    pub ordinal: usize,
    pub section: SectionRef<'a>,
    pub predicate: Option<u32>,
    pub range: Range<usize>,
    pub hot_hits: usize,
}

// With seven positions and ten bits per entry, (1 - exp(-7/10))^7.
// Padding small filters reduces this rate. Real data can be correlated.
const FALSE_POSITIVE: f64 = 0.0082;

/// Spread one potential match per unknown key over the compatible sections.
/// Prefix sums give the expected hits for a section without a key × section
/// table. Resident masks and empty ranges do not contribute to this prior.
fn cold_prefix(unknown: &[bool], ranges: impl Iterator<Item = Range<usize>>) -> Vec<(usize, f64)> {
    let mut delta = vec![0isize; unknown.len() + 1];
    for range in ranges {
        delta[range.start] += 1;
        delta[range.end] -= 1;
    }
    let mut prefix = Vec::with_capacity(delta.len());
    let (mut width, mut count, mut hits) = (0, 0, 0.);
    prefix.push((count, hits));
    for (&cold, change) in unknown.iter().zip(delta) {
        width += change;
        if cold && width > 0 {
            count += 1;
            hits += 1. / width as f64;
        }
        prefix.push((count, hits));
    }
    prefix
}

/// Expected distinct pages for random point lookups, bounded by the number
/// of pages and of lookups. Fractional visits represent a probability.
fn distinct(visits: f64, pages: u64) -> f64 {
    if pages <= 1 || visits <= 1. {
        return visits.min(pages as f64);
    }
    let n = pages as f64;
    -n * (visits * (-1. / n).ln_1p()).exp_m1()
}

#[derive(Default)]
struct Expected {
    reads: f64,
    bytes: f64,
}
impl Expected {
    fn add(&mut self, reads: f64, size: u64) {
        self.reads += reads;
        self.bytes += reads * size as f64;
    }

    fn total(self) -> IoCost {
        IoCost {
            reads: self.reads.ceil() as u64,
            bytes: self.bytes.ceil() as u64,
        }
    }
}

struct Estimates<'a> {
    words: &'a [String],
    cold: Vec<(usize, f64)>,
}

impl Candidate<'_> {
    fn estimate(
        &self,
        rd: &Reader,
        pattern: &Pattern,
        role: usize,
        estimates: &Estimates<'_>,
        probes: &mut Expected,
        prefix: &mut IoCost,
    ) -> Result<()> {
        let (i, s) = (self.i, self.section);
        if rd.has_small(i, s) {
            return Ok(());
        }
        let (n, end) = estimates.cold[self.range.end];
        let (start, before) = estimates.cold[self.range.start];
        let likely = end - before;
        let positives = self.hot_hits as f64 + likely;
        let checks = positives + ((n - start) as f64 - likely).max(0.) * FALSE_POSITIVE;
        let touched = checks.min(1.);
        let index = positives.min(1.);
        // The ordinary probe path prefetches entire small sections. The
        // prefix operator walks verified pages directly.
        let len = s.root().end()?.saturating_sub(s.start);
        let small = len <= SMALL;
        if small {
            probes.add(touched, len);
        }
        let root = s.root();
        if rd.cold_root(i, s) {
            prefix.add(root.1.into());
            if !small {
                probes.add(touched, root.1.into());
            }
        }
        let dict = rd.cached_dictionary(i, s);
        let pages = dict.as_ref().map_or_else(
            || s.triples.div_ceil(TERMS as u64).max(1),
            |d| d.pages.len().max(1) as u64,
        );
        let page = root.0.saturating_sub(s.index(2).end()?) / pages;
        // Subject is resolved first. A negative subject lookup saves the
        // remaining fixed lookups. A local predicate needs no dictionary I/O.
        let mut fixed = [None; 3];
        for (j, word) in pattern.iter().enumerate() {
            let Some(word) = word else { continue };
            if j == 1 && self.predicate.is_some() {
                continue;
            }
            let size = if let Some(d) = &dict {
                let Some(block) = d.candidate(word.as_bytes()) else {
                    continue;
                };
                let pin = &d.pages[block];
                if fixed.contains(&Some(block)) || !rd.cold_pin(i, pin) {
                    continue;
                }
                fixed[j] = Some(block);
                u64::from(pin.1)
            } else {
                page
            };
            prefix.add(size);
            if !small {
                probes.add(if role == 0 { index } else { touched }, size);
            }
        }

        let leaves = s.triples.div_ceil(ROWS as u64).max(1);
        let directory = 60 * leaves.min(FANOUT as u64);
        // The anchored scan uses POS for (?s,p,o) and SPO for (s,p,?o).
        let order = usize::from(role == 0);
        let pin = s.index(order);
        if rd.cold_pin(i, &pin) {
            prefix.add(pin.1.into());
        }
        let start = if order == 0 {
            s.start
        } else {
            s.index(0).end()?
        };
        prefix.add(directory);
        prefix.add(pin.0.saturating_sub(start) / leaves);
        if !small && touched > 0. {
            if let Some(d) = &dict {
                // Sorted keys visit each block at most once. Only parsed
                // roots (a bounded LRU) pay for this finer estimate.
                let (mut blocks, mut bytes, mut previous) = (0, 0, None);
                for key in &estimates.words[self.range.clone()] {
                    let Some(block) = d.candidate(key.as_bytes()) else {
                        continue;
                    };
                    if previous == Some(block) {
                        continue;
                    }
                    previous = Some(block);
                    let pin = &d.pages[block];
                    if !fixed.contains(&Some(block)) && rd.cold_pin(i, pin) {
                        blocks += 1;
                        bytes += u64::from(pin.1);
                    }
                }
                if blocks > 0 {
                    probes.add(distinct(checks, blocks), bytes / blocks);
                }
            } else {
                probes.add(distinct(checks, pages), page);
            }
            // All three terms are bound in a point probe. IndexRange picks SPO.
            let spo = s.index(0);
            if rd.cold_pin(i, &spo) {
                probes.add(index, spo.1.into());
            }
            probes.add(
                distinct(positives, leaves.div_ceil(FANOUT as u64)),
                directory,
            );
            probes.add(
                distinct(positives, leaves),
                spo.0.saturating_sub(s.start) / leaves,
            );
        }
        Ok(())
    }
}

pub(super) fn price(
    rd: &Reader,
    pattern: &Pattern,
    role: usize,
    keys: &Keys,
    sections: &mut [Candidate<'_>],
) -> Result<Option<JoinPrice>> {
    // External IBF hits are in ordinal order. Count only the intersection
    // with the fixed endpoint, predicate and lexical key bounds.
    let Some((routing, unknown)) = rd.probe_ranges(role / 2, &keys.words, |id, k| {
        if let Ok(pos) = sections.binary_search_by_key(&id, |c| c.ordinal)
            && sections[pos].range.contains(&k)
        {
            sections[pos].hot_hits += 1;
        }
    })?
    else {
        return Ok(None);
    };
    let estimates = Estimates {
        words: &keys.words,
        cold: cold_prefix(&unknown, sections.iter().map(|c| c.range.clone())),
    };
    let mut prefix = IoCost::default();
    let mut probes = Expected::default();
    for c in sections {
        c.estimate(rd, pattern, role, &estimates, &mut probes, &mut prefix)?;
    }
    Ok(Some(JoinPrice {
        routing,
        rdf: probes.total(),
        prefix,
        available: rd.remaining_io(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_mass_follows_lexical_overlap_and_ignores_resident_keys() {
        let p = cold_prefix(&[true, true, false, true, true], [0..3, 1..4].into_iter());
        // Key 1 overlaps both sections. Key 2 has a resident answer.
        // The final key is outside both ranges.
        assert_eq!(
            p,
            [(0, 0.), (1, 1.), (2, 1.5), (2, 1.5), (3, 2.5), (3, 2.5)]
        );
        // The contributions summed over both sections must cover all
        // three unknown keys in range exactly once.
        assert_eq!((p[3].1 - p[0].1) + (p[4].1 - p[1].1), 3.);
    }

    #[test]
    fn estimates_charge_shared_pages_once_and_round_only_after_summing() {
        assert_eq!(distinct(0., 100), 0.);
        assert_eq!(distinct(5., 1), 1.);
        assert_eq!(distinct(0.25, 1), 0.25);
        assert!((distinct(2., 2) - 1.5).abs() < 1e-12);
        let mut estimate = Expected::default();
        for _ in 0..8 {
            estimate.add(0.125, 500);
        }
        let total = estimate.total();
        assert_eq!((total.reads, total.bytes), (1, 500));
    }
}
