//! One physical publication, one durable receipt and history root per update.
//! Only the last root is exposed through HEAD. Reads of earlier versions use
//! the same history index as individual commits.
use super::{
    Commit, Conflict, Database, Head, InsertFilter, Lease, Medium, RequestError, Transaction,
    history, insert, publish, tree,
};
use anyhow::{Context, Result};
use rayon::prelude::*;
use sha2::Digest;
use std::{fs::File, sync::Arc};

/// Each entry is a separate logical transaction with its own idempotency key.
#[derive(Clone, Copy)]
pub enum GroupUpdate<'a> {
    Batch {
        id: &'a str,
        updates: &'a [String],
    },
    Sparql {
        id: &'a str,
        text: &'a str,
    },
    NQuads {
        id: &'a str,
        bytes: &'a [u8],
    },
    Upload {
        id: &'a str,
        data: &'a super::PreparedUpload,
    },
}

/// A pinned base for an ordered group. Dropping it publishes nothing.
#[must_use]
pub struct CommitGroup {
    writer_usage: Option<super::query_pin::Usage>,
    speculative: bool,
    lease: Arc<Lease>,
    head: Head,
    tag: Option<String>,
    cache: tree::Cache,
    skipped_bytes: u64,
    skipped_triples: u64,
}

impl Database {
    /// Pin the base for a conditional publication. With writer HEAD reuse
    /// enabled, this base may be speculative until the group commits.
    pub fn begin_group(&self) -> Result<CommitGroup> {
        let (lease, usage) = self.writer_lease()?;
        let (head, tag, speculative) = self.writer_base(usage.as_ref())?;
        Ok(CommitGroup {
            writer_usage: usage,
            speculative,
            lease,
            head,
            tag,
            cache: tree::Cache::group(),
            skipped_bytes: 0,
            skipped_triples: 0,
        })
    }
}

impl CommitGroup {
    /// Evaluate in slice order. A rejected request consumes no version and
    /// cannot leak its edits to peers. An outer error covers the entire group.
    /// Retry a definite Conflict on a new base with the same IDs and bodies.
    /// Pass None for indexed membership, or an explicit filter override.
    pub fn commit(
        mut self,
        requests: &[GroupUpdate<'_>],
        mut filter: Option<&mut InsertFilter>,
    ) -> Result<Vec<Result<Commit>>> {
        let base = self.head.version;
        let mut results = Vec::with_capacity(requests.len());
        // Only parsing is independent. Bound the number of live dictionaries
        // even if an API caller supplies a large slice. Terms borrow the bodies.
        for chunk in requests.chunks(8) {
            fn parse<'a>(request: &GroupUpdate<'a>) -> Result<Option<insert::Graphs<'a>>> {
                match request {
                    GroupUpdate::Sparql { text, .. } => insert::parse(text),
                    GroupUpdate::Batch { .. }
                    | GroupUpdate::NQuads { .. }
                    | GroupUpdate::Upload { .. } => Ok(None),
                }
            }
            let prepared: Vec<_> = if chunk.len() == 1 {
                vec![parse(&chunk[0])]
            } else {
                chunk.par_iter().map(parse).collect()
            };
            for (&request, parsed) in chunk.iter().zip(prepared) {
                let result = self.stage(request, parsed, filter.as_deref_mut());
                match result {
                    Err(e)
                        if !e.is::<RequestError>() && !e.is::<spargebra::SparqlSyntaxError>() =>
                    {
                        return Err(e);
                    }
                    other => results.push(other),
                }
            }
        }
        if self.head.version == base {
            // Requests can join while HEAD is being read. A graph-dependent
            // rejection still needs a linearization point after admission.
            if (self.speculative || results.iter().any(Result::is_err))
                && Head::read(&self.lease.backend)?.1 != self.tag
            {
                return Err(Conflict.into());
            }
            return Ok(results);
        }
        let db = &self.lease.backend;
        match publish(
            db,
            &self.head,
            self.tag.as_deref(),
            self.writer_usage.as_ref(),
        ) {
            Ok(true) => (),
            Ok(false) => return Err(Conflict.into()),
            Err(e) => {
                // A timeout is not evidence of a lost CAS. Require the exact
                // immutable final root, even if another writer advanced HEAD.
                let msg = "group outcome uncertain: retry with the same IDs and contents";
                if !history::published(db, &self.head).context(msg)? {
                    return Err(e.context(msg));
                }
                if let Medium::Disk(dir) = &db.storage
                    && !db.optimistic_write
                {
                    File::open(dir)?.sync_all()?;
                }
                for commit in results.iter_mut().flatten() {
                    commit.replayed = true;
                }
            }
        }
        db.count(|io| {
            io.deduplicated_bytes += self.skipped_bytes;
            io.deduplicated_triples += self.skipped_triples;
        });
        Ok(results)
    }

    fn stage<'a>(
        &mut self,
        request: GroupUpdate<'a>,
        parsed: Result<Option<insert::Graphs<'a>>>,
        filter: Option<&mut InsertFilter>,
    ) -> Result<Commit> {
        let id = match request {
            GroupUpdate::Batch { id, .. }
            | GroupUpdate::Sparql { id, .. }
            | GroupUpdate::NQuads { id, .. }
            | GroupUpdate::Upload { id, .. } => id,
        };
        let mut tx = Transaction::begin_on(
            self.lease.clone(),
            self.head.clone(),
            None,
            id,
            std::mem::replace(&mut self.cache, tree::Cache::group()),
        )?;
        match request {
            GroupUpdate::Batch { updates, .. } => tx.apply_batch(updates)?,
            GroupUpdate::Sparql { text, .. } => {
                tx.apply_sparql(text, filter, || parsed)?;
            }
            GroupUpdate::Upload { data, .. } => tx.apply_upload(data, filter)?,
            GroupUpdate::NQuads { bytes, .. } => {
                tx.nquads(bytes, filter)?;
            }
        }
        let intent = hex::encode(tx.intent.clone().finalize());
        if let Some(c) = tx.replay_receipt(&tx.work, &intent, 0)? {
            return Ok(c);
        }
        tx.verify_staged()?;
        self.head = tx.write_version(&intent)?;
        self.cache = tx.state.into_cache();
        self.skipped_bytes += tx.skipped_bytes;
        self.skipped_triples += tx.skipped_triples;
        Ok(Commit {
            revision: None,
            version: self.head.version,
            replayed: false,
            conflicts: 0,
        })
    }
}
