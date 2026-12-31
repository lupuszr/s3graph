//! Immutable checkpoint payloads followed by a sorted routing run. An
//! occasional binary carry merges only directory bytes, never old payloads.
//! The latest HEAD contains the run references, not a chain of old HEADs.
use super::*;
use crate::format::take;

pub(in crate::tx) const MAGIC: &[u8; 8] = b"R226LOG2";
const PACK_MAGIC: &[u8; 8] = b"R226PK01";
const KEY: usize = 17;
const ROW: usize = KEY + 16 + 3 * 4;
// Reach this soft budget and new objects use ordinary standalone writes.
// GC can reclaim directory space. The number of RDF versions is unbounded.
const BUDGET: usize = 8 << 20;
const MAX_PACK: usize = 8 + MAX_BYTES * 2 + BUDGET;
const LEVELS: usize = 20;

#[derive(Clone, Default)]
pub(in crate::tx) struct Directory(Vec<Run>);
#[derive(Clone)]
struct Run {
    level: u8,
    id: [u8; 16],
    total: u32,
    digest: [u8; 32],
    rows: Bytes,
}

#[derive(Clone)]
pub(in crate::tx) struct Location {
    pub name: String,
    pub start: u64,
    pub size: usize,
    pub total: u64,
}
fn key(id: &[u8]) -> String {
    format!("{}{}", super::super::backend::PACK, hex::encode(id))
}
fn number(row: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes(row[pos..pos + 4].try_into().unwrap())
}
fn validate_rows(rows: &[u8]) -> Result<()> {
    let mut last = None;
    for r in rows.chunks_exact(ROW) {
        let start = number(r, 33) as usize;
        let size = number(r, 37) as usize;
        let total = number(r, 41) as usize;
        ensure!(
            r[0] <= 1
                && last.is_none_or(|prev| prev < &r[..KEY])
                && (1..=MAX_BYTES).contains(&size)
                && start >= PACK_MAGIC.len()
                && total <= MAX_PACK
                && start.checked_add(size).is_some_and(|end| end <= total),
            "invalid checkpoint directory row"
        );
        last = Some(&r[..KEY]);
    }
    Ok(())
}
impl Directory {
    pub(in crate::tx) fn protect(&self, candidates: &mut std::collections::HashSet<String>) {
        for run in &self.0 {
            candidates.remove(&key(&run.id));
            for row in run.rows.chunks_exact(ROW) {
                candidates.remove(&key(&row[KEY..KEY + 16]));
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        Self::encode_runs(out, &self.0);
    }
    fn encode_runs(out: &mut Vec<u8>, runs: &[Run]) {
        out.push(runs.len() as u8);
        for run in runs {
            out.push(run.level);
            out.extend(run.id);
            out.extend(run.total.to_le_bytes());
            out.extend((run.rows.len() as u32).to_le_bytes());
            out.extend(run.digest);
        }
    }
    pub(super) fn read(db: &Backend, input: &mut &[u8]) -> Result<Self> {
        Self::read_runs(db, input, false)
    }
    fn read_runs(db: &Backend, input: &mut &[u8], allow_empty: bool) -> Result<Self> {
        let count = take::<1>(input)?[0] as usize;
        ensure!(
            (allow_empty || count > 0) && count <= LEVELS,
            "invalid checkpoint run count"
        );
        let mut result = Self::default();
        let mut budget = BUDGET;
        for _ in 0..count {
            let level = take::<1>(input)?[0];
            let id = take::<16>(input)?;
            let total = u32::from_le_bytes(take(input)?);
            let len = u32::from_le_bytes(take(input)?) as usize;
            let digest = take::<32>(input)?;
            budget = budget
                .checked_sub(len)
                .context("checkpoint directory exceeds budget")?;
            ensure!(
                (level as usize) < LEVELS
                    && result.0.last().is_none_or(|r| r.level < level)
                    && len > 0
                    && len.is_multiple_of(ROW)
                    && (len + PACK_MAGIC.len()..=MAX_PACK).contains(&(total as usize)),
                "invalid checkpoint run"
            );
            let rows = {
                let b = db.physical_range(
                    &key(&id),
                    u64::from(total) - len as u64,
                    len,
                    total.into(),
                    false,
                )?;
                ensure!(
                    Sha256::digest(&b)[..] == digest,
                    "checkpoint directory digest mismatch"
                );
                validate_rows(&b)?;
                b
            };
            result.0.push(Run {
                level,
                id,
                total,
                digest,
                rows,
            });
        }
        Ok(result)
    }
    pub(super) fn lookup(&self, name: &str) -> Result<Option<Location>> {
        if self.is_empty() {
            return Ok(None);
        }
        let mut needle = [0; KEY];
        needle[0] = u8::from(name.starts_with(VERSION));
        let prefix = if needle[0] == 0 { DATA } else { VERSION };
        hex::decode_to_slice(&name[prefix.len()..], &mut needle[1..])?;
        for run in &self.0 {
            let rows = run.rows.as_chunks::<ROW>().0;
            if let Ok(i) = rows.binary_search_by(|r| r[..KEY].cmp(&needle)) {
                let r = &rows[i];
                return Ok(Some(Location {
                    name: key(&r[KEY..33]),
                    start: number(r, 33).into(),
                    size: number(r, 37) as usize,
                    total: number(r, 41).into(),
                }));
            }
        }
        Ok(None)
    }
    pub(super) fn size(&self) -> usize {
        self.0.iter().map(|r| r.rows.len()).sum()
    }
    // Include the staged commit in the checkpoint when crossing the bound.
    // A losing CAS can only orphan an immutable pack with a fresh random ID.
    pub(super) fn append(
        &mut self,
        db: &Backend,
        old: &BTreeMap<String, Bytes>,
        pending: &BTreeMap<String, Bytes>,
    ) -> Result<bool> {
        let n = old.len() + pending.len();
        if n == 0 {
            return Ok(true);
        }
        if self.size() + n * ROW > BUDGET {
            return Ok(false);
        }
        let carry = self
            .0
            .iter()
            .enumerate()
            .take_while(|(i, r)| *i == r.level as usize)
            .count();
        let id: [u8; 16] = rand::random();
        let mut payload = PACK_MAGIC.to_vec();
        let mut rows = Vec::<[u8; ROW]>::with_capacity(n);
        for (name, body) in old.iter().chain(pending) {
            let mut r = [0; ROW];
            let (kind, raw) = object_id(name)?;
            r[0] = kind;
            r[1..KEY].copy_from_slice(&raw);
            r[KEY..33].copy_from_slice(&id);
            r[33..37].copy_from_slice(&(payload.len() as u32).to_le_bytes());
            r[37..41].copy_from_slice(&(body.len() as u32).to_le_bytes());
            payload.extend_from_slice(body);
            rows.push(r);
        }
        for run in &self.0[..carry] {
            rows.extend_from_slice(run.rows.as_chunks::<ROW>().0);
        }
        let total = (payload.len() + rows.len() * ROW) as u32;
        for r in &mut rows[..n] {
            r[41..].copy_from_slice(&total.to_le_bytes());
        }
        let run = store(db, id, carry as u8, payload, rows)?;
        self.0.splice(..carry, [run]);
        Ok(true)
    }
}
fn store(
    db: &Backend,
    id: [u8; 16],
    level: u8,
    mut payload: Vec<u8>,
    mut rows: Vec<[u8; ROW]>,
) -> Result<Run> {
    rows.sort_unstable();
    let rows = Bytes::from(rows.into_flattened());
    validate_rows(&rows)?;
    let digest = Sha256::digest(&rows).into();
    payload.extend_from_slice(&rows);
    ensure!(
        payload.len() <= MAX_PACK && (level as usize) < LEVELS,
        "checkpoint pack overflow"
    );
    let total = payload.len() as u32;
    db.copy_verified(&key(&id), Bytes::from(payload))?;
    Ok(Run {
        level,
        id,
        total,
        digest,
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_log_packed_directory_bounds_and_fallback() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = crate::tx::Database::local(dir.path())?;
        let mut row = [0; ROW];
        row[33..37].copy_from_slice(&8u32.to_le_bytes());
        row[37..41].copy_from_slice(&4u32.to_le_bytes());
        row[41..].copy_from_slice(&12u32.to_le_bytes());
        validate_rows(&row)?;
        assert!(validate_rows(&[row, row].concat()).is_err());
        row[0] = 2;
        assert!(validate_rows(&row).is_err());
        row[0] = 0;
        row[33..37].copy_from_slice(&9u32.to_le_bytes());
        assert!(validate_rows(&row).is_err());
        let mut header = vec![1, 0];
        header.extend([0u8; 16]);
        header.extend((MAX_PACK as u32).to_le_bytes());
        header.extend(((BUDGET + 1) as u32).to_le_bytes());
        header.extend([0u8; 32]);
        assert!(Directory::read(&db.0, &mut header.as_slice()).is_err());
        assert_eq!(db.take_io().reads, 0);
        let mut directory = Directory(vec![Run {
            level: 0,
            id: [0; 16],
            total: MAX_PACK as u32,
            digest: [0; 32],
            rows: Bytes::from(vec![0; BUDGET / ROW * ROW]),
        }]);
        let pending = BTreeMap::from([(format!("{DATA}{:032x}", 1), Bytes::from_static(b"abc"))]);
        assert!(!directory.append(&db.0, &BTreeMap::new(), &pending)?);
        assert_eq!(db.take_io().writes, 0);
        Ok(())
    }
}
