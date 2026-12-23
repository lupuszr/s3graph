//! Variable records: count, exclusive ends relative to payload, payload.
//! The directory itself stays in the input Bytes. No aligned casts.
use crate::format::take;
use anyhow::{Context, Result, ensure};
use bytes::Bytes;

pub(crate) fn number(src: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_le_bytes(take(src)?) as usize)
}
pub(crate) fn put(out: &mut Vec<u8>, n: usize) -> Result<()> {
    out.extend(u32::try_from(n)?.to_le_bytes());
    Ok(())
}
pub(crate) fn block<'a>(src: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = number(src)?;
    src.split_off(..n).context("short binary block")
}
pub(crate) fn put_block(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    put(out, bytes.len())?;
    out.extend(bytes);
    Ok(())
}
pub(crate) fn write<T>(
    out: &mut Vec<u8>,
    items: impl ExactSizeIterator<Item = T>,
    mut f: impl FnMut(&mut Vec<u8>, T) -> Result<()>,
) -> Result<()> {
    put(out, items.len())?;
    let dir = out.len();
    let base = dir
        .checked_add(items.len().checked_mul(4).context("table overflow")?)
        .context("table overflow")?;
    ensure!(base < super::MAX_EXPANDED, "directory exceeds budget");
    out.resize(base, 0);
    for (i, item) in items.enumerate() {
        f(out, item)?;
        ensure!(out.len() < super::MAX_EXPANDED, "catalog exceeds budget");
        let end = u32::try_from(out.len() - base)?;
        out[dir + i * 4..dir + i * 4 + 4].copy_from_slice(&end.to_le_bytes());
    }
    Ok(())
}
#[derive(Clone, Copy)]
pub(crate) struct Rows<'a> {
    ends: &'a [[u8; 4]],
    data: &'a [u8],
}
impl<'a> Rows<'a> {
    pub(crate) fn read(src: &mut &'a [u8]) -> Result<Self> {
        let n = number(src)?;
        let size = n.checked_mul(4).context("directory overflow")?;
        let ends = src
            .split_off(..size)
            .context("short directory")?
            .as_chunks::<4>()
            .0;
        let len = ends.last().map_or(0, |b| u32::from_le_bytes(*b) as usize);
        let data = src.split_off(..len).context("short table")?;
        Ok(Self { ends, data })
    }
    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            self.ends
                .windows(2)
                .all(|w| u32::from_le_bytes(w[0]) <= u32::from_le_bytes(w[1])),
            "unordered directory"
        );
        Ok(())
    }
    pub(crate) fn len(self) -> usize {
        self.ends.len()
    }
    pub(crate) fn at(self, i: usize) -> &'a [u8] {
        let start = if i == 0 {
            0
        } else {
            u32::from_le_bytes(self.ends[i - 1]) as usize
        };
        &self.data[start..u32::from_le_bytes(self.ends[i]) as usize]
    }
    pub(crate) fn iter(self) -> impl ExactSizeIterator<Item = &'a [u8]> {
        (0..self.len()).map(move |i| self.at(i))
    }
}
/// Created only after validating the complete directory.
#[derive(Clone, Default)]
pub(crate) struct Table {
    ends: Bytes,
    data: Bytes,
}
impl Table {
    pub(crate) fn read(owner: &Bytes, src: &mut &[u8]) -> Result<Self> {
        let before = *src;
        let r = Rows::read(src)?;
        r.validate()?;
        Ok(Self {
            ends: owner.slice_ref(&before[4..4 + 4 * r.len()]),
            data: owner.slice_ref(r.data),
        })
    }
    pub(crate) fn rows(&self) -> Rows<'_> {
        Rows {
            ends: self.ends.as_chunks::<4>().0,
            data: &self.data,
        }
    }
    pub(crate) fn len(&self) -> usize {
        self.ends.len() / 4
    }
    pub(crate) fn at(&self, i: usize) -> &[u8] {
        self.rows().at(i)
    }
}
