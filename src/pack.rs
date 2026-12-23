//! Independent column codecs. A raw page has no prefix or tag. Encoded
//! lengths must be strictly shorter than the original 12 bytes per row.
use crate::format::*;
use anyhow::{Context, Result, ensure};

pub fn raw(rows: &[Row]) -> Vec<u8> {
    let mut b = Vec::with_capacity(rows.len() * 12);
    for r in rows {
        for x in r {
            b.extend(x.to_le_bytes())
        }
    }
    b
}
pub fn row(b: &[u8]) -> Row {
    std::array::from_fn(|i| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()))
}
fn bits(x: u64) -> usize {
    (64 - x.leading_zeros()) as usize
}
fn zig(x: u32, y: u32) -> u64 {
    let d = x as i64 - y as i64;
    ((d << 1) ^ (d >> 63)) as u64
}
pub struct Encoded {
    pub data: Vec<u8>,
    pub waste: usize,
}
pub fn encode(a: &[Row], codec: Codec) -> Encoded {
    assert!((1..=ROWS).contains(&a.len()));
    let fallback = || Encoded {
        data: raw(a),
        waste: 0,
    };
    if codec == Codec::Raw || a.len() == 1 {
        return fallback();
    }
    let n = a.len();
    let mut b = vec![0; 20];
    b[..2].copy_from_slice(&(n as u16).to_le_bytes());
    let mut waste = 0;
    for j in 0..3 {
        let first = a[0][j];
        let (mut lo, mut hi, mut prev) = (first, first, first);
        let (mut strict, mut sorted, mut inc, mut zz) = (true, true, 0, 0);
        for r in &a[1..] {
            let x = r[j];
            lo = lo.min(x);
            hi = hi.max(x);
            strict &= x > prev;
            sorted &= x >= prev;
            inc = inc.max(x.saturating_sub(prev));
            zz = zz.max(zig(x, prev));
            prev = x
        }
        let mut base = lo;
        let mut kind = 0;
        let mut w = bits((hi - lo).into());
        let mut len = (n * w).div_ceil(8);
        if codec == Codec::AdaptiveV1 {
            let dw = bits(if sorted { inc.into() } else { zz });
            let dl = ((n - 1) * dw).div_ceil(8);
            if dw <= 32 && dl < len {
                kind = if sorted { 1 } else { 3 };
                base = first;
                w = dw;
                len = dl
            }
            let bitmap = ((hi - lo) as usize + 1).div_ceil(8);
            if j == 2 && b[5] == 0 && b[6] == 0 && strict && bitmap <= len {
                kind = 2;
                w = 0;
                base = lo;
                len = bitmap
            }
        }
        b[2 + j] = kind;
        b[5 + j] = w as u8;
        b[8 + 4 * j..12 + 4 * j].copy_from_slice(&base.to_le_bytes());
        if kind == 2 {
            let start = b.len();
            b.resize(start + len, 0);
            for r in a {
                let d = (r[j] - base) as usize;
                b[start + d / 8] |= 1 << (d % 8)
            }
            waste += len * 8 - ((hi - lo) as usize + 1);
        } else if w > 0 {
            let skip = usize::from(kind != 0);
            let mut word = 0u64;
            let mut used = 0;
            let mut prev = base;
            for r in &a[skip..] {
                let x = r[j];
                let d = match kind {
                    0 => (x - base) as u64,
                    1 => (x - prev) as u64,
                    _ => zig(x, prev),
                };
                word |= d << used;
                used += w;
                prev = x;
                while used >= 8 {
                    b.push(word as u8);
                    word >>= 8;
                    used -= 8
                }
            }
            if used != 0 {
                b.push(word as u8);
                waste += 8 - used
            }
        }
    }
    if b.len() >= 12 * n {
        return fallback();
    }
    Encoded { data: b, waste }
}

pub fn decode(b: &[u8], bytes: usize, codec: Codec) -> Result<Vec<u8>> {
    ensure!(codec != Codec::Raw && b.len() >= 20 && b.len() < bytes);
    let n = u16::from_le_bytes(b[..2].try_into()?) as usize;
    ensure!((1..=ROWS).contains(&n) && n * 12 == bytes, "bad row count");
    let mut out = vec![0; bytes];
    let mut data = &b[20..];
    for j in 0..3 {
        let k = b[2 + j];
        let w = b[5 + j] as usize;
        ensure!(k <= 3 && w <= 32 && (codec != Codec::PackedV1 || k == 0));
        let base = u32::from_le_bytes(b[8 + 4 * j..12 + 4 * j].try_into()?);
        let mut set = |i: usize, x: u32| {
            out[12 * i + 4 * j..12 * i + 4 * j + 4].copy_from_slice(&x.to_le_bytes())
        };
        if k == 2 {
            ensure!(
                j == 2
                    && w == 0
                    && b[5] == 0
                    && b[6] == 0
                    && data.first().is_some_and(|v| v & 1 == 1)
                    && data.last() != Some(&0)
            );
            let mut i = 0;
            for (byte, &v) in data.iter().enumerate() {
                for bit in 0..8 {
                    if v & (1 << bit) != 0 {
                        ensure!(i < n);
                        set(
                            i,
                            base.checked_add((byte * 8 + bit) as u32)
                                .context("bitmap overflow")?,
                        );
                        i += 1;
                    }
                }
            }
            ensure!(i == n);
            data = &[];
            continue;
        }
        let skip = usize::from(k != 0);
        if skip == 1 {
            set(0, base)
        }
        let (mut used, mut word, mut prev) = (0, 0u64, base);
        for i in skip..n {
            while used < w {
                let [v] = take(&mut data)?;
                word |= (v as u64) << used;
                used += 8
            }
            let d = (word & ((1u64 << w) - 1)) as i64;
            word >>= w;
            used -= w;
            let x = match k {
                0 => base as i64 + d,
                1 => prev as i64 + d,
                _ => prev as i64 + ((d >> 1) ^ -(d & 1)),
            };
            prev = u32::try_from(x)?;
            set(i, prev)
        }
        ensure!(word == 0, "non-zero tail bits")
    }
    ensure!(data.is_empty(), "trailing packed bytes");
    Ok(out)
}
