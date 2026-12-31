//! Optional R226DIC1 extension. Each page starts with compressed offsets.
//! Full scans authenticate the page. Large pages may also have frame pins.
pub(crate) mod pins;
use crate::format::*;
use anyhow::{Result, ensure};
use std::ops::Range;

pub fn frame_terms(flags: u8) -> Result<usize> {
    match (flags & !(WIDE | FRAME_PINS)) >> 3 {
        0 if flags & FRAME_PINS == 0 => Ok(TERMS),
        code @ 1..=4 if flags & ZSTD != 0 => Ok(RESTART << (code - 1)),
        _ => anyhow::bail!("invalid dictionary frame flags"),
    }
}

pub fn flags_for(flags: u8, terms: usize) -> Result<u8> {
    ensure!(flags <= 7, "use --frame-terms to choose a frame size");
    let code = match terms {
        TERMS => 0,
        16 | 32 | 64 | 128 => (terms / RESTART).ilog2() as u8 + 1,
        _ => anyhow::bail!("expected 16, 32, 64, 128 or 512 terms per frame"),
    };
    let value = flags | (code << 3);
    frame_terms(value)?;
    Ok(value)
}

// Each independently compressed part can add the small-input overhead
// of ZSTD_compressBound, plus one offset outside the frame.
pub fn stored_bound(decoded: usize, frames: usize) -> usize {
    zstd::zstd_safe::compress_bound(decoded) + 68 * frames
}

pub fn encode(
    words: &[impl AsRef<str>],
    flags: u8,
    table: &[Vec<u8>],
    compressor: &mut zstd::bulk::Compressor<'_>,
) -> Result<(Vec<u8>, usize)> {
    let width = frame_terms(flags)?;
    if width == TERMS {
        let raw = crate::dict::encode(words, flags, table)?;
        let n = raw.len();
        return Ok((
            if flags & ZSTD != 0 {
                compressor.compress(&raw)?
            } else {
                raw
            },
            n,
        ));
    }
    let header = 4 * words.len().div_ceil(width);
    let mut out = vec![0; header];
    let mut decoded = 0;
    for (i, chunk) in words.chunks(width).enumerate() {
        let offset = u32::try_from(out.len() - header)?;
        out[4 * i..4 * i + 4].copy_from_slice(&offset.to_le_bytes());
        let raw = crate::dict::encode(chunk, flags & (7 | WIDE), table)?;
        // The first decoded restart is always zero. Its slot moves
        // outside the frame and now addresses compressed bytes instead.
        decoded += raw.len();
        out.extend_from_slice(&compressor.compress(&raw[4..])?);
    }
    Ok((out, decoded))
}

pub fn range(data: &[u8], frames: usize, i: usize) -> Result<Range<usize>> {
    let header = 4 * frames;
    ensure!(i < frames && header < data.len(), "short frame table");
    let offset = |n: usize| -> Result<usize> {
        if n == frames {
            return Ok(data.len());
        }
        let off = u32::from_le_bytes(data[4 * n..4 * n + 4].try_into()?) as usize;
        ensure!(
            off < data.len() - header && (n != 0 || off == 0),
            "bad frame offset"
        );
        Ok(header + off)
    };
    let r = offset(i)?..offset(i + 1)?;
    ensure!(!r.is_empty(), "unordered frame offsets");
    Ok(r)
}

pub fn decoded_len(frame: &[u8]) -> Result<usize> {
    let Some(n) = zstd::zstd_safe::get_frame_content_size(frame)
        .ok()
        .flatten()
    else {
        anyhow::bail!("missing frame size")
    };
    Ok(n.try_into()?)
}

fn check_sizes(terms: usize, flags: u8, decoded: usize, stored: usize) -> Result<()> {
    let min = 4 * (terms.div_ceil(RESTART) - 1) + 2 * terms;
    ensure!(
        (min..=dictionary_bound(terms, flags) - 4).contains(&decoded)
            && stored <= zstd::zstd_safe::compress_bound(decoded),
        "invalid dictionary frame size"
    );
    Ok(())
}

// Check all boundaries and expansion limits before allocating any frame.
pub fn validate(data: &[u8], count: usize, flags: u8, total: u32) -> Result<()> {
    let width = frame_terms(flags)?;
    let frames = count.div_ceil(width);
    let mut sum = 4 * frames;
    for i in 0..frames {
        let frame = &data[range(data, frames, i)?];
        let n = decoded_len(frame)?;
        let terms = width.min(count - i * width);
        check_sizes(terms, flags, n, frame.len())?;
        ensure!(
            zstd::zstd_safe::find_frame_compressed_size(frame).ok() == Some(frame.len()),
            "invalid dictionary frame"
        );
        sum += n;
    }
    ensure!(sum == total as usize, "dictionary frame size mismatch");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_invalid_frames_before_decode() -> Result<()> {
        let mut z = zstd::bulk::Compressor::new(3)?;
        let words = (0..39)
            .map(|i| format!("<urn:s{i:03}>"))
            .collect::<Vec<_>>();
        let flags = flags_for(7, 16)?;
        let (data, raw) = encode(&words, flags, &[], &mut z)?;
        let n = raw as u32;
        validate(&data, words.len(), flags, n)?;
        for (where_, value) in [(0, 1u32), (4, 0), (8, u32::MAX), (8, 1)] {
            let mut bad = data.clone();
            bad[where_..where_ + 4].copy_from_slice(&value.to_le_bytes());
            assert!(validate(&bad, words.len(), flags, n).is_err());
        }
        for cut in [0, 4, 11, data.len() - 1] {
            assert!(validate(&data[..cut], words.len(), flags, n).is_err());
        }
        assert!(validate(&data, words.len(), flags, n + 1).is_err());
        assert!(flags_for(3, 16).is_err());
        assert!(flags_for(7, 48).is_err());
        assert!(frame_terms(0xff).is_err());
        Ok(())
    }
}
