//! Fixed-scope updates in independent-insert mode. An immutable slot is
//! both the next graph state and the tombstone for its observed inserts.
use super::*;
use spargebra::{GraphUpdateOperation as Op, SparqlParser};

impl GraphDatabase {
    pub(super) fn commit_local(
        &self,
        request: GroupUpdate<'_>,
        name: &str,
        history: bool,
        observed: Option<Cut>,
    ) -> Result<(Commit, Option<Cut>)> {
        let gate = *self.gate.lock().unwrap();
        if self.independent_deletes()
            && let GroupUpdate::Sparql { id, text } = request
            && tombstone::eligible(text)?
        {
            if history {
                let g = graph(name);
                let mut cut = if let Some(cut) = observed {
                    cut
                } else {
                    let listed = self.list(gate, Some(g));
                    let current = self.refresh()?;
                    ensure!(gate.active() && current == gate, Conflict);
                    listed?
                };
                if let Some(c) = self.replay_delta(delta::Key(g, graph(id)), graph(text), &cut)? {
                    return Ok((c, None));
                }
                let c = self.write_removal(
                    cut.clone(),
                    name,
                    id,
                    text,
                    self.capture.options.inline && self.mode == Mode::Tombstones,
                )?;
                if c.replayed {
                    return Ok((c, None));
                }
                cut.removes.insert(delta::Key(g, graph(id)));
                return Ok((c, Some(cut)));
            }
            return Ok((
                self.publish_removal(self.observe_delete(gate, name)?, name, id, text)?,
                None,
            ));
        }
        // A cached epoch can be stale. Its slots are unreachable after a
        // successful barrier unless that barrier captured this very commit.
        let result = self.try_local(gate, request, name, history);
        let current = self.refresh()?;
        ensure!(gate.active() && gate == current, Conflict);
        result
    }

    pub(super) fn observe_delete(&self, gate: Gate, name: &str) -> Result<Cut> {
        // A removal survives epoch changes. Validate its observation
        // before publication. Later edits cannot rename its targets.
        let g = graph(name);
        ensure!(g != SEED && g != RECEIPTS);
        let cut = self.deletion_cut(gate, g);
        let current = self.refresh()?;
        ensure!(gate.active() && gate == current, Conflict);
        cut
    }
    fn try_local(
        &self,
        gate: Gate,
        request: GroupUpdate<'_>,
        name: &str,
        history: bool,
    ) -> Result<(Commit, Option<Cut>)> {
        ensure!(gate.active(), Conflict);
        let g = graph(name);
        ensure!(g != SEED && g != RECEIPTS);
        let mut cut = self.list(gate, Some(g))?;
        if history {
            let (id, intent) = archive::operation(request);
            if let Some(c) = self.replay_delta(delta::Key(g, id), intent, &cut)? {
                return Ok((c, None));
            }
        }
        let commit = self.publish_local(gate, &cut, name, request)?;
        if !history || commit.replayed {
            return Ok((commit, None));
        }
        let slot = cut.get(&g).copied().unwrap_or_default().next(gate.epoch)?;
        cut.insert(g, slot);
        cut.inserts.clear();
        cut.shared.clear();
        Ok((commit, Some(cut)))
    }

    pub(super) fn publish_local(
        &self,
        gate: Gate,
        cut: &Cut,
        name: &str,
        request: GroupUpdate<'_>,
    ) -> Result<Commit> {
        let g = graph(name);
        let id = match request {
            GroupUpdate::Batch { id, .. }
            | GroupUpdate::Sparql { id, .. }
            | GroupUpdate::NQuads { id, .. }
            | GroupUpdate::Upload { id, .. } => id,
        };
        let mut tx = self.transaction(cut, g, id)?;
        let mut refresh_members = false;
        if !tx.replay() {
            let active = cut.inserts.values().any(|&live| live);
            // A graph reset needs only the graph's existence. A silent
            // drop can even shadow a seed without fetching its sections.
            let (reset, shadow) = if let GroupUpdate::Sparql { text, .. } = request {
                match SparqlParser::new()
                    .parse_update(text)?
                    .operations
                    .as_slice()
                {
                    [Op::Drop { silent, .. }] => (true, *silent),
                    [Op::Clear { .. }] => (true, false),
                    _ => (false, false),
                }
            } else {
                (false, false)
            };
            if shadow && tx.head.version == 0 {
                tx.expand()?;
                tx.append_only = false;
            } else {
                self.expand_graph(cut, &mut tx, name)?;
            }
            if active && reset {
                tx.work.graph(name)?;
            } else if active {
                // Stage overlays and the requested edit in ONE transaction.
                // No intermediate tip can expose a partially applied update.
                let mut overlay = Manifest::default();
                let mut sources = BTreeMap::new();
                self.add_deltas(cut, None, &mut overlay, &mut sources)?;
                let lease = Lease::branch(&self.db, View::Snapshot(sources), false);
                refresh_members = self.append_overlays(&mut tx, name, &overlay, lease)?;
            }
            if self.independent_deletes() && !reset {
                let changes = self.mask_observed(cut, &mut tx.work, true)?;
                if refresh_members || !changes.advance(&mut tx)? {
                    // Initialize once from the final view after all edits.
                    tx.pending.clear(name);
                    refresh_members = true;
                }
            }
        }
        let mut filter = self.insert_filter.map(super::super::InsertFilter::new);
        match (request, filter.as_mut()) {
            (GroupUpdate::Batch { updates, .. }, _) => tx.apply_batch(updates)?,
            (GroupUpdate::Sparql { text, .. }, None) => tx.apply(text)?,
            (GroupUpdate::Sparql { text, .. }, Some(f)) => {
                f.apply(&mut tx, text)?;
            }
            (GroupUpdate::NQuads { bytes, .. }, None) => tx.insert_nquads(bytes)?,
            (GroupUpdate::NQuads { bytes, .. }, Some(f)) => {
                f.insert_nquads(&mut tx, bytes)?;
            }
            (GroupUpdate::Upload { data, .. }, filter) => tx.apply_upload(data, filter)?,
        }
        let intent = hex::encode(tx.intent.clone().finalize());
        if let Some(c) = tx.replay_receipt(&tx.work, &intent, 0)? {
            return Ok(c);
        }
        if refresh_members {
            Self::refresh_members(&mut tx, name)?;
        }
        tx.verify_staged()?;
        let mut head = tx.write_version(&intent)?;
        tx.lease.backend.prepare_tail(&mut head)?;
        let base = self.inherited(gate.base)?;
        let mut ids = Vec::new();
        // Cumulative within the epoch so readers need only its latest tip.
        // Earlier tombstones are already present in the immutable base cut.
        for &key in cut.inserts.keys() {
            ensure!(key.0 == g, "unexpected overlay scope");
            if base.inserts.get(&key) != Some(&false) {
                ids.extend(key.1);
            }
        }
        let slot = cut.get(&g).copied().unwrap_or_default().next(gate.epoch)?;
        let event = routes::Event::Tip(slot);
        if let Some(routes) = &self.routes {
            routes.reserve(self, g, event)?;
        }
        ensure!(self.put_observed(g, slot, &head, ids.into())?, Conflict);
        if let Some(routes) = &self.routes {
            routes.confirm(g, event);
        }
        self.db.count(|io| {
            io.deduplicated_bytes += tx.skipped_bytes;
            io.deduplicated_triples += tx.skipped_triples;
        });
        Ok(Commit {
            revision: None,
            version: head.version,
            replayed: false,
            conflicts: 0,
        })
    }
}
