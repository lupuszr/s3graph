//! Objects are immutable within a snapshot. A range must match exactly.
mod range;
use anyhow::{Result, ensure};
use bytes::Bytes;
pub use range::ReadRange;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};
pub trait Store: Sync {
    fn get(&self, name: &str, offset: u64, n: usize, total: u64) -> Result<Bytes>;
    /// Transaction stores can return the same immutable buffer across readers.
    /// Other stores verify each new read independently.
    fn get_range(&self, name: &str, offset: u64, n: usize, total: u64) -> Result<ReadRange> {
        self.get(name, offset, n, total).map(ReadRange::from)
    }
    /// Optional zero-I/O lookup inside a larger cached response. Consume
    /// the slice immediately so it cannot outlive the cache's byte charge.
    fn cached_subrange(
        &self,
        _name: &str,
        _offset: u64,
        _n: usize,
        _total: u64,
    ) -> Option<ReadRange> {
        None
    }
    fn remote(&self) -> bool {
        false
    }
}
pub struct Local(pub PathBuf);
impl Store for Local {
    fn get(&self, name: &str, offset: u64, n: usize, total: u64) -> Result<Bytes> {
        validate(offset, n, total)?;
        let mut f = File::open(self.0.join(name))?;
        ensure!(f.metadata()?.len() == total, "object size changed");
        f.seek(SeekFrom::Start(offset))?;
        let mut b = vec![0; n];
        f.read_exact(&mut b)?;
        Ok(b.into())
    }
}
pub fn validate(offset: u64, n: usize, total: u64) -> Result<()> {
    ensure!(
        n > 0
            && n <= crate::format::max_stored_bytes()
            && offset <= total
            && (n as u64) <= total - offset,
        "range outside object"
    );
    Ok(())
}
