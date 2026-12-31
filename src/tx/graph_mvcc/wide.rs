//! A cross-graph update fences only the epoch it read. Its private slots
//! become visible together through a single conditional epoch change.
use super::*;

impl GraphDatabase {
    /// Abort a stranded barrier. The coordinator can no longer publish since
    /// only the owner of that exact random lock can swap the gate.
    pub fn recover(&self) -> Result<bool> {
        let (gate, tag) = Gate::read(&self.db)?;
        ensure!(gate.mode == self.mode);
        if gate.active() {
            return Ok(false);
        }
        let open = Gate {
            lock: [0; 16],
            ..gate
        };
        ensure!(
            self.db.put_head(open.bytes(), Some(&tag))?.written,
            Conflict
        );
        *self.gate.lock().unwrap() = open;
        Ok(true)
    }

    pub(super) fn wide(
        &self,
        r: GroupUpdate<'_>,
        scope: Option<&Selection>,
        history: bool,
    ) -> Result<(Commit, Option<Cut>)> {
        let (commit, id) = self.barrier(|cut| {
            let (commit, id) = self.stage_wide(cut, r, scope)?;
            Ok(((commit, id), id))
        })?;
        // Reuse the exact published vector even if another writer has
        // already superseded the gate. Never sample the new live state.
        let cut = if history && let Some(id) = id {
            Some((*self.inherited(id)?).clone())
        } else {
            None
        };
        Ok((commit, cut))
    }
    pub(super) fn barrier<T>(
        &self,
        stage: impl FnOnce(Cut) -> Result<(T, Option<u64>)>,
    ) -> Result<T> {
        let (gate, tag) = Gate::read(&self.db)?;
        ensure!(gate.mode == self.mode);
        ensure!(gate.active(), Conflict);
        let locked = Gate {
            lock: rand::random(),
            ..gate
        };
        ensure!(
            self.db.put_head(locked.bytes(), Some(&tag))?.written,
            Conflict
        );
        // After the conditional freeze, discovery is read-only. Overlap
        // it with validation, but never stage or publish on a lost fence.
        let ((actual, tag), cut) = if self.fast_discovery && self.db.remote() {
            let (check, cut) = rayon::join(|| Gate::read(&self.db), || self.frozen_cut(gate));
            (check?, cut)
        } else {
            let check = Gate::read(&self.db)?;
            ensure!(check.0 == locked, Conflict);
            (check, self.frozen_cut(gate))
        };
        ensure!(actual == locked, Conflict);
        // Even a failed observation must release the fence via its ETag.
        let staged = cut.and_then(stage);
        // An error or a replay changes no data. A lost reply to the final
        // CAS must be resolved by retrying the same request, never by undo.
        let next = match &staged {
            Ok((_, Some(base))) => Gate::new(*base, gate.mode),
            _ => gate,
        };
        ensure!(
            self.db.put_head(next.bytes(), Some(&tag))?.written,
            Conflict
        );
        *self.gate.lock().unwrap() = next;
        staged.map(|(c, _)| c)
    }
    pub(super) fn transaction(&self, cut: &Cut, g: Graph, id: &str) -> Result<Transaction> {
        let head = match cut.get(&g) {
            Some(s) => self.tip(g, *s)?,
            None => Head::default(),
        };
        let lease = Lease::branch(&self.db, View::branch(&head), true);
        Transaction::begin_on(lease, head, None, id, tree::Cache::group())
    }
    pub(super) fn publish_private(
        &self,
        tx: &mut Transaction,
        g: Graph,
        epoch: storage::Epoch,
        cut: &mut Cut,
        intent: &str,
    ) -> Result<u64> {
        tx.verify_staged()?;
        let mut head = tx.write_version(intent)?;
        tx.lease.backend.prepare_tail(&mut head)?;
        let slot = Slot { epoch, ordinal: 1 };
        ensure!(self.put_tip(g, slot, &head)?, Conflict);
        cut.insert(g, slot);
        Ok(head.version)
    }
    // Inserts need no gate GET. They can arrive while we own this
    // fence. Use an atomic key observation or two matching full cuts.
    pub(super) fn frozen_cut(&self, gate: Gate) -> Result<Cut> {
        let mut prior = self.list(gate, None)?;
        if self.fast_discovery {
            return Ok(prior);
        }
        for _ in 0..8 {
            let next = self.list(gate, None)?;
            if prior == next {
                return Ok(next);
            }
            prior = next;
        }
        Err(Conflict.into())
    }

    /// Fold currently visible insert overlays into regular graph segments.
    /// Returns the number of immutable inserts consumed. All receipts stay
    /// addressable, including those referenced by older snapshots.
    pub fn compact_inserts(&self) -> Result<usize> {
        self.barrier(|mut cut| {
            let n = self.fold(&mut cut, None)?;
            let base = if n == 0 {
                None
            } else {
                Some(self.save_base(&cut)?)
            };
            Ok((n, base))
        })
    }

    pub(super) fn expand_graph(
        &self,
        cut: &Cut,
        branch: &mut Transaction,
        name: &str,
    ) -> Result<()> {
        branch.expand()?;
        if branch.head.version == 0
            && let Some(seed) = self.seed_roots(cut)?.as_ref()
        {
            branch.work = super::super::history::seed_view(
                &self.db,
                seed,
                Selection::one(name).as_ref(),
                true,
            )?;
            self.fork_seed(cut, branch)?;
        }
        branch.append_only = false;
        Ok(())
    }

    // Returns true if membership has to be streamed from the final graph.
    pub(super) fn append_overlays(
        &self,
        branch: &mut Transaction,
        name: &str,
        part: &Manifest,
        lease: Arc<Lease>,
    ) -> Result<bool> {
        if self.independent_deletes() {
            // Never re-encode an observed add. A concurrent mask can still
            // name it after this branch has stopped listing it as an overlay.
            let graph_id = branch.work.graph(name)?;
            let db = &branch.lease.backend;
            let mut promoted = std::collections::HashSet::new();
            for p in &part.parts {
                let mut p = p.clone();
                p.segment.graph_id = graph_id;
                // Multiple staged dictionaries can share one physical INSERT.
                if !promoted.insert(p.blob.name.clone()) {
                    branch.work.parts.push(p);
                    continue;
                }
                // Branch catalogs address RDF by immutable blob ID. Promote
                // either representation before discarding the overlay map.
                let promote = match lease.backend.resolve(&p.blob.name)? {
                    Source::Inline(bytes) => Some(bytes),
                    Source::Packed(location)
                        if location.name.starts_with(delta::PREFIX)
                            || location.name.starts_with(directory::STAGED) =>
                    {
                        let mut data = Vec::new();
                        data.try_reserve_exact(location.size)?;
                        while data.len() < location.size {
                            let n = (location.size - data.len())
                                .min(crate::reader::DEFAULT_RANGE as usize);
                            let page = lease.backend.range(
                                &p.blob.name,
                                data.len() as u64,
                                n,
                                p.blob.bytes,
                            )?;
                            data.extend_from_slice(&page);
                        }
                        ensure!(
                            super::super::backend::sha(&data) == p.blob.digest,
                            "bad promoted RDF"
                        );
                        Some(data.into())
                    }
                    _ => None,
                };
                if let Some(bytes) = promote {
                    let staged = db
                        .stage
                        .as_ref()
                        .context("missing graph staging")?
                        .lock()
                        .unwrap()
                        .try_stage(&p.blob, &bytes, db.log.limit)?;
                    // Several candidate tips may promote the same immutable bytes.
                    if !staged && !self.db.replicate_immutable(&p.blob, bytes)? {
                        p.blob.load(&self.db, p.blob.bytes.try_into()?)?;
                    }
                }
                branch.work.parts.push(p);
            }
            // Update membership using just the incoming overlay. The base
            // may contain millions of unrelated rows. Use the standard
            // bounded scan only if the overlay exceeds the batch budget.
            if branch.pending.baseline {
                return Ok(true);
            }
            let mut reader = part.reader(lease)?;
            reader.set_cache_mib(2)?;
            let Some(batch) = super::super::filter::compact(&reader, name, crate::reader::CACHE)?
            else {
                return Ok(true);
            };
            let (words, rows) = batch.finish();
            branch.pending.begin_operation();
            branch.pending.section(name, &words, rows, true)?;
            return Ok(false);
        }
        branch.pending.begin_operation();
        let mut reader = part.reader(lease)?;
        reader.set_cache_mib(2)?;
        if let Some(rows) = super::super::filter::compact(&reader, name, crate::reader::CACHE)? {
            branch.append([(name, rows)])?;
        } else {
            branch.copy_graph(&reader, name)?;
        }
        Ok(false)
    }

    pub(super) fn fold(&self, cut: &mut Cut, scope: Option<&Selection>) -> Result<usize> {
        let names = scope.and_then(Selection::exact_names);
        let mut active = std::collections::BTreeSet::new();
        let mut n = 0;
        for (&delta::Key(g, _), &live) in &cut.inserts {
            if live && names.as_ref().is_none_or(|names| names.contains(&g)) {
                active.insert(g);
                n += 1;
            }
        }
        if active.is_empty() {
            return Ok(0);
        }
        // Merge only the overlays. The existing B+ head (including masks)
        // and all unrelated data objects remain valid.
        let mut m = Manifest::default();
        let mut sources = BTreeMap::new();
        self.add_deltas(cut, scope, &mut m, &mut sources)?;
        let lease = Lease::branch(&self.db, View::Snapshot(sources), false);
        let epoch = rand::random();
        let groups = partition(&m);
        ensure!(groups.len() == active.len(), "missing delta graph");
        for (name, part) in groups {
            let g = graph(&name);
            ensure!(active.contains(&g));
            let mut branch = self.transaction(cut, g, &super::super::unique("fold-"))?;
            self.expand_graph(cut, &mut branch, &name)?;
            let refresh = self.append_overlays(&mut branch, &name, &part, lease.clone())?;
            let changes = self.mask_observed(cut, &mut branch.work, true)?;
            if refresh || !changes.advance(&mut branch)? {
                Self::refresh_members(&mut branch, &name)?;
            }
            self.publish_private(
                &mut branch,
                g,
                epoch,
                cut,
                &super::super::sha(b"fold inserts"),
            )?;
        }
        for (&delta::Key(g, _), live) in &mut cut.inserts {
            if active.contains(&g) {
                *live = false
            }
        }
        cut.shared.retain(|k| cut.inserts.get(k) == Some(&true));
        Ok(n)
    }

    pub(super) fn stage_wide(
        &self,
        mut cut: Cut,
        r: GroupUpdate<'_>,
        scope: Option<&Selection>,
    ) -> Result<(Commit, Option<u64>)> {
        let id = match r {
            GroupUpdate::Batch { id, .. }
            | GroupUpdate::Upload { id, .. }
            | GroupUpdate::Sparql { id, .. }
            | GroupUpdate::NQuads { id, .. } => id,
        };
        // Bootstrap many graphs in one immutable catalog. Subsequent edits
        // shadow only the affected graphs. Never create one file per graph
        // on an initial multi-graph load.
        if scope.and_then(Selection::single_graph).is_none()
            && matches!(r, GroupUpdate::Upload { .. } | GroupUpdate::NQuads { .. })
            && cut.tips.keys().all(|g| *g == SEED)
            && cut.inserts.is_empty()
            && cut.removes.is_empty()
            && cut.ignored.is_empty()
        {
            let head = match cut.get(&SEED) {
                Some(slot) => self.tip(SEED, *slot)?,
                None => Head::default(),
            };
            let lease = Lease::branch(&self.db, View::branch(&head), false);
            let mut tx = Transaction::begin_on(lease, head, None, id, tree::Cache::group())?;
            match r {
                GroupUpdate::Upload { data, .. } => tx.apply_upload(data, None)?,
                GroupUpdate::NQuads { bytes, .. } => tx.insert_nquads(bytes)?,
                _ => unreachable!(),
            }
            let intent = hex::encode(tx.intent.clone().finalize());
            if let Some(c) = tx.replay_receipt(&tx.work, &intent, 0)? {
                return Ok((c, None));
            }
            tx.verify_staged()?;
            let next = tx.write_version(&intent)?;
            let slot = Slot {
                epoch: rand::random(),
                ordinal: 1,
            };
            ensure!(self.put_tip(SEED, slot, &next)?, Conflict);
            cut.insert(SEED, slot);
            return Ok((
                Commit {
                    revision: None,
                    version: next.version,
                    replayed: false,
                    conflicts: 0,
                },
                Some(self.save_base(&cut)?),
            ));
        }
        let receipt = self.transaction(&cut, RECEIPTS, id)?;
        let (input, rewritten) = self.plan_wide(&mut cut, r, scope)?;
        let (work, lease, changes) = self.assemble(input.as_ref().unwrap_or(&cut), scope, true)?;
        let mut tx = Transaction::begin_on(lease, Head::default(), None, id, tree::Cache::group())?;
        tx.work = work;
        tx.work.receipts.clone_from(&receipt.work.receipts);
        tx.first_new = tx.work.parts.len();
        tx.append_only = false;
        // A receipt may match nothing, or have already been applied by
        // fold. Only newly masked rows can invalidate prior membership.
        let refresh = !changes.advance(&mut tx)?;
        let mut masked: std::collections::BTreeSet<_> = tx
            .work
            .parts
            .iter()
            .filter(|p| refresh && p.dirty && !p.deleted.is_empty())
            .map(|p| {
                p.segment
                    .graph_id
                    .map_or_else(String::new, |i| tx.work.graphs[i as usize].clone())
            })
            .collect();
        let before = partition(&tx.work);
        match r {
            GroupUpdate::Batch { updates, .. } => tx.apply_batch(updates)?,
            GroupUpdate::Sparql { text, .. } => {
                if let Some(update) = rewritten {
                    tx.record(b"update", text.as_bytes());
                    if !tx.replay() {
                        if let Some(dest) = plan::relink(&mut tx, &update.operations)? {
                            // Membership belongs to the destination branch.
                            masked.insert(dest);
                        } else {
                            tx.state.prepare_update(
                                &tx.lease.backend,
                                &mut tx.work,
                                &update.operations,
                            )?;
                            tx.execute_update(update)?;
                        }
                    }
                } else {
                    tx.apply(text)?
                }
            }
            GroupUpdate::NQuads { bytes, .. } => tx.insert_nquads(bytes)?,
            GroupUpdate::Upload { data, .. } => tx.apply_upload(data, None)?,
        }
        let intent = hex::encode(tx.intent.clone().finalize());
        if let Some(c) = receipt.replay_receipt(&receipt.work, &intent, 0)? {
            return Ok((c, None));
        }
        self.install(cut, tx, receipt, intent, before, masked)
    }

    pub(super) fn install(
        &self,
        mut cut: Cut,
        mut tx: Transaction,
        mut receipt: Transaction,
        intent: String,
        before: BTreeMap<String, Manifest>,
        masked: std::collections::BTreeSet<String>,
    ) -> Result<(Commit, Option<u64>)> {
        tx.verify_staged()?;
        // A shared RDF pack can be referenced by multiple graph histories.
        // Materialize it once before publishing any of their private roots.
        for p in &tx.work.parts {
            if let Some(bytes) = tx.work.buffered.remove(&p.blob.name) {
                if p.origin.is_some() {
                    // Another branch may already have promoted this tail.
                    // A duplicate is safe only after physical byte verification.
                    self.db.copy_verified(&p.blob.name, bytes)?;
                } else if !self.db.put_immutable(&p.blob, bytes)? {
                    p.blob.load(&self.db, p.blob.bytes.try_into()?)?;
                }
            }
        }
        let epoch = rand::random();
        let mut after = partition(&tx.work);
        for name in before.keys() {
            after.entry(name.clone()).or_default();
        }
        // Split ownership before dispatch. A spilled membership journal
        // cannot be shared and falls back to a branch-local rebuild.
        let changes = after
            .into_iter()
            .filter_map(|(name, m)| {
                if before.get(&name).is_some_and(|old| same(old, &m)) {
                    return None;
                }
                let pending = tx.pending.take_graph(&name);
                Some((name, m, pending))
            })
            .collect::<Vec<_>>();
        let prepare = |(name, m, pending): (
            String,
            Manifest,
            Option<super::super::membership::Pending>,
        )|
         -> Result<Graph> {
            let g = graph(&name);
            ensure!(![RECEIPTS, SEED, PROJECTIONS, SHARED].contains(&g));
            let mut branch = self.transaction(&cut, g, &super::super::unique("wide-"))?;
            branch.expand()?;
            branch.work = m;
            if branch.head.version == 0 && before.contains_key(&name) && cut.contains_key(&SEED) {
                self.fork_seed(&cut, &mut branch)?;
            }
            if masked.contains(&name) {
                Self::refresh_members(&mut branch, &name)?;
            } else if !branch.pending.baseline {
                if let Some(pending) = pending {
                    branch.pending = pending;
                } else {
                    branch.pending.clear(&name);
                    let rd = branch.working_reader()?;
                    branch.pending.initialize(&rd)?;
                }
            }
            self.publish_private(&mut branch, g, epoch, &mut Cut::default(), &intent)?;
            Ok(g)
        };
        let mut publish_receipt =
            || self.publish_private(&mut receipt, RECEIPTS, epoch, &mut Cut::default(), &intent);
        let (graphs, version) = if self.parallel_publish && !changes.is_empty() {
            // Limit simultaneous branch writers per transaction. Only the
            // fenced gate can publish these otherwise unreachable slots.
            let (graphs, v) = rayon::join(
                || -> Result<Vec<Graph>> {
                    let mut remaining = changes.into_iter();
                    let mut ids = Vec::with_capacity(remaining.len());
                    while remaining.len() > 0 {
                        let batch = remaining.by_ref().take(4).collect::<Vec<_>>();
                        ids.extend(
                            batch
                                .into_par_iter()
                                .map(prepare)
                                .collect::<Result<Vec<_>>>()?,
                        );
                    }
                    Ok(ids)
                },
                publish_receipt,
            );
            (graphs?, v?)
        } else {
            (
                changes
                    .into_iter()
                    .map(prepare)
                    .collect::<Result<Vec<_>>>()?,
                publish_receipt()?,
            )
        };
        for g in graphs.into_iter().chain([RECEIPTS]) {
            cut.insert(g, Slot { epoch, ordinal: 1 });
        }
        Ok((
            Commit {
                revision: None,
                version,
                replayed: false,
                conflicts: 0,
            },
            Some(self.save_base(&cut)?),
        ))
    }
}

fn same(a: &Manifest, b: &Manifest) -> bool {
    a.graphs == b.graphs
        && a.parts.len() == b.parts.len()
        && a.parts.iter().zip(&b.parts).all(|(a, b)| {
            a.origin == b.origin
                && a.blob == b.blob
                && a.extent.map(|e| e.offset) == b.extent.map(|e| e.offset)
                && a.deleted == b.deleted
        })
}
pub(super) fn partition(m: &Manifest) -> BTreeMap<String, Manifest> {
    let mut map = BTreeMap::new();
    for name in &m.graphs {
        map.insert(
            name.clone(),
            Manifest {
                graphs: vec![name.clone()],
                ..Default::default()
            },
        );
    }
    for p in &m.parts {
        let name = p
            .segment
            .graph_id
            .map_or("", |i| m.graphs[i as usize].as_str());
        let mut p = p.clone();
        p.tree_id = None;
        p.dirty = true;
        p.staged = false;
        p.segment.graph_id = p.segment.graph_id.map(|_| 0);
        map.entry(name.to_owned()).or_default().parts.push(p);
    }
    map
}
