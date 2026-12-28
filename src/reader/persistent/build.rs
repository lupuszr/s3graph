//! Bulk construction and backfill. Per-section hashes are discarded after
//! their columns have been partitioned. Transpose one partition at a time.
use super::*;

use crate::{
    format::{Catalog, Section, object},
    reader::{Policy, ReadLimits},
    store::Local,
    writer::{self, Anchor},
};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Seek},
    path::Path,
};

fn page_count(rows: u64, target: u64) -> usize {
    rows.div_ceil(target)
        .clamp(1, MAX_BUCKETS as u64)
        .next_power_of_two() as usize
}

fn header(mode: u8, buckets: usize, count: usize, digest: Sha256) -> Result<Vec<u8>> {
    let mut out = MAGIC.to_vec();
    out.push(mode);
    out.extend(u32::try_from(buckets)?.to_le_bytes());
    out.extend(u32::try_from(count)?.to_le_bytes());
    out.extend(digest.finalize());
    Ok(out)
}

fn append_page(
    out: &mut impl Write,
    end: &mut u64,
    dir: &mut Vec<u8>,
    cols: Vec<Column>,
) -> Result<()> {
    let data = encode(cols)?;
    ensure!(
        data.len() <= crate::format::max_stored_bytes(),
        "IBF partition too large"
    );
    out.write_all(&data)?;
    *end = end.checked_add(data.len() as u64).context("oversize IBF")?;
    dir.extend(end.to_le_bytes());
    dir.extend(Sha256::digest(&data));
    Ok(())
}

pub(crate) struct Accumulator {
    roles: Vec<u8>,
    pages: Vec<Vec<u64>>,
}
impl Accumulator {
    fn new(buckets: usize, terms: usize) -> Self {
        Self {
            roles: vec![0; terms],
            pages: vec![vec![]; 2 * buckets],
        }
    }
    fn row(&mut self, [s, _, o]: Row) -> Result<()> {
        *self.roles.get_mut(s as usize).context("bad IBF subject")? |= 1;
        *self.roles.get_mut(o as usize).context("bad IBF object")? |= 4;
        Ok(())
    }
    fn word(&mut self, id: usize, term: &[u8]) -> Result<()> {
        let flags = *self.roles.get(id).context("bad IBF term")?;
        if flags & 5 == 0 {
            return Ok(());
        }
        let h = hash(term);
        let n = self.pages.len() / 2;
        let b = bucket(h, n);
        if flags & 1 != 0 {
            self.pages[b].push(h)
        }
        if flags & 4 != 0 {
            self.pages[n + b].push(h)
        }
        Ok(())
    }
    fn columns(self) -> impl Iterator<Item = Vec<u64>> {
        self.pages.into_iter().map(|values| {
            if values.is_empty() {
                return vec![];
            }
            let mut bits = vec![0; words(values.len())];
            for h in values {
                for pos in positions(inner(h), bits.len() * 64) {
                    bits[pos / 64] |= 1 << (pos % 64);
                }
            }
            bits
        })
    }
}

// Transactions publish through the same object and B+ leaf as the section.
// Small pages stay inline. Larger ones precede SPO in the immutable segment.
pub(crate) fn local(terms: &[impl AsRef<str>], rows: &[Row]) -> Result<(Vec<u8>, Vec<u8>)> {
    let n = page_count(rows.len() as u64, 32768);
    let mut a = Accumulator::new(n, terms.len());
    for &row in rows {
        a.row(row)?;
    }
    for (i, t) in terms.iter().enumerate() {
        a.word(i, t.as_ref().as_bytes())?;
    }
    let mut dir = header(PREFIX, n, 1, Sha256::new())?;
    let mut data = vec![];
    let mut end = 0;
    for col in a.columns() {
        let cols = if col.is_empty() {
            vec![]
        } else {
            vec![(0, col)]
        };
        append_page(&mut data, &mut end, &mut dir, cols)?;
    }
    if data.len() <= 2048 {
        dir[8] = INLINE;
        dir.append(&mut data);
    }
    Ok((dir, data))
}
pub(crate) fn seal(section: &mut Section) {
    let mut digest = Sha256::new();
    bind(&mut digest, (&*section).into());
    section.ibf[17..HEADER].copy_from_slice(&digest.finalize());
}

pub(crate) struct Builder {
    buckets: usize,
    count: usize,
    digest: Sha256,
    files: Vec<BufWriter<File>>,
    active: Option<Accumulator>,
}
impl Builder {
    pub(crate) fn new(path: &Path, rows: u64) -> Result<Self> {
        Self::with_target(path, rows, 400_000)
    }
    fn with_target(path: &Path, rows: u64, target: u64) -> Result<Self> {
        let buckets = page_count(rows, target);
        let files = (0..(2 * buckets).min(128))
            .map(|_| tempfile::tempfile_in(path).map(|f| BufWriter::with_capacity(65536, f)))
            .collect::<std::io::Result<_>>()?;
        Ok(Self {
            buckets,
            count: 0,
            digest: Sha256::new(),
            files,
            active: None,
        })
    }
    pub(crate) fn begin(&mut self, n: usize) {
        self.active = Some(Accumulator::new(self.buckets, n));
    }
    pub(crate) fn rows(&mut self, rows: &[Row]) -> Result<()> {
        let a = self.active.as_mut().context("missing IBF section")?;
        for &r in rows {
            a.row(r)?;
        }
        Ok(())
    }
    pub(crate) fn word(&mut self, i: usize, w: &[u8]) -> Result<()> {
        self.active
            .as_mut()
            .context("missing IBF section")?
            .word(i, w)
    }
    pub(crate) fn end(&mut self, section: SectionRef<'_>) -> Result<()> {
        bind(&mut self.digest, section);
        let per_file = 2 * self.buckets / self.files.len();
        for (page, col) in self
            .active
            .take()
            .context("missing IBF section")?
            .columns()
            .enumerate()
        {
            if col.is_empty() {
                continue;
            }
            let w = &mut self.files[page / per_file];
            w.write_all(&u32::try_from(page % per_file)?.to_le_bytes())?;
            w.write_all(&u32::try_from(self.count)?.to_le_bytes())?;
            w.write_all(&u32::try_from(col.len())?.to_le_bytes())?;
            for bits in col {
                w.write_all(&bits.to_le_bytes())?;
            }
        }
        self.count += 1;
        Ok(())
    }
    pub(crate) fn finish(self, dir: &Path, catalog: &mut Catalog) -> Result<u64> {
        ensure!(
            self.count
                == catalog
                    .segments
                    .iter()
                    .map(|s| s.sections.len())
                    .sum::<usize>()
        );
        let mut index = header(EXTERNAL, self.buckets, self.count, self.digest)?;
        let mut output = BufWriter::new(File::create_new(dir.join(OBJECT))?);
        let mut end = 0;
        let per_file = 2 * self.buckets / self.files.len();
        for mut file in self.files {
            file.flush()?;
            let mut f = file.into_inner()?;
            let mut remaining = f.metadata()?.len();
            f.rewind()?;
            let mut input = BufReader::with_capacity(65536, f);
            let mut pages = vec![vec![]; per_file];
            while remaining > 0 {
                let mut buf = [0; 12];
                input.read_exact(&mut buf)?;
                let mut src = &buf[..];
                let page = u32::from_le_bytes(take(&mut src)?) as usize;
                let ord = u32::from_le_bytes(take(&mut src)?) as usize;
                let n = u32::from_le_bytes(take(&mut src)?) as usize;
                remaining = remaining
                    .checked_sub(12 + 8 * n as u64)
                    .context("short IBF run")?;
                ensure!(n > 0 && n <= crate::format::max_stored_bytes() / 8 && ord < self.count);
                let mut col = Vec::with_capacity(n);
                for _ in 0..n {
                    let mut word = [0; 8];
                    input.read_exact(&mut word)?;
                    col.push(u64::from_le_bytes(word));
                }
                pages
                    .get_mut(page)
                    .context("bad IBF page")?
                    .push((ord, col));
            }
            for columns in pages {
                append_page(&mut output, &mut end, &mut index, columns)?;
            }
        }
        output.flush()?;
        catalog.ibf = index.into();
        Ok(end)
    }
}

/// Add persistent routing to an existing local, immutable snapshot. Create a
/// new catalog, link the RDF objects and publish the new trust anchor last.
pub fn reindex(source: &Path, out: &Path) -> Result<u64> {
    reindex_with_target(source, out, 400_000)
}

/// Tune the external index granularity without changing the linked RDF objects.
/// The directory already encodes the bucket count. It is rounded up to a power of two.
pub fn reindex_with_target(source: &Path, out: &Path, target: u64) -> Result<u64> {
    ensure!(target > 0, "rows per partition must be positive");
    let anchor: Anchor = serde_json::from_reader(File::open(source.join("pin.json"))?.take(4096))?;
    let mut reader = Reader::open(
        Box::new(Local(source.to_owned())),
        &anchor,
        Policy::default(),
    )?;
    let rows: u64 = (0..reader.catalog.segment_count())
        .flat_map(|i| reader.catalog.sections(i))
        .map(|s| s.triples)
        .try_fold(0u64, |a, n| a.checked_add(n))
        .context("row count overflow")?;
    fs::create_dir(out)?;
    for i in 0..reader.catalog.object_count() {
        let name = object(i);
        fs::hard_link(source.join(&name), out.join(&name))
            .context("IBF output must be on the same filesystem as its immutable source")?;
    }
    let mut builder = Builder::with_target(out, rows, target)?;
    reader.set_cache_mib(16)?;
    // A backfill is an explicit maintenance scan, with independent page
    // validation and per-section resource accounting, not an online query.
    reader.set_read_limits(ReadLimits {
        reads: u64::MAX,
        bytes: u64::MAX,
        decoded: u64::MAX,
        seconds: u64::MAX,
    });
    for i in 0..reader.catalog.segment_count() {
        reader.replay();
        for section in reader.catalog.sections(i) {
            let v = reader.section(i, section);
            let roles = v.role_flags(v.dict()?.n)?;
            let mut acc = Accumulator {
                roles,
                pages: vec![vec![]; 2 * builder.buckets],
            };
            v.visit_dictionary(|id, word| acc.word(id, word))?;
            builder.active = Some(acc);
            builder.end(section)?;
        }
        if (i + 1) % 32 == 0 {
            eprintln!(
                "Indexed {} of {} segments",
                i + 1,
                reader.catalog.segment_count()
            );
        }
    }
    let mut catalog = reader.catalog.into_owned();
    let bytes = builder.finish(out, &mut catalog)?;
    writer::save_catalog(out, &catalog)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_cover_every_populated_lane_in_each_partition() -> Result<()> {
        for buckets in [2, 64, 256] {
            let mut pages = vec![Vec::new(); buckets];
            let mut inserted = Vec::new();
            for ordinal in 0..155 {
                let terms = 64 + ordinal % 100;
                let mut acc = Accumulator::new(buckets, terms);
                for i in 0..terms {
                    let term = format!("<urn:{ordinal}:{i}>");
                    acc.row([i as u32, 0, i as u32])?;
                    acc.word(i, term.as_bytes())?;
                    let h = hash(term.as_bytes());
                    inserted.push((bucket(h, buckets), h, ordinal));
                }
                for (b, bits) in acc.columns().take(buckets).enumerate() {
                    if bits.is_empty() {
                        continue;
                    }
                    pages[b].push((ordinal, bits));
                }
            }
            let pages = pages.into_iter().map(encode).collect::<Result<Vec<_>>>()?;
            for (b, h, expected) in inserted {
                let mut matched = false;
                probe(&pages[b], 155, h, |i| matched |= i == expected)?;
                assert!(matched, "missed ordinal {expected} in bucket {b}");
            }
        }
        Ok(())
    }
}
