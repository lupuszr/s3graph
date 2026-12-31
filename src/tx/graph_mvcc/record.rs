//! Physical INSERT object. The checksum immediately after the catalog covers
//! all routing metadata, including the complete RDF digest and page pins.
use super::super::{RequestError, backend::PutBody, manifest::Blob};
use super::*;
use crate::format::MAX_CATALOG_BYTES;
use bytes::Bytes;
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Cursor, Read, Write},
};
use tempfile::NamedTempFile;

const MAGIC: &[u8; 8] = b"R226INS3";
const REVISED: &[u8; 8] = b"R226INS4";
const LEGACY: &[u8; 8] = b"R226INS2";
const HEADER: usize = 100;
const OVERHEAD: usize = HEADER + 32;
const MAX_OBJECT: usize = super::super::packing::MAX_OBJECT_BYTES as usize;
const FIRST_READ: usize = 4096;
const DEFAULT_CHUNK_BYTES: usize = 32 << 20;

pub(super) fn chunk_bytes(value: Option<&OsStr>) -> Result<usize> {
    let Some(value) = value else {
        return Ok(DEFAULT_CHUNK_BYTES);
    };
    value
        .to_str()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=MAX_OBJECT).contains(n))
        .context("S3GRAPH_MAX_CHUNK_BYTES must be an integer in 1..=1073741824")
}

// The catalog precedes the RDF and is only known at the end. Keep up to
// one chunk in memory, then write the RDF once to a replayable scratch file.
pub(super) struct SegmentBuffer {
    chunk: usize,
    len: usize,
    hash: Sha256,
    memory: Vec<u8>,
    file: Option<NamedTempFile>,
}

impl SegmentBuffer {
    pub(super) fn new(chunk: usize) -> Self {
        Self {
            chunk,
            len: 0,
            hash: Sha256::new(),
            memory: Vec::new(),
            file: None,
        }
    }
    pub(super) fn len(&self) -> usize {
        self.len
    }
    fn spill(&mut self) -> io::Result<()> {
        let mut file = NamedTempFile::new()?;
        file.write_all(&self.memory)?;
        self.memory = Vec::new();
        self.file = Some(file);
        Ok(())
    }
}

impl Write for SegmentBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_OBJECT - OVERHEAD - 1 - self.len {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if self.file.is_none() && self.len + data.len() > self.chunk {
            self.spill()?;
        }
        let part = &data[..data.len().min(self.chunk)];
        if let Some(file) = &mut self.file {
            file.write_all(part)?;
        } else {
            // Grow on demand without rounding a non-power-of-two limit
            // up to the next doubling of the allocation.
            let required = self.len + part.len();
            if self.memory.capacity() < required {
                let target = (self.memory.capacity() * 2).max(required).min(self.chunk);
                self.memory
                    .try_reserve_exact(target - self.len)
                    .map_err(io::Error::other)?;
            }
            self.memory.extend_from_slice(part);
        }
        self.hash.update(part);
        self.len += part.len();
        Ok(part.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }
}

/// Independent cursors for the checksum pass and every conditional PUT.
/// The transport can ask for less than a chunk. No multipart upload.
struct Chunks<R> {
    inner: R,
    max: usize,
}
impl<R: Read> Read for Chunks<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.max.min(buf.len());
        self.inner.read(&mut buf[..n])
    }
}

pub(super) enum Body {
    Small(Bytes),
    Staged {
        prefix: Bytes,
        file: NamedTempFile,
        len: usize,
        chunk: usize,
    },
}

impl Body {
    fn reader(&self) -> Result<impl Read + Send + 'static> {
        let Self::Staged {
            prefix,
            file,
            chunk,
            ..
        } = self
        else {
            anyhow::bail!("expected staged body")
        };
        Ok(Chunks {
            inner: Cursor::new(prefix.clone()).chain(file.reopen()?),
            max: *chunk,
        })
    }
    pub(super) fn digest(&self) -> Result<String> {
        if let Self::Small(bytes) = self {
            return Ok(super::super::backend::sha(bytes));
        }
        let mut hash = Sha256::new();
        ensure!(
            io::copy(&mut self.reader()?, &mut hash)? == self.len() as u64,
            "short staged INSERT"
        );
        Ok(hex::encode(hash.finalize()))
    }
}
impl PutBody for Body {
    fn len(&self) -> usize {
        match self {
            Self::Small(b) => b.len(),
            Self::Staged { len, .. } => *len,
        }
    }
    fn http_body(&self) -> Result<reqwest::blocking::Body> {
        match self {
            Self::Small(b) => b.http_body(),
            Self::Staged { len, .. } => {
                Ok(reqwest::blocking::Body::sized(self.reader()?, *len as u64))
            }
        }
    }
    fn write_to(&self, out: &mut File) -> Result<()> {
        match self {
            Self::Small(b) => b.write_to(out),
            Self::Staged { len, .. } => {
                ensure!(
                    io::copy(&mut self.reader()?, out)? == *len as u64,
                    "short staged INSERT"
                );
                Ok(())
            }
        }
    }
}

fn offset(n: usize, size: usize) -> Result<usize> {
    ensure!(
        n > 0 && n <= MAX_CATALOG_BYTES,
        "invalid insert catalog size"
    );
    let offset = OVERHEAD + n;
    ensure!(
        size > 0 && size <= MAX_OBJECT - offset,
        "invalid encoded insert size"
    );
    Ok(offset)
}

pub(super) fn encode(
    path: &str,
    intent: Graph,
    id: [u8; 16],
    catalog: &[u8],
    mut data: SegmentBuffer,
) -> Result<Body> {
    let size = data.len();
    ensure!(
        catalog.len() <= MAX_OBJECT - OVERHEAD && size <= MAX_OBJECT - OVERHEAD - catalog.len(),
        RequestError::InsertObjectTooLarge
    );
    let start = offset(catalog.len(), size)?;
    if size + start > data.chunk && data.file.is_none() {
        data.spill()?;
    }
    let SegmentBuffer {
        hash,
        memory: mut data,
        file,
        chunk,
        ..
    } = data;
    let hash = hash.finalize();
    data.try_reserve_exact(start)?;
    data.resize(data.len() + start, 0);
    if file.is_none() {
        data.copy_within(..size, start);
    }
    data[..8].copy_from_slice(MAGIC);
    data[8..40].copy_from_slice(&intent);
    data[40..56].copy_from_slice(&id);
    data[56..88].copy_from_slice(&hash);
    data[88..96].copy_from_slice(&(size as u64).to_le_bytes());
    data[96..100].copy_from_slice(&(catalog.len() as u32).to_le_bytes());
    data[HEADER..start - 32].copy_from_slice(catalog);
    let digest = Sha256::new()
        .chain_update(path)
        .chain_update(&data[..start - 32])
        .finalize();
    data[start - 32..start].copy_from_slice(&digest);
    Ok(match file {
        Some(file) => Body::Staged {
            prefix: data.into(),
            file,
            len: size + start,
            chunk,
        },
        None => Body::Small(data.into()),
    })
}

// INS4 adds a length and a sealed revision between the fixed header and
// the catalog. Both sizes are available in the first prefix read.
fn extra_bytes(b: &[u8]) -> Result<usize> {
    if !b.starts_with(REVISED) {
        return Ok(0);
    }
    let n = u32::from_le_bytes(
        b.get(100..104)
            .context("short revision length")?
            .try_into()?,
    ) as usize;
    ensure!((40..=revisions::LIMIT).contains(&n), "bad revision length");
    Ok(n + 4)
}

pub(super) fn catalog_bytes(b: &Bytes, n: usize) -> Result<Bytes> {
    let start = HEADER + extra_bytes(b)?;
    ensure!(start + n + 32 <= b.len(), "short insert catalog");
    Ok(b.slice(start..start + n))
}

pub(super) fn revision(b: &Bytes) -> Result<Option<Bytes>> {
    let extra = extra_bytes(b)?;
    if extra == 0 {
        return Ok(None);
    }
    ensure!(HEADER + extra <= b.len(), "short embedded revision");
    Ok(Some(b.slice(HEADER + 4..HEADER + extra)))
}

pub(super) fn embed(body: &mut Body, path: &str, revision: Bytes, chunk: usize) -> Result<bool> {
    let extra = 4 + revision.len();
    if body.len() + extra > MAX_OBJECT
        || (matches!(body, Body::Small(_)) && body.len() + extra > chunk)
    {
        return Ok(false);
    }
    let payload = match body {
        Body::Small(b) => b,
        Body::Staged { prefix, len, .. } => {
            *len += extra;
            prefix
        }
    };
    let start = bounds(payload)?.0 + extra;
    let mut data = Vec::from(std::mem::take(payload));
    let old = data.len();
    data.try_reserve_exact(extra)?;
    data.resize(old + extra, 0);
    data.copy_within(HEADER..old, HEADER + extra);
    data[..8].copy_from_slice(REVISED);
    data[100..104].copy_from_slice(&u32::try_from(revision.len())?.to_le_bytes());
    data[104..HEADER + extra].copy_from_slice(&revision);
    let digest = Sha256::new()
        .chain_update(path)
        .chain_update(&data[..start - 32])
        .finalize();
    data[start - 32..start].copy_from_slice(&digest);
    *payload = data.into();
    Ok(true)
}

fn bounds(b: &[u8]) -> Result<(usize, usize)> {
    ensure!(b.len() >= HEADER, "short insert header");
    let size = usize::try_from(u64::from_le_bytes(b[88..96].try_into()?))?;
    let n = u32::from_le_bytes(b[96..100].try_into()?) as usize;
    let start = offset(n, size)?;
    let extra = extra_bytes(b)?;
    ensure!(extra <= MAX_OBJECT - start - size, "invalid revision size");
    Ok((start + extra, size))
}

// A warm large insert must not pin the whole upload behind a small slice.
pub(super) fn cached_upload(body: &Body) -> Option<Bytes> {
    let data = match body {
        Body::Small(data) => data,
        Body::Staged { prefix, .. } => {
            return (prefix.len() < super::delta::CACHE).then(|| prefix.clone());
        }
    };
    if data.len() <= crate::reader::SMALL as usize {
        return Some(data.clone());
    }
    let start = bounds(data).ok()?.0;
    (start < super::delta::CACHE).then(|| Bytes::copy_from_slice(&data[..start]))
}

pub(super) fn load(db: &Backend, path: &str) -> Result<Bytes> {
    try_load(db, path)?.context("missing immutable insert")
}

pub(super) fn try_load(db: &Backend, path: &str) -> Result<Option<Bytes>> {
    let Some((mut bytes, total)) = db.physical_prefix(path, FIRST_READ, MAX_OBJECT)? else {
        return Ok(None);
    };
    ensure!(bytes.len() >= OVERHEAD, "truncated insert");
    if bytes.starts_with(LEGACY) {
        ensure!(
            total <= OVERHEAD + MAX_CATALOG_BYTES + (64 << 10),
            "invalid legacy size"
        );
        if total > bytes.len() {
            bytes = db
                .read_physical(path, total)?
                .context("missing legacy insert")?
                .0;
        }
        storage::open(path, bytes.clone(), LEGACY)?;
        ensure!(bytes.len() >= OVERHEAD, "short legacy insert");
        return Ok(Some(bytes));
    }
    let magic = if bytes.starts_with(REVISED) {
        REVISED
    } else {
        MAGIC
    };
    ensure!(bytes.starts_with(magic), "invalid insert version");
    let (start, size) = bounds(&bytes)?;
    ensure!(start + size == total, "insert length mismatch");
    if start > bytes.len() {
        let tail = db.physical_range(
            path,
            bytes.len() as u64,
            start - bytes.len(),
            total as u64,
            false,
        )?;
        let mut joined = Vec::with_capacity(start);
        joined.extend_from_slice(&bytes);
        joined.extend_from_slice(&tail);
        bytes = joined.into();
    }
    storage::open(path, bytes.slice(..start), magic)?;
    if bytes.len() == total {
        ensure!(
            Sha256::digest(&bytes[start..])[..] == bytes[56..88],
            "bad inline RDF"
        );
    } else {
        bytes.truncate(start);
    }
    Ok(Some(bytes))
}

pub(super) fn source(path: String, bytes: &Bytes, n: usize, size: u64) -> Result<Source> {
    let size = usize::try_from(size)?;
    if bytes.starts_with(LEGACY) {
        let body = bytes.slice(HEADER + n..bytes.len() - 32);
        if size <= 64 << 10 {
            ensure!(
                body.len() == size && Sha256::digest(&body)[..] == bytes[56..88],
                "bad legacy RDF"
            );
            return Ok(Source::Inline(body));
        }
        ensure!(body.is_empty(), "unexpected legacy payload");
        return Ok(Source::Standalone);
    }
    let start = bounds(bytes)?.0;
    if bytes.len() == start {
        return Ok(Source::embedded(
            path,
            start as u64,
            size,
            (start + size) as u64,
        ));
    }
    ensure!(bytes.len() == start + size, "invalid cached insert");
    Ok(Source::Inline(bytes.slice(start..)))
}

/// When the object store does not acknowledge a checksum, retain the
/// immutable write protocol's full readback without a second full allocation.
pub(super) fn verify_upload(db: &Backend, blob: &Blob, chunk: usize) -> Result<()> {
    let mut digest = Sha256::new();
    let mut pos = 0;
    while pos < blob.bytes {
        let n = (blob.bytes - pos)
            .min(crate::reader::DEFAULT_RANGE)
            .min(chunk as u64) as usize;
        let actual = db.physical_range(&blob.name, pos, n, blob.bytes, false)?;
        ensure!(actual.len() == n, "short INSERT readback");
        digest.update(&actual);
        pos += n as u64;
    }
    ensure!(
        hex::encode(digest.finalize()) == blob.digest,
        "INSERT readback mismatch"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_chunk_sizes_are_independent_of_the_object_limit() -> Result<()> {
        assert_eq!(chunk_bytes(None)?, 33_554_432);
        assert_eq!(chunk_bytes(Some(OsStr::new("65536")))?, 65536);
        assert_eq!(chunk_bytes(Some(OsStr::new("1073741824")))?, MAX_OBJECT);
        for bad in ["", "0", "-1", "1MiB", "1073741825", "18446744073709551616"] {
            assert!(chunk_bytes(Some(OsStr::new(bad))).is_err());
        }
        Ok(())
    }

    #[test]
    fn spilled_body_is_byte_identical_bounded_and_rewindable() -> Result<()> {
        fn body(chunk: usize) -> Result<Body> {
            let mut data = SegmentBuffer::new(chunk);
            data.write_all(&[21; 9])?;
            data.write_all(&[52; 246])?;
            encode("key", [4; 32], [5; 16], b"catalog", data)
        }
        let Body::Small(expected) = body(394)? else {
            panic!("unexpected spill")
        };
        // 393 spills only when accounting for the prefix. 7 splits both
        // prefix and RDF. A second attempt cannot move the first cursor.
        for chunk in [1, 7, 128, 255, 393] {
            let staged = body(chunk)?;
            assert_eq!(staged.len(), expected.len());
            assert_eq!(
                staged.digest()?,
                super::super::super::backend::sha(&expected)
            );
            let mut a = staged.reader()?;
            let mut b = staged.reader()?;
            let mut first = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = a.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                assert!(n <= chunk);
                first.extend_from_slice(&buf[..n]);
                b.read_exact(&mut buf[..n])?;
                assert_eq!(&buf[..n], &first[first.len() - n..]);
            }
            assert_eq!(first, expected);
            assert_eq!(b.read(&mut buf)?, 0);
            let mut dest = tempfile::tempfile()?;
            staged.write_to(&mut dest)?;
            assert_eq!(dest.metadata()?.len(), expected.len() as u64);
            if let Some(prefix) = cached_upload(&staged) {
                assert_eq!(prefix, expected.slice(..139));
            } else {
                panic!("missing small catalog");
            }
        }
        Ok(())
    }

    #[test]
    fn revised_staged_body_keeps_the_rdf_range_and_exact_object_limit() -> Result<()> {
        let mut data = SegmentBuffer::new(32);
        data.write_all(&[42; 8192])?;
        let mut staged = encode("key", [1; 32], [2; 16], b"catalog", data)?;
        let rev = Bytes::from(vec![5; 5000]);
        assert!(embed(&mut staged, "key", rev.clone(), 32)?);
        let mut raw = Vec::new();
        staged.reader()?.read_to_end(&mut raw)?;
        assert_eq!(raw.len(), staged.len());
        let bytes = Bytes::from(raw);
        let (start, size) = bounds(&bytes)?;
        assert_eq!(start, 132 + 7 + 4 + rev.len());
        assert_eq!(size, 8192);
        assert_eq!(revision(&bytes)?, Some(rev));
        assert_eq!(catalog_bytes(&bytes, 7)?, "catalog");
        assert_eq!(&bytes[start..], &[42; 8192]);
        storage::open("key", bytes.slice(..start), REVISED)?;
        let mut header = bytes[..104].to_vec();
        header[88..96].copy_from_slice(&((MAX_OBJECT - start) as u64).to_le_bytes());
        assert!(bounds(&header).is_ok());
        header[88..96].copy_from_slice(&((MAX_OBJECT - start + 1) as u64).to_le_bytes());
        assert!(bounds(&header).is_err());
        Ok(())
    }

    #[test]
    fn object_limit_includes_the_metadata_and_checksum() {
        let n = 733;
        let exact = MAX_OBJECT - OVERHEAD - n;
        assert_eq!(offset(n, exact).unwrap() + exact, 1_073_741_824);
        assert!(offset(n, exact + 1).is_err());
        assert!(offset(n, usize::MAX).is_err());
        assert!(offset(MAX_CATALOG_BYTES + 1, 1).is_err());
    }
}
