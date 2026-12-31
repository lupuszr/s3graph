//! Optional authenticated range directory in the R226DIC1 root. Only
//! large pages pay for it. Local term IDs and page bytes stay unchanged.
use super::{decoded_len, frame_terms, range};
use crate::format::*;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub(crate) struct Frame {
    pub pin: Pin,
    lower: Box<[u8]>,
}

#[derive(Clone)]
struct Page {
    index: usize,
    frames: Box<[Frame]>,
}

#[derive(Clone, Default)]
pub(crate) struct Directory {
    pages: Box<[Page]>,
    pub bytes: usize,
}

impl Directory {
    pub fn allocated(&self) -> usize {
        size_of_val(&*self.pages)
            + self
                .pages
                .iter()
                .map(|p| {
                    size_of_val(&*p.frames) + p.frames.iter().map(|f| f.lower.len()).sum::<usize>()
                })
                .sum::<usize>()
    }

    pub fn page(&self, index: usize) -> Option<&[Frame]> {
        let i = self.pages.binary_search_by_key(&index, |p| p.index).ok()?;
        Some(&self.pages[i].frames)
    }

    pub fn candidate(&self, index: usize, term: &[u8]) -> Option<usize> {
        let frames = self.page(index)?;
        // The first frame inherits the existing page key.
        Some(frames[1..].partition_point(|f| f.lower.as_ref() <= term))
    }

    pub fn parse(
        mut b: &[u8],
        flags: u8,
        n: usize,
        pages: &[Pin],
        keys: &[Vec<u8>],
    ) -> Result<Self> {
        let bytes = b.len();
        let width = frame_terms(flags)?;
        ensure!(
            width < TERMS && bytes > 0 && bytes <= MAX_METADATA_BYTES,
            "invalid frame directory"
        );
        let mut out = Vec::<Page>::new();
        while !b.is_empty() {
            let index = u32::from_le_bytes(take(&mut b)?) as usize;
            let page = pages.get(index).context("invalid frame page")?;
            ensure!(
                out.last().is_none_or(|p| p.index < index),
                "unordered frame pages"
            );
            let count = (n - index * TERMS).min(TERMS);
            let k = count.div_ceil(width);
            ensure!(k > 1, "redundant single-frame directory");
            let mut pos = page
                .0
                .checked_add((4 * k) as u64)
                .context("frame start overflow")?;
            let mut decoded = 4 * k;
            let mut frames = Vec::<Frame>::with_capacity(k);
            for j in 0..k {
                let stored = u32::from_le_bytes(take(&mut b)?);
                let len = u32::from_le_bytes(take(&mut b)?);
                let pin = Pin(pos, stored, len, take(&mut b)?);
                pin.check(page.0, page.end()?)?;
                super::check_sizes(
                    (count - j * width).min(width),
                    flags,
                    len as usize,
                    stored as usize,
                )?;
                pos = pin.end()?;
                decoded = decoded
                    .checked_add(len as usize)
                    .context("decoded length overflow")?;
                let lower = if j == 0 {
                    Box::default()
                } else {
                    let key = cell(&mut b)?;
                    let prev = if j == 1 {
                        keys[index].as_slice()
                    } else {
                        frames[j - 1].lower.as_ref()
                    };
                    ensure!(
                        prev < key && keys.get(index + 1).is_none_or(|next| key < next.as_slice()),
                        "unordered frame separators"
                    );
                    key.into()
                };
                frames.push(Frame { pin, lower });
            }
            ensure!(
                pos == page.end()? && decoded == page.2 as usize,
                "frame directory length mismatch"
            );
            out.push(Page {
                index,
                frames: frames.into_boxed_slice(),
            });
        }
        Ok(Self {
            pages: out.into_boxed_slice(),
            bytes,
        })
    }
}

impl Frame {
    pub fn matches_first(&self, first: &[u8]) -> bool {
        first.starts_with(self.lower.as_ref())
    }
}

// A compressed page can always be read via its original page pin. Omit
// optional records that would make an otherwise valid root too large.
pub(crate) fn append(
    out: &mut Vec<u8>,
    index: usize,
    words: &[impl AsRef<str>],
    flags: u8,
    stored: &[u8],
) -> Result<()> {
    let width = frame_terms(flags)?;
    if words.len() <= width || stored.len() <= crate::reader::SMALL as usize {
        return Ok(());
    }
    let k = words.len().div_ceil(width);
    let start = out.len();
    if start + 4 + 40 * k > MAX_METADATA_BYTES {
        return Ok(());
    }
    out.extend(u32::try_from(index)?.to_le_bytes());
    for j in 0..k {
        let compressed = &stored[range(stored, k, j)?];
        out.extend(u32::try_from(compressed.len())?.to_le_bytes());
        out.extend(u32::try_from(decoded_len(compressed)?)?.to_le_bytes());
        out.extend(Sha256::digest(compressed));
        if j > 0 {
            let prev = words[j * width - 1].as_ref().as_bytes();
            let key = words[j * width].as_ref().as_bytes();
            let common = prev.iter().zip(key).take_while(|(a, b)| a == b).count();
            if common >= u16::MAX as usize || out.len() + 3 + common > MAX_METADATA_BYTES {
                out.truncate(start);
                return Ok(());
            }
            put_cell(out, &key[..=common])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_directories_cannot_cross_pages_or_reorder_keys() -> Result<()> {
        let flags = super::super::flags_for(7, 16)? | FRAME_PINS;
        let pages = [Pin(11, 12 + 3 * 64, 12 + 3 * 100, [0; 32])];
        let keys = [b"a".to_vec()];
        let mut bytes = 0u32.to_le_bytes().to_vec();
        for j in 0..3 {
            bytes.extend(64u32.to_le_bytes());
            bytes.extend(100u32.to_le_bytes());
            bytes.extend([j; 32]);
            if j > 0 {
                put_cell(&mut bytes, &[b'a' + j])?;
            }
        }
        let parse = |raw: &[u8]| Directory::parse(raw, flags, 48, &pages, &keys);
        let dir = parse(&bytes)?;
        assert_eq!(dir.candidate(0, b"b"), Some(1));
        assert_eq!(dir.page(0).unwrap()[2].pin.end()?, pages[0].end()?);
        for at in [0, 4, 8] {
            let mut bad = bytes.clone();
            bad[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert!(parse(&bad).is_err());
        }
        let mut bad = bytes.clone();
        *bad.last_mut().unwrap() = b'b';
        assert!(parse(&bad).is_err());
        assert!(parse(&[bytes.clone(), bytes.clone()].concat()).is_err());
        for end in 0..bytes.len() {
            assert!(parse(&bytes[..end]).is_err());
        }
        assert!(frame_terms(FRAME_PINS | ZSTD).is_err());
        Ok(())
    }
}
