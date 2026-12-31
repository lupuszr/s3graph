//! Observed-remove records. Each target names a particular immutable RDF
//! object and section, never a graph-wide triple or a dictionary-free ID.
use super::super::{
    Medium, RequestError,
    backend::sha,
    manifest::{Blob, Part},
};
use super::*;
use crate::format::take;
use bytes::Bytes;
use delta::Key;
use spargebra::{GraphUpdateOperation as Op, SparqlParser, algebra::GraphPattern};

pub(super) const MAGIC: &[u8; 8] = b"R226DEL1";
pub(super) const LIMIT: usize = 64 << 20;
const REVISED: &[u8; 8] = b"R226DEL2";

// The original intent and masks stay contiguous for the ordinary reader.
pub(super) fn open(path: &str, raw: Bytes) -> Result<(Bytes, Option<Bytes>)> {
    let revised = raw.starts_with(REVISED);
    let mut b = storage::open(path, raw, if revised { REVISED } else { MAGIC })?;
    ensure!(b.len() >= 32, "truncated removal");
    if !revised {
        return Ok((b, None));
    }
    let end = b.len() - 4;
    let n = u32::from_le_bytes(b[end..].try_into()?) as usize;
    ensure!(
        (40..=revisions::LIMIT).contains(&n) && end >= 32 + n,
        "invalid removal revision"
    );
    let ext = b.slice(end - n..end);
    b.truncate(end - n);
    Ok((b, Some(ext)))
}

fn target(p: &Part) -> Graph {
    // Object names are fresh even for two byte-identical copies. Physical
    // pack placement and graph-local dictionary IDs are not object IDs.
    let mut h = Sha256::new()
        .chain_update(p.blob.name.as_bytes())
        .chain_update(p.extent.map_or(0, |e| e.offset).to_le_bytes());
    if let Some(origin) = &p.origin {
        h.update(origin.occurrence);
    }
    h.finalize().into()
}

// For a single triple pattern that deletes exactly its matches the mask
// distributes over set union. Joins, negation and dependent edits do not.
pub(super) fn eligible(text: &str) -> Result<bool> {
    let update = SparqlParser::new().parse_update(text)?;
    Ok(match update.operations.as_slice() {
        [Op::DeleteData { .. }] => true,
        [
            Op::DeleteInsert {
                delete,
                insert,
                using: None,
                pattern,
            },
        ] if insert.is_empty() && delete.len() == 1 => {
            let p = match pattern.as_ref() {
                GraphPattern::Graph { inner, .. } => inner.as_ref(),
                p => p,
            };
            let t = &delete[0];
            let GraphPattern::Bgp { patterns } = p else {
                return Ok(false);
            };
            let [triple] = patterns.as_slice() else {
                return Ok(false);
            };
            triple.subject == t.subject.clone().into()
                && triple.predicate == t.predicate
                && triple.object == t.object.clone().into()
        }
        _ => false,
    })
}

pub(super) fn name(key: Key, mode: Mode) -> String {
    if mode.split() {
        format!(
            "{}{}d0{}",
            delta::PREFIX,
            hex::encode(key.0),
            hex::encode(key.1)
        )
    } else {
        format!("{}01", key.name())
    }
}

impl GraphDatabase {
    fn removal_record(&self, key: Key) -> Result<Bytes> {
        self.try_removal(key)?.context("missing immutable removal")
    }
    pub(super) fn try_removal(&self, key: Key) -> Result<Option<Bytes>> {
        if let Some(b) = self.removes.get(key) {
            return Ok(Some(b));
        }
        let path = name(key, self.mode);
        let Some((raw, _)) = self.db.read_physical(&path, LIMIT)? else {
            return Ok(None);
        };
        let (body, _) = open(&path, raw)?;
        self.removes.remember(key, body.clone());
        Ok(Some(body))
    }

    pub(super) fn publish_removal(
        &self,
        cut: Cut,
        graph_name: &str,
        id: &str,
        text: &str,
    ) -> Result<Commit> {
        self.write_removal(cut, graph_name, id, text, false)
    }

    pub(super) fn write_removal(
        &self,
        mut cut: Cut,
        graph_name: &str,
        id: &str,
        text: &str,
        inline: bool,
    ) -> Result<Commit> {
        let parent = inline.then(|| cut.clone());
        let seen = std::mem::take(&mut cut.removes);
        self.remove_one(&seen, graph_name, id, text, parent, || {
            let (work, lease, _) =
                self.assemble(&cut, Selection::one(graph_name).as_ref(), true)?;
            Ok((work, lease))
        })
    }

    pub(super) fn remove_group(
        &self,
        name: &str,
        group: &[GroupUpdate<'_>],
    ) -> Result<Vec<Result<Commit>>> {
        let gate = *self.gate.lock().unwrap();
        let mut cut = self.observe_delete(gate, name)?;
        let seen = std::mem::take(&mut cut.removes);
        let (work, lease, _) = self.assemble(&cut, Selection::one(name).as_ref(), true)?;
        // Share the immutable snapshot. Each request gets private masks,
        // its own publication, and the result at its input position.
        Ok(group
            .par_iter()
            .map(|&r| {
                let GroupUpdate::Sparql { id, text } = r else {
                    unreachable!()
                };
                self.remove_one(&seen, name, id, text, None, || {
                    Ok((work.clone(), lease.clone()))
                })
            })
            .collect())
    }

    fn remove_one(
        &self,
        seen: &std::collections::BTreeSet<Key>,
        graph_name: &str,
        id: &str,
        text: &str,
        parent: Option<Cut>,
        view: impl FnOnce() -> Result<(Manifest, Arc<Lease>)>,
    ) -> Result<Commit> {
        ensure!(!id.is_empty() && id.len() <= 1024, "invalid removal ID");
        let key = Key(graph(graph_name), graph(id));
        let intent = graph(text);
        let version = Key(
            key.0,
            Sha256::new()
                .chain_update(MAGIC)
                .chain_update(key.1)
                .finalize()
                .into(),
        )
        .handle();
        if seen.contains(&key) {
            ensure!(
                self.removal_record(key)?[..32] == intent,
                RequestError::RequestIdMismatch
            );
            return Ok(Commit {
                revision: None,
                version,
                replayed: true,
                conflicts: 0,
            });
        }
        // A second mask for an already hidden occurrence is idempotent.
        // No previous removal payloads need to be read for these patterns.
        let (work, lease) = view()?;
        let mut tx = Transaction::begin_on(lease, Head::default(), None, id, tree::Cache::group())?;
        tx.work = work;
        tx.first_new = tx.work.parts.len();
        tx.append_only = false;
        let before = tx
            .work
            .parts
            .iter()
            .map(|p| p.deleted.clone())
            .collect::<Vec<_>>();
        tx.apply(text)?;
        ensure!(
            before.len() == tx.work.parts.len(),
            "unexpected removal layout"
        );
        let mut record = MAGIC.to_vec();
        record.extend(intent);
        for (p, old) in tx.work.parts.iter().zip(before) {
            let n = p
                .deleted
                .len()
                .checked_sub(old.len())
                .context("invalid deletion mask")?;
            if n == 0 {
                continue;
            }
            ensure!(
                record.len() + 36 + 32 <= LIMIT && n <= (LIMIT - record.len() - 36 - 32) / 12,
                "removal exceeds record size"
            );
            record.extend(target(p));
            record.extend(u32::try_from(n)?.to_le_bytes());
            for row in p.deleted.difference(&old) {
                for id in row {
                    record.extend(id.to_le_bytes());
                }
            }
        }
        let path = name(key, self.mode);
        let mut revision = None;
        let masks_end = record.len();
        if let Some(mut cut) = parent {
            cut.removes.insert(key);
            let scope = std::collections::BTreeSet::from([key.0]);
            let id = revisions::revision_id(&scope, key.1);
            let bytes = self.encode_revision(&scope, &id, intent, cut, version)?;
            if record.len() + bytes.len() + 36 <= LIMIT {
                self.mark_embedded()?;
                record[..8].copy_from_slice(REVISED);
                record.extend_from_slice(&bytes);
                record.extend(u32::try_from(bytes.len())?.to_le_bytes());
                revision = Some(id);
            }
        }
        let body = storage::seal(&path, record);
        let blob = Blob {
            name: path,
            bytes: body.len() as u64,
            digest: sha(&body),
        };
        let event = routes::Event::Remove(key.1);
        if let Some(routes) = &self.routes {
            routes.reserve(self, key.0, event)?;
        }
        let outcome = self.db.upload(&blob, body.clone());
        let replayed = if outcome.as_ref().is_ok_and(|o| o.written && o.verified) {
            if self.cache_written_deltas {
                self.removes.remember(key, body.slice(8..masks_end));
            }
            false
        } else {
            // Resolve a lost acknowledgement against the winning observation,
            // which may differ from our own if another insert raced a retry.
            let b = match self.removal_record(key) {
                Ok(b) => b,
                Err(e) => {
                    outcome?;
                    return Err(e);
                }
            };
            ensure!(b[..32] == intent, RequestError::RequestIdMismatch);
            if let Medium::Disk(dir) = &self.db.storage {
                std::fs::File::open(dir)?.sync_all()?;
            }
            !outcome.is_ok_and(|o| o.written)
        };
        if let Some(routes) = &self.routes {
            routes.confirm(key.0, event);
        }
        if let Some(index) = &self.reverse {
            index.remember(&blob.name);
        }
        if !replayed && let Some(packs) = &self.packs {
            packs.confirm(self, key, body);
        }
        Ok(Commit {
            revision: if replayed { None } else { revision },
            version,
            replayed,
            conflicts: 0,
        })
    }

    pub(super) fn mask_observed(
        &self,
        cut: &Cut,
        work: &mut Manifest,
        update: bool,
    ) -> Result<Changes> {
        let mut changes = Changes::default();
        if cut.removes.is_empty() || work.parts.is_empty() {
            return Ok(changes);
        }
        let mut targets = BTreeMap::<Graph, BTreeMap<Graph, usize>>::new();
        for (i, p) in work.parts.iter().enumerate() {
            let name = p
                .segment
                .graph_id
                .map_or("", |j| work.graphs[j as usize].as_str());
            ensure!(
                targets
                    .entry(graph(name))
                    .or_default()
                    .insert(target(p), i)
                    .is_none(),
                "duplicate mask target"
            );
        }
        for (g, parts) in targets {
            if self.packs.is_some() {
                self.prefetch_packs(cut, g);
            }
            let mut keys = cut
                .removes
                .range(Key(g, [0; 32])..=Key(g, [255; 32]))
                .copied();
            loop {
                let batch = keys.by_ref().take(16).collect::<Vec<_>>();
                if batch.is_empty() {
                    break;
                }
                let records = batch
                    .par_iter()
                    .map(|&key| self.removal_record(key))
                    .collect::<Result<Vec<_>>>()?;
                for b in records {
                    let mut b = &b[32..];
                    while !b.is_empty() {
                        let id = take::<32>(&mut b)?;
                        let count = u32::from_le_bytes(take(&mut b)?) as usize;
                        ensure!(count != 0 && count <= b.len() / 12, "invalid removal count");
                        let (rows, rest) = b.split_at(count * 12);
                        b = rest;
                        // An older occurrence may have been dropped entirely.
                        let Some(&index) = parts.get(&id) else {
                            continue;
                        };
                        let p = &mut work.parts[index];
                        let mut prev = None;
                        for bytes in rows.chunks_exact(12) {
                            let row = std::array::from_fn(|i| {
                                u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap())
                            });
                            ensure!(prev.is_none_or(|r| r < row), "unordered removal");
                            prev = Some(row);
                            if p.deleted.insert(row) {
                                p.dirty = true;
                                if update {
                                    changes.record(index, row, self.incremental_membership);
                                }
                            }
                        }
                        ensure!(
                            p.deleted.len() as u64 <= p.segment.sections[0].triples,
                            "oversized removal"
                        );
                    }
                }
            }
        }
        Ok(changes)
    }

    // Membership must follow the union of visible occurrences, including
    // a second add of the same RDF triple with an unrelated local ID.
    pub(super) fn refresh_members(branch: &mut Transaction, name: &str) -> Result<()> {
        branch.pending.clear(name);
        let rd = branch.working_reader()?;
        branch.pending.initialize(&rd)
    }
}

// Positions refer to the final, ordered manifest. A dense change uses the
// existing bounded rebuild instead of retaining an unbounded second mask.
#[derive(Default)]
pub(super) struct Changes {
    count: usize,
    rows: BTreeMap<usize, Vec<crate::format::Row>>,
}

impl Changes {
    const MAX_ROWS: usize = 4096;

    fn record(&mut self, index: usize, row: crate::format::Row, track: bool) {
        self.count += 1;
        if track && self.count <= Self::MAX_ROWS {
            self.rows.entry(index).or_default().push(row);
        }
    }

    // Return false before staging anything if a full scan is preferable.
    // Stage removals after overlay adds but before the user's next operation.
    pub(super) fn advance(self, tx: &mut Transaction) -> Result<bool> {
        use super::super::batch::Batch;
        use crate::{format::TERMS, spareval::QueryableDataset};
        use oxrdf::{NamedNode, Term};

        if self.count == 0 {
            return Ok(true);
        }
        if self.rows.is_empty() || self.count > Self::MAX_ROWS || tx.pending.baseline {
            return Ok(false);
        }
        let mut sections = BTreeMap::new();
        for part in &tx.work.parts {
            *sections.entry(part.segment.graph_id).or_insert(0usize) += 1;
        }
        let probes: usize = self
            .rows
            .iter()
            .map(|(&i, rows)| {
                rows.len()
                    .saturating_mul(sections[&tx.work.parts[i].segment.graph_id] - 1)
            })
            .sum();
        if probes > 65536 {
            return Ok(false);
        }
        let rd = tx.working_reader()?;
        tx.pending.begin_operation();
        for (i, rows) in self.rows {
            let graph = rd.catalog.segment_graph(i);
            let name = graph.map_or("", |id| rd.catalog.graph_name(id as usize));
            let scope = graph
                .map(|_| NamedNode::new(name).map(Term::NamedNode))
                .transpose()?;
            let view = rd.scan_section(
                i,
                rd.catalog
                    .sections(i)
                    .next()
                    .context("missing mask section")?,
            )?;
            let dict = view.dict()?;
            let word = |id: u32| -> Result<String> {
                let id = id as usize;
                ensure!(id < dict.n, "invalid removal ID");
                let data = view.dictionary_block(&dict, id)?;
                let page = dict.block(id / TERMS, id % TERMS / dict.frame_terms, &data)?;
                Ok(std::str::from_utf8(&page.word(id % dict.frame_terms)?)?.to_owned())
            };
            let mut batch = Batch::default();
            let mut bytes = 0;
            for [s, p, o] in rows {
                let terms = [word(s)?, word(p)?, word(o)?];
                // An unseen add can have a different dictionary. Only remove
                // this key if it is absent from the entire post-mask graph.
                if sections[&graph] > 1 {
                    let [s, p, o] = &terms;
                    if (&rd)
                        .internal_quads_for_pattern(
                            Some(&s.parse()?),
                            Some(&p.parse()?),
                            Some(&o.parse()?),
                            Some(scope.as_ref()),
                        )
                        .next()
                        .transpose()?
                        .is_some()
                    {
                        continue;
                    }
                }
                bytes += batch.push(terms)?;
                if bytes >= 1 << 20 {
                    let (words, rows) = std::mem::take(&mut batch).finish();
                    tx.pending.masked_section(name, &words, rows)?;
                    bytes = 0;
                }
            }
            let (words, rows) = batch.finish();
            tx.pending.masked_section(name, &words, rows)?;
        }
        Ok(true)
    }
}
