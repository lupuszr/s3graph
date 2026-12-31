//! Immutable graph tips carry a bounded set of small objects plus pack references.
use super::{
    Backend, Head,
    backend::{DATA, VERSION, matches_key, sha},
    manifest::Blob,
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
mod packed;
use packed::Directory;

fn object_id(name: &str) -> Result<(u8, [u8; 16])> {
    if let Some(id) = name.strip_prefix(DATA) {
        Ok((0, super::wire::raw(id)?))
    } else {
        Ok((
            1,
            super::wire::raw(name.strip_prefix(VERSION).context("invalid HEAD log key")?)?,
        ))
    }
}

const MAGIC: &[u8; 8] = b"R226LOG1";
const MAX_BYTES: usize = 1 << 20;
const MAX_ENTRIES: usize = 256;
const RECORD: usize = 1 + 16 + 4;
pub(super) const MAX_HEAD: usize = MAX_BYTES + 4096;

#[derive(Default, Clone)]
pub(super) struct Tail {
    pub(super) directory: Directory,
    items: BTreeMap<String, Bytes>,
    size: usize,
}
impl Tail {
    pub(super) fn graph_cache_charge(&self) -> usize {
        // Payload, retained routing rows and an allowance for map nodes,
        // object keys and run descriptors. Bytes owned elsewhere may overlap.
        self.size + self.items.len() * 192 + self.directory.size()
    }
    pub(super) fn try_stage(&mut self, blob: &Blob, data: &Bytes, limit: usize) -> Result<bool> {
        if self.size + RECORD + data.len() > limit || self.items.len() == MAX_ENTRIES {
            return Ok(false);
        }
        ensure!(sha(data) == blob.digest, "bad staged object");
        self.add(blob.name.clone(), data.clone())?;
        Ok(true)
    }
    fn add(&mut self, name: String, data: Bytes) -> Result<()> {
        ensure!(!data.is_empty() && self.items.len() < MAX_ENTRIES);
        self.size += RECORD + data.len();
        ensure!(
            self.size <= MAX_BYTES && self.items.insert(name, data).is_none(),
            "invalid HEAD log entry"
        );
        Ok(())
    }
    pub(super) fn encode(&self, base: Vec<u8>) -> Result<Vec<u8>> {
        if self.items.is_empty() && self.directory.is_empty() {
            return Ok(base);
        }
        let mut body = Vec::with_capacity(8 + base.len() + 2 + self.size + 32);
        let packed = !self.directory.is_empty();
        body.extend(if packed { packed::MAGIC } else { MAGIC });
        body.extend(base);
        if packed {
            self.directory.encode(&mut body);
        }
        body.extend(u16::try_from(self.items.len())?.to_le_bytes());
        for (key, data) in &self.items {
            let (kind, id) = object_id(key)?;
            body.push(kind);
            body.extend(id);
            body.extend(u32::try_from(data.len())?.to_le_bytes());
            body.extend_from_slice(data);
        }
        body.extend(Sha256::digest(&body));
        Ok(body)
    }
}

pub(super) fn decode(db: &Backend, body: Bytes) -> Result<Head> {
    let packed = body.starts_with(packed::MAGIC);
    if !packed && !body.starts_with(MAGIC) {
        return Head::validated(&body);
    }
    // The embedded R226HDR1 always has a root (96 bytes).
    ensure!(
        body.len() >= 8 + 96 + 2 + 32 && body.len() <= MAX_HEAD,
        "invalid HEAD log length"
    );
    let (payload, digest) = body.split_at(body.len() - 32);
    ensure!(
        Sha256::digest(payload)[..] == *digest,
        "HEAD log checksum mismatch"
    );
    ensure!(&payload[8..16] == b"R226HDR1");
    let mut head = Head::validated(&payload[8..104])?;
    let mut rest = &payload[104..];
    use crate::format::take;
    if packed {
        head.tail.directory = Directory::read(db, &mut rest)?;
    }
    let count = u16::from_le_bytes(take(&mut rest)?) as usize;
    ensure!((packed || count > 0) && count <= MAX_ENTRIES);
    for _ in 0..count {
        let prefix = match take::<1>(&mut rest)?[0] {
            0 => DATA,
            1 => VERSION,
            _ => anyhow::bail!("invalid HEAD log key type"),
        };
        let id = hex::encode(take::<16>(&mut rest)?);
        let len = u32::from_le_bytes(take(&mut rest)?) as usize;
        let start = payload.len() - rest.len();
        rest = rest.get(len..).context("truncated HEAD log entry")?;
        // A retained cache slice must not pin an entire HEAD per small
        // object. Split ownership once at remote decode, then borrow ranges.
        let data = if count == 1 {
            body.slice(start..start + len)
        } else {
            Bytes::copy_from_slice(&payload[start..start + len])
        };
        head.tail.add(format!("{prefix}{id}"), data)?;
    }
    ensure!(rest.is_empty(), "trailing HEAD log bytes");
    Ok(head)
}

#[derive(Default)]
pub(super) struct Log {
    pub limit: usize,
}
#[derive(Clone)]
pub(super) enum Source {
    Inline(Bytes),
    Packed(packed::Location),
    Standalone,
}

impl Source {
    pub(super) fn embedded(name: String, start: u64, size: usize, total: u64) -> Self {
        Self::Packed(packed::Location {
            name,
            start,
            size,
            total,
        })
    }
}

impl Backend {
    // Resolve under a single guard. A checkpoint can move inline data to a
    // pack between two otherwise independent lookups. Never hold it over I/O.
    pub(super) fn resolve(&self, key: &str) -> Result<Source> {
        if !key.starts_with(DATA) && !key.starts_with(VERSION) {
            return Ok(Source::Standalone);
        }
        if let Some(stage) = &self.stage
            && let Some(data) = stage.lock().unwrap().items.get(key)
        {
            return Ok(Source::Inline(data.clone()));
        }
        if let Some(view) = &self.branch {
            return view.resolve(key);
        }
        Ok(Source::Standalone)
    }
    pub(super) fn from_tail(tail: &Tail, key: &str) -> Result<Source> {
        if let Some(data) = tail.items.get(key) {
            return Ok(Source::Inline(data.clone()));
        }
        let Some(loc) = tail.directory.lookup(key)? else {
            return Ok(Source::Standalone);
        };
        Ok(Source::Packed(loc))
    }
    pub(super) fn copy_verified(&self, name: &str, data: Bytes) -> Result<()> {
        let blob = Blob {
            name: name.to_owned(),
            bytes: data.len() as u64,
            digest: sha(&data),
        };
        if !self.replicate_immutable(&blob, data.clone())? {
            // A duplicate, lost reply or missing checksum must be verified
            // against physical storage, bypassing the logical resolver.
            let (actual, _) = self
                .read_physical(name, data.len())?
                .context("checkpoint object missing")?;
            ensure!(actual == data, "checkpoint object mismatch");
        }
        Ok(())
    }
    pub(super) fn materialize(&self, tail: &Tail) -> Result<()> {
        let items: Vec<_> = tail.items.iter().collect();
        for batch in items.chunks(8) {
            batch
                .par_iter()
                .try_for_each(|&(name, data)| -> Result<()> {
                    ensure!(matches_key(name, DATA) || matches_key(name, VERSION));
                    self.copy_verified(name, data.clone())
                })?;
        }
        Ok(())
    }

    pub(super) fn prepare_tail(&self, next: &mut Head) -> Result<()> {
        // Only the new logical root may own the next physical pointer.
        let limit = self.log.limit;
        if limit == 0 && next.tail.items.is_empty() {
            return Ok(());
        }
        let pending = self
            .stage
            .as_ref()
            .map(|s| s.lock().unwrap().clone())
            .unwrap_or_default();
        let tail = &mut next.tail;
        let fits = |t: &Tail| {
            t.size + pending.size <= limit && t.items.len() + pending.items.len() <= MAX_ENTRIES
        };
        if (!fits(tail)
            || tail.size + pending.size == limit
            || tail.items.len() + pending.items.len() == MAX_ENTRIES)
            && tail.directory.append(self, &tail.items, &pending.items)?
        {
            tail.items.clear();
            tail.size = 0;
            return Ok(());
        }
        if !fits(tail) {
            self.materialize(tail)?;
            tail.items.clear();
            tail.size = 0;
        }
        for (key, bytes) in pending.items {
            tail.add(key, bytes)?;
        }
        Ok(())
    }
}
