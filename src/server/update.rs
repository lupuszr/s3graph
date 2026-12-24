use anyhow::Result;
use s3graph::tx::{Commit, Conflict, Database, Transaction};
use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

pub(super) fn backoff(retries: u32) {
    let jitter = rand::random_range(1..=(1_u64 << retries.min(6)));
    std::thread::sleep(Duration::from_millis(jitter));
}

/// Runs on the blocking worker. Only a failed publication with a definite
/// conflict is safe to retry. The request ID and body stay fixed throughout.
pub(super) fn commit(
    db: &Database,
    id: &str,
    max_retries: u32,
    counter: &AtomicU64,
    mut apply: impl FnMut(&mut Transaction) -> Result<()>,
) -> Result<(Commit, u32)> {
    let mut retries = 0;
    loop {
        let mut tx = db.begin(id)?;
        apply(&mut tx)?;
        // Blind appends already rebase their staged blobs inside commit().
        let retry = !tx.is_append_only() && retries < max_retries;
        match tx.commit() {
            Ok(committed) => return Ok((committed, retries)),
            Err(e) if retry && e.is::<Conflict>() => {
                retries += 1;
                counter.fetch_add(1, Relaxed);
                backoff(retries);
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use s3graph::query::Answer;

    #[test]
    fn stale_where_is_recomputed_and_replay_preserves_the_receipt() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        db.update("seed", "INSERT DATA { <urn:s> <urn:value> 1 }")?;
        let copy = "INSERT { <urn:copy> <urn:value> ?v } WHERE { <urn:s> <urn:value> ?v }";
        let counter = AtomicU64::default();
        let (c, retries) = commit(&db, "copy", 1, &counter, |tx| {
            tx.apply(copy)?;
            if tx.base_version() == 1 {
                db.update(
                    "race",
                    "CLEAR DEFAULT; INSERT DATA { <urn:s> <urn:value> 2 }",
                )?;
            }
            Ok(())
        })?;
        assert_eq!((c.version, retries, c.replayed), (3, 1, false));
        let (c, retries) = commit(&db, "copy", 1, &counter, |tx| tx.apply(copy))?;
        assert_eq!((c.version, retries, c.replayed), (3, 0, true));
        let snap = db.snapshot(None)?;
        assert_eq!(snap.version, 3);
        assert_eq!(
            snap.query("ASK { <urn:copy> <urn:value> 2 }")?,
            Answer::Ask(true)
        );
        assert_eq!(
            snap.query("ASK { <urn:copy> <urn:value> 1 }")?,
            Answer::Ask(false)
        );
        let err = commit(&db, "copy", 1, &counter, |tx| tx.apply("DROP ALL")).unwrap_err();
        assert!(err.is::<s3graph::tx::RequestError>());
        assert_eq!(counter.load(Relaxed), 1);
        Ok(())
    }

    #[test]
    fn stale_writes_stop_at_the_configured_bound() -> Result<()> {
        for max in [0, 2] {
            let dir = tempfile::tempdir()?;
            let db = Database::local(dir.path())?;
            let counter = AtomicU64::default();
            let err = commit(&db, "loser", max, &counter, |tx| {
                tx.apply("CLEAR DEFAULT")?;
                db.update(
                    &format!("race-{}", tx.base_version()),
                    "INSERT DATA { <urn:s> <urn:p> 1 }",
                )?;
                Ok(())
            })
            .unwrap_err();
            assert!(err.is::<Conflict>());
            assert_eq!(counter.load(Relaxed), u64::from(max));
            let snap = db.snapshot(None)?;
            assert_eq!(snap.version, u64::from(max) + 1);
            assert_eq!(snap.query("ASK { <urn:s> <urn:p> 1 }")?, Answer::Ask(true));
        }
        Ok(())
    }

    #[test]
    fn indexed_partial_overlap_retries_after_a_concurrent_mask() -> Result<()> {
        let root = tempfile::tempdir()?;
        let db = Database::local(root.path())?;
        db.update("seed", "INSERT DATA { <urn:s> <urn:p> 1, 2 }")?;
        let counter = AtomicU64::default();
        let (receipt, retries) = commit(&db, "mix", 1, &counter, |tx| {
            tx.apply("INSERT DATA { <urn:s> <urn:p> 1, 3 }")?;
            if tx.base_version() == 1 {
                db.update("delete", "DELETE DATA { <urn:s> <urn:p> 1 }")?;
            }
            Ok(())
        })?;
        assert_eq!((receipt.version, retries), (3, 1));
        assert_eq!(
            db.snapshot(None)?
                .query("ASK { <urn:s> <urn:p> 1, 2, 3 }")?,
            Answer::Ask(true)
        );
        Ok(())
    }
}
