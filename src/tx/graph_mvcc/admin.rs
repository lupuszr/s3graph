//! Administrative edits publish through the same epoch barrier as multi-graph updates.
use super::super::{
    Maintenance, Reader, Snapshot,
    projection::{IndexReport, Registry},
};
use super::*;
use std::path::Path;

impl GraphDatabase {
    pub(super) fn attach_projections(
        &self,
        cut: &Cut,
        reader: &mut Reader,
        manifest: Manifest,
        lease: Arc<Lease>,
    ) -> Result<()> {
        if cut.contains_key(&PROJECTIONS) {
            let branch = self.transaction(cut, PROJECTIONS, "view")?;
            reader.projections =
                Registry::open(&branch.lease.backend, branch.state.projection_root())
                    .map(|r| r.with_source(move |_| manifest.reader(lease.clone())));
        }
        Ok(())
    }
    pub(in crate::tx) fn projection_edit(
        &self,
        id: &str,
        record: &[u8],
        edit: impl FnOnce(&Database, &mut Transaction, &Snapshot) -> Result<(usize, usize)>,
    ) -> Result<IndexReport> {
        let _ticket = self.ticket()?;
        let _pin = self.db.lease()?;
        let _guard = self.local_guard()?;
        let (request, intent) = (graph(id), Sha256::digest(record).into());
        if let Some(commit) = self.replay(request, intent)? {
            return Ok(IndexReport {
                commit,
                embedded: None,
                reused: None,
            });
        }
        let counts = self.barrier(|mut cut| {
            let snapshot = self.view(Default::default(), &cut, None, None)?;
            let mut branch = self.transaction(&cut, PROJECTIONS, id)?;
            let hash = hex::encode(intent);
            if branch.replay_receipt(&branch.work, &hash, 0)?.is_some() {
                return Ok((None, None));
            }
            branch.append_only = false;
            let result = edit(self.database(), &mut branch, &snapshot)?;
            self.publish_private(&mut branch, PROJECTIONS, rand::random(), &mut cut, &hash)?;
            Ok((Some(result), Some(self.save_base(&cut)?)))
        })?;
        let version = self.record_cut(request, intent)?.version;
        Ok(IndexReport {
            commit: Commit {
                version,
                replayed: counts.is_none(),
                conflicts: 0,
            },
            embedded: counts.map(|v| v.0),
            reused: counts.map(|v| v.1),
        })
    }
    fn edit(
        &self,
        id: &str,
        record: &str,
        apply: impl FnOnce(&mut Transaction) -> Result<()>,
    ) -> Result<Commit> {
        let _ticket = self.ticket()?;
        let _pin = self.db.lease()?;
        let _guard = self.local_guard()?;
        let (request, intent) = (graph(id), graph(record));
        if let Some(c) = self.replay(request, intent)? {
            return Ok(c);
        }
        let mut commit = self.barrier(|mut cut| {
            let receipt = self.transaction(&cut, RECEIPTS, id)?;
            let hash = hex::encode(intent);
            if let Some(c) = receipt.replay_receipt(&receipt.work, &hash, 0)? {
                return Ok((c, None));
            }
            self.fold(&mut cut, None)?;
            let (work, lease, _) = self.assemble(&cut, None, true)?;
            let mut tx =
                Transaction::begin_on(lease, Head::default(), None, id, tree::Cache::group())?;
            tx.work = work;
            tx.append_only = false;
            tx.first_new = tx.work.parts.len();
            let before = wide::partition(&tx.work);
            apply(&mut tx)?;
            let refresh = before.keys().cloned().collect();
            self.install(cut, tx, receipt, hash, before, refresh)
        })?;
        commit.version = self.record_cut(request, intent)?.version;
        Ok(commit)
    }
    pub fn compact(&self, id: &str, name: Option<&str>) -> Result<Commit> {
        self.edit(id, &format!("compact:{name:?}"), |tx| {
            let reader = tx.reader()?;
            if let Some(name) = name {
                let g = if name.is_empty() {
                    None
                } else {
                    Some(
                        tx.work
                            .graphs
                            .iter()
                            .position(|g| g == name)
                            .ok_or(super::super::RequestError::UnknownGraph)?
                            as u32,
                    )
                };
                tx.work.parts.retain(|p| p.segment.graph_id != g);
                tx.first_new = tx.work.parts.len();
                tx.copy_graph(&reader, name)
            } else {
                tx.work.parts.clear();
                tx.first_new = 0;
                tx.copy_graphs(&reader)
            }
        })
    }
    pub fn import(&self, id: &str, path: &Path) -> Result<Commit> {
        use std::io::Read;
        let mut pin = vec![];
        std::fs::File::open(path.join("pin.json"))?
            .take(4097)
            .read_to_end(&mut pin)?;
        ensure!(pin.len() <= 4096, "invalid legacy pin length");
        self.edit(id, &format!("import:{}", super::super::sha(&pin)), |tx| {
            ensure!(
                tx.work.graphs.is_empty() && tx.work.parts.is_empty(),
                "import requires an empty database"
            );
            let source = Reader::open(
                Box::new(crate::store::Local(path.to_owned())),
                &serde_json::from_slice(&pin)?,
                Default::default(),
            )?;
            tx.copy_graphs(&source)
        })
    }
    pub fn maintain(&self, id: &str, options: Maintenance) -> Result<Option<Commit>> {
        #[derive(Debug, thiserror::Error)]
        #[error("maintenance not needed")]
        struct NoChange;
        match self.edit(
            id,
            &format!(
                "maintain:{}:{}",
                options.small_segments, options.catalog_packs
            ),
            |tx| {
                ensure!(tx.maintain(options)?, NoChange);
                Ok(())
            },
        ) {
            Err(e) if e.is::<NoChange>() => Ok(None),
            r => r.map(Some),
        }
    }
    pub fn pack(&self, id: &str, bytes: u32) -> Result<Commit> {
        self.edit(id, &format!("pack:{bytes}"), |tx| tx.pack(bytes).map(drop))
    }
}
