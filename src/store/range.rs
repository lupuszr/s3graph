//! Proofs belong to one immutable transport response. A new download,
//! including one for the same key, always starts with no verified pages.
use crate::format::Pin;
use anyhow::{Context, Result};
use bytes::Bytes;
use std::{
    ops::{Deref, Range},
    sync::{Arc, Mutex},
};

#[derive(Debug, PartialOrd, Ord, PartialEq, Eq)]
struct Verified {
    start: u32,
    len: u32,
    digest: [u8; 32],
}

#[derive(Debug)]
struct Checks {
    limit: usize,
    pages: Mutex<Vec<Verified>>,
    #[cfg(test)]
    hashes: std::sync::atomic::AtomicUsize,
}

/// A raw RDF range, optionally backed by a shared verification cache.
/// Slices keep the original response-relative offset and verification state.
#[derive(Clone, Debug)]
pub struct ReadRange {
    bytes: Bytes,
    start: usize,
    checks: Option<Arc<Checks>>,
}

impl From<Bytes> for ReadRange {
    fn from(bytes: Bytes) -> Self {
        Self {
            bytes,
            start: 0,
            checks: None,
        }
    }
}

impl Deref for ReadRange {
    type Target = Bytes;
    fn deref(&self) -> &Bytes {
        &self.bytes
    }
}

impl ReadRange {
    // Reserve a bounded allowance inside the raw LRU charge. Only allocate
    // the table after the first success. Dense ranges can always reverify.
    fn slots(len: usize) -> usize {
        len.div_ceil(512).min(1024)
    }
    pub(crate) fn allowance(len: usize) -> usize {
        let n = Self::slots(len);
        size_of::<Checks>() + 2 * size_of::<usize>() + n * size_of::<Verified>()
    }
    pub(crate) fn retained(bytes: Bytes) -> Self {
        let limit = Self::slots(bytes.len());
        let checks = Some(Arc::new(Checks {
            limit,
            pages: Mutex::new(Vec::new()),
            #[cfg(test)]
            hashes: Default::default(),
        }));
        Self {
            bytes,
            start: 0,
            checks,
        }
    }
    pub(crate) fn into_bytes(self) -> Bytes {
        self.bytes
    }
    pub(crate) fn subrange(&self, r: Range<usize>) -> Self {
        let bytes = self.bytes.slice(r.clone());
        Self {
            bytes,
            start: self.start + r.start,
            checks: self.checks.clone(),
        }
    }

    pub(crate) fn verified_slice(&self, start: usize, pin: &Pin) -> Result<Bytes> {
        let end = start
            .checked_add(pin.1 as usize)
            .context("range overflow")?;
        let data = self.bytes.get(start..end).context("page outside range")?;
        self.verify(start, data, pin)?;
        Ok(self.bytes.slice(start..end))
    }

    fn verify(&self, start: usize, data: &[u8], pin: &Pin) -> Result<()> {
        let Some(checks) = &self.checks else {
            return pin.verify(data);
        };
        let key = Verified {
            start: u32::try_from(self.start + start)?,
            len: pin.1,
            digest: pin.3,
        };
        // Serialize only checks on this response. No I/O, decompression,
        // or acquisition of the database LRU mutex while holding this lock.
        let mut pages = checks.pages.lock().unwrap();
        let Err(index) = pages.binary_search(&key) else {
            return Ok(());
        };
        #[cfg(test)]
        checks
            .hashes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if pages.len() == checks.limit {
            drop(pages);
            return pin.verify(data);
        }
        pin.verify(data)?;
        if pages.is_empty() {
            pages.reserve_exact(checks.limit);
        }
        pages.insert(index, key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, atomic::Ordering};

    impl ReadRange {
        fn count(&self) -> usize {
            self.checks.as_ref().unwrap().hashes.load(Ordering::Relaxed)
        }
    }

    #[test]
    fn coalesced_pages_require_a_matching_slice_and_digest() -> Result<()> {
        let mut raw = vec![0; 2048];
        raw[40..44].copy_from_slice(b"page");
        raw[100..104].copy_from_slice(b"next");
        let buf = ReadRange::retained(raw.into());
        let a = buf.subrange(30..65).subrange(10..14);
        let b = buf.subrange(100..104);
        let pin = Pin::new(0, b"page", 4)?;
        assert_eq!(a.verified_slice(0, &pin)?.as_ptr(), buf[40..].as_ptr());
        assert_eq!(&buf.verified_slice(40, &pin)?[..], b"page");
        assert_eq!(a.count(), 1);
        // Same segment-local offset and length, different physical bytes.
        assert!(b.verified_slice(0, &pin).is_err());
        assert!(b.verified_slice(0, &pin).is_err());
        assert_eq!(buf.count(), 3);
        let other = Pin::new(0, b"next", 4)?;
        b.verified_slice(0, &other)?;
        assert!(a.verified_slice(0, &other).is_err());
        let mut short = pin;
        short.1 -= 1;
        assert!(a.verified_slice(0, &short).is_err());
        assert!(a.verified_slice(2, &short).is_err());
        assert!(a.verified_slice(usize::MAX, &short).is_err());
        assert_eq!(buf.count(), 6);
        Ok(())
    }

    #[test]
    fn concurrent_clones_verify_the_first_page_once() -> Result<()> {
        let buf = ReadRange::retained(vec![8; 8192].into());
        let pin = Pin::new(0, &buf, 8192)?;
        let start = Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let (start, pin, bytes) = (&start, &pin, buf.clone());
                scope.spawn(move || {
                    start.wait();
                    assert_eq!(
                        bytes.verified_slice(0, pin).unwrap().as_ptr(),
                        bytes.as_ptr()
                    );
                });
            }
        });
        assert_eq!(buf.count(), 1);
        Ok(())
    }

    #[test]
    fn a_full_table_keeps_verifying_uncached_slices() -> Result<()> {
        let buf = ReadRange::retained(Bytes::from_static(b"onetwo"));
        let one = Pin::new(0, b"one", 3)?;
        let two = Pin::new(0, b"two", 3)?;
        buf.verified_slice(0, &one)?;
        for _ in 0..2 {
            buf.verified_slice(0, &one)?;
            buf.verified_slice(3, &two)?;
            assert!(buf.verified_slice(3, &one).is_err());
        }
        assert_eq!(buf.count(), 5);
        assert_eq!(buf.checks.as_ref().unwrap().pages.lock().unwrap().len(), 1);
        Ok(())
    }
}
