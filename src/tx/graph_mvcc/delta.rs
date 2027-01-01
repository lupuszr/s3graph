//! Blind inserts publish through their immutable key or an optional directory.
//! Every request owns its key across all epochs, including after compaction.
use super::super::{
    RequestError,
    backend::{DATA, PutBody},
    manifest::{Blob, Part},
};
use super::*;
use crate::{
    catalog::{self, CatalogView},
    format::{Catalog, Codec, MAX_CATALOG_BYTES, Segment, take},
    predicates::{PredicateBuilder, PredicateMode},
    writer::Writer,
};
use bytes::Bytes;

pub(super) const PREFIX: &str = "tx-gi-";
pub(super) const CACHE: usize = 8 << 20;
const WIDTH: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub(super) struct Key(pub Graph, pub Graph);
impl Key {
    pub fn parse(name: &str) -> Result<Self> {
        let b = super::super::wire::raw::<64>(&name[PREFIX.len()..])?;
        Ok(Self(b[..32].try_into()?, b[32..].try_into()?))
    }
    pub(super) fn name(self) -> String {
        format!("{PREFIX}{}{}", hex::encode(self.0), hex::encode(self.1))
    }
    pub(super) fn handle(self) -> u64 {
        let digest = Sha256::new()
            .chain_update(self.0)
            .chain_update(self.1)
            .finalize();
        u64::from_le_bytes(digest[..8].try_into().unwrap()) | (1 << 63)
    }
}

pub(super) struct Cache(Mutex<(LruCache<Key, Bytes>, usize)>);
impl Default for Cache {
    fn default() -> Self {
        Self(Mutex::new((LruCache::unbounded(), 0)))
    }
}
impl Cache {
    pub(super) fn get(&self, key: Key) -> Option<Bytes> {
        self.0.lock().unwrap().0.get(&key).cloned()
    }
    pub(super) fn remember(&self, k: Key, data: Bytes) {
        let cost = data.len() + 256;
        if cost > CACHE {
            return;
        }
        let mut lock = self.0.lock().unwrap();
        let (items, used) = &mut *lock;
        if items.contains(&k) {
            return;
        }
        while *used > CACHE - cost {
            let (_, old) = items.pop_lru().expect("charged insert");
            *used -= old.len() + 256;
        }
        *used += cost;
        items.put(k, data);
    }
}

fn candidate(request: GroupUpdate<'_>) -> Option<(String, &str)> {
    let GroupUpdate::Sparql { id, text } = request else {
        return None;
    };
    // Avoid parsing the common streaming INSERT DATA case a second time.
    if text
        .trim_start()
        .get(..6)
        .is_some_and(|v| v.eq_ignore_ascii_case("INSERT"))
        || !tombstone::eligible(text).ok()?
    {
        return None;
    }
    let scope = route(request).ok()??;
    Some((scope.single_graph()?.to_owned(), id))
}

struct Insert {
    key: Key,
    intent: Graph,
    body: record::Body,
    owners: Vec<Graph>,
}
impl Insert {
    fn prepare(r: GroupUpdate<'_>, mode: Mode, chunk: usize) -> Result<Option<Self>> {
        match r {
            GroupUpdate::Sparql { id, text } => {
                let Some(groups) = super::super::insert::parse(text)? else {
                    return Ok(None);
                };
                let Some(owner) = Self::owner(mode, groups.keys().map(|s| s.as_ref())) else {
                    return Ok(None);
                };
                let batches = groups.into_iter().map(|(name, batch)| {
                    let (terms, rows) = batch.finish();
                    Ok((name, terms, rows))
                });
                Self::build(mode, chunk, id, graph(text), owner, batches).map(Some)
            }
            GroupUpdate::Upload { id, data } => {
                let (Some(names), Some(intent)) = (&data.graphs, data.sparql_digest) else {
                    return Ok(None);
                };
                let Some(owner) = Self::owner(mode, names.iter().map(String::as_str)) else {
                    return Ok(None);
                };
                data.with_groups(|groups| Self::build(mode, chunk, id, intent, owner, groups))
                    .map(Some)
            }
            _ => Ok(None),
        }
    }

    fn owner<'a>(mode: Mode, mut names: impl ExactSizeIterator<Item = &'a str>) -> Option<Graph> {
        match names.len() {
            1 => Some(graph(names.next()?)),
            2..=64 if mode.shared() => Some(SHARED),
            _ => None,
        }
    }

    fn build<G: AsRef<str>, T: AsRef<str>>(
        mode: Mode,
        chunk: usize,
        id: &str,
        intent: Graph,
        owner: Graph,
        groups: impl IntoIterator<
            Item = Result<(G, Vec<T>, Vec<crate::format::Row>)>,
            IntoIter: ExactSizeIterator,
        >,
    ) -> Result<Self> {
        ensure!(!id.is_empty() && id.len() <= 1024, "invalid insert ID");
        let request = if owner == SHARED {
            Sha256::new()
                .chain_update(b"shared-insert\0")
                .chain_update(id)
                .finalize()
                .into()
        } else {
            graph(id)
        };
        let key = Key(owner, request);
        ensure!(key.0 != SEED && key.0 != RECEIPTS);
        let mut data = record::SegmentBuffer::new(chunk);
        let mut builder = PredicateBuilder::new(PredicateMode::Local);
        let mut catalog = Catalog::new(Codec::AdaptiveV1, false);
        let mut ids = BTreeMap::<String, u32>::new();
        let groups = groups.into_iter();
        let count = groups.len();
        let mut owners = Vec::new();
        let mut filters = crate::reader::persistent::FilterGroups::default();
        for group in groups {
            let (g, terms, mut rows) = group?;
            let name = g.as_ref();
            let hash = graph(name);
            ensure!(
                ![SEED, RECEIPTS, PROJECTIONS, SHARED].contains(&hash)
                    && (hash == owner || owner == SHARED)
                    && !rows.is_empty(),
                "invalid insert group"
            );
            if mode == Mode::Routed || owner == SHARED {
                owners.push(hash);
            }
            let graph_id = (!name.is_empty()).then(|| {
                if let Some(&i) = ids.get(name) {
                    return i;
                }
                let i = catalog.graphs.len() as u32;
                catalog.graphs.push(name.to_owned());
                ids.insert(name.to_owned(), i);
                i
            });
            let start = data.len();
            let mut ibf = crate::reader::persistent::local(&terms, &rows)?;
            if count > 1 {
                let last = catalog.segments.len() + 1 == count;
                ibf = filters.prepare(&mut catalog.segments, start, last, ibf)?;
            }
            let mut w = Writer::new(&mut data, Default::default()).with_predicates(&mut builder);
            let section = w
                .write_filtered(name, &terms, &mut rows, ibf)
                .map_err(|e| {
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::FileTooLarge)
                    {
                        RequestError::InsertObjectTooLarge.into()
                    } else {
                        e
                    }
                })?;
            let size = w.finish()?.objects_bytes;
            ensure!(size == (data.len() - start) as u64 && size > 0);
            catalog.segments.push(Segment {
                graph_id,
                placement: None,
                bytes: size,
                sections: vec![section],
            });
        }
        ensure!(!catalog.segments.is_empty());
        builder.finish(&mut catalog)?;
        let cat = catalog::encode(&catalog)?;
        let nonce = rand::random::<[u8; 16]>();
        let body = record::encode(&mode.insert_path(key), intent, nonce, &cat, data)?;
        owners.sort_unstable();
        owners.dedup();
        Ok(Self {
            key,
            intent,
            body,
            owners,
        })
    }
}
impl GraphDatabase {
    fn insert_record(&self, key: Key) -> Result<Bytes> {
        let cache = &self.inserts;
        if let Some(bytes) = cache.get(key) {
            return Ok(bytes);
        }
        let name = self.mode.insert_path(key);
        let bytes = record::load(&self.db, &name)?;
        cache.remember(key, bytes.clone());
        Ok(bytes)
    }

    fn publish_insert(&self, item: &Insert) -> Result<Commit> {
        let before = if self.mode.indexed() {
            self.directory.last(item.key.0)
        } else {
            0
        };
        let name = self.mode.insert_path(item.key);
        let blob = Blob {
            name,
            bytes: item.body.len() as u64,
            digest: item.body.digest()?,
        };
        let event = routes::Event::insert(item.key);
        if let Some(routes) = &self.routes {
            routes.reserve_all(self, &item.owners, event)?;
        }
        let outcome = self.db.upload_body(&blob, &item.body);
        let replayed = if outcome.as_ref().is_ok_and(|o| o.written) {
            if self.db.remote() && !outcome.as_ref().is_ok_and(|o| o.verified) {
                record::verify_upload(&self.db, &blob, self.insert_chunk_bytes)?;
            }
            // Only a fresh, verified create proves that our
            // exact bytes won. Do not cache a losing retry's random IDs.
            if self.cache_written_deltas
                && let Some(view) = record::cached_upload(&item.body)
            {
                self.inserts.remember(item.key, view);
            }
            false
        } else {
            // A conditional miss or a lost connection can mean the same
            // request already committed. The original blank nodes win.
            let bytes = match self.insert_record(item.key) {
                Ok(bytes) => bytes,
                Err(e) => {
                    outcome?;
                    return Err(e);
                }
            };
            ensure!(bytes[8..40] == item.intent, RequestError::RequestIdMismatch);
            if let super::super::Medium::Disk(dir) = &self.db.storage {
                std::fs::File::open(dir)?.sync_all()?;
            }
            true
        };
        if let Some(routes) = &self.routes
            && !replayed
        {
            for &owner in &item.owners {
                routes.confirm(owner, event);
            }
        }
        if let Some(index) = &self.reverse {
            index.remember(&blob.name);
        }
        let (replayed, conflicts) = if self.mode.indexed() {
            self.index_insert(item.key, replayed, before)?
        } else {
            (replayed, 0)
        };
        Ok(Commit {
            revision: None,
            version: item.key.handle(),
            replayed,
            conflicts,
        })
    }

    /// Publish independently retryable requests and return results in input order.
    /// Use one [GroupUpdate::Batch] for atomic changes across graphs.
    pub fn commit(&self, requests: &[GroupUpdate<'_>], retries: u32) -> Vec<Result<Commit>> {
        if !self.share_delete_reads || requests.len() < 2 {
            return self.commit_ordered(requests, retries, false);
        }
        let mut replies = Vec::with_capacity(requests.len());
        let mut start = 0;
        let mut i = 0;
        while i < requests.len() {
            let Some((name, first)) = candidate(requests[i]) else {
                i += 1;
                continue;
            };
            let mut ids = std::collections::HashSet::from([first]);
            let mut end = i + 1;
            while end < requests.len() && end - i < WIDTH {
                let Some((g, id)) = candidate(requests[end]) else {
                    break;
                };
                if g != name || !ids.insert(id) {
                    break;
                }
                end += 1;
            }
            if end - i > 1 {
                replies.extend(self.commit_ordered(&requests[start..i], retries, false));
                let batch = &requests[i..end];
                // No writes have started if observation or assembly failed.
                // Retry separately with the ordinary conflict policy.
                replies.extend(
                    self.remove_group(&name, batch)
                        .unwrap_or_else(|_| self.commit_ordered(batch, retries, false)),
                );
                start = end;
            }
            i = end;
        }
        replies.extend(self.commit_ordered(&requests[start..], retries, false));
        replies
    }

    pub(super) fn commit_ordered(
        &self,
        requests: &[GroupUpdate<'_>],
        retries: u32,
        history: bool,
    ) -> Vec<Result<Commit>> {
        let publish = |item: &mut Insert| -> Result<Commit> {
            if !history {
                return self.publish_insert(item);
            }
            let scope = if item.key.0 == SHARED {
                item.owners.iter().copied().collect()
            } else {
                std::collections::BTreeSet::from([item.key.0])
            };
            let observed = self.capture_parent(item.key)?;
            if !observed.as_ref().is_some_and(|x| x.1)
                && let Some(c) = self.replay_revision(&scope, item.key.1, item.intent)?
            {
                return Ok(c);
            }
            let inline = self.capture.options.inline && self.mode == Mode::Tombstones;
            let mut parent = observed.map(|x| x.0);
            // Even after disabling inline writes, an earlier DELETE can own
            // this request ID. Check the observed state before publishing.
            if self.mode == Mode::Tombstones && parent.is_none() {
                parent = Some(self.observe_insert(&scope)?);
            }
            let id = revisions::revision_id(&scope, item.key.1);
            let mut embedded = false;
            if let Some(cut) = &mut parent {
                if let Some(c) = self.replay_delta(item.key, item.intent, cut)? {
                    return Ok(c);
                }
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    cut.inserts.entry(item.key)
                {
                    entry.insert(true);
                    if inline {
                        let bytes = self.encode_revision(
                            &scope,
                            &id,
                            item.intent,
                            cut.clone(),
                            item.key.handle(),
                        )?;
                        embedded = record::embed(
                            &mut item.body,
                            &item.key.name(),
                            bytes,
                            self.insert_chunk_bytes,
                        )?;
                        if embedded {
                            self.mark_embedded()?;
                        }
                    }
                }
            }
            let mut c = self.publish_insert(item)?;
            if c.replayed {
                if let Some(winner) = self.replay_winner(&id, item.intent)? {
                    return Ok(winner);
                }
                parent = None;
            } else if embedded {
                c.revision = Some(id);
                return Ok(c);
            }
            let cut = match parent {
                Some(cut) => cut,
                None => self.observe_insert(&scope)?,
            };
            self.persist_revision(&scope, id, item.intent, cut, c)
        };
        let mut out = Vec::with_capacity(requests.len());
        let mut ready = Vec::<Insert>::new();
        let flush = |items: &mut Vec<Insert>, out: &mut Vec<Result<Commit>>| {
            if items.len() == 1 {
                out.push(publish(&mut items[0]))
            } else if !items.is_empty() {
                out.extend(items.par_iter_mut().map(publish).collect::<Vec<_>>())
            }
            items.clear();
        };
        for &r in requests {
            let parsed = if self.insert_filter.is_none() {
                Insert::prepare(r, self.mode, self.insert_chunk_bytes)
            } else {
                Ok(None)
            };
            if let Ok(Some(item)) = parsed {
                if ready.len() == WIDTH
                    || ready.iter().any(|p| p.key == item.key)
                    || item.body.len() > crate::reader::SMALL as usize
                {
                    flush(&mut ready, &mut out);
                }
                ready.push(item);
                if ready[0].body.len() > crate::reader::SMALL as usize {
                    flush(&mut ready, &mut out)
                }
                continue;
            }
            flush(&mut ready, &mut out);
            out.push((|| {
                parsed?;
                let scope = route(r)?;
                let mut observed = None;
                let revision = if history {
                    let owners = scope
                        .as_ref()
                        .and_then(Selection::exact_names)
                        .unwrap_or_default()
                        .into_iter()
                        .collect();
                    let (id, intent) = archive::operation(r);
                    let mut absent = false;
                    if let Some(name) = scope.as_ref().and_then(Selection::single_graph)
                        && let GroupUpdate::Sparql { text, .. } = r
                        && self.capture.options.discovery_enabled(self.remote())
                        && tombstone::eligible(text)?
                        && let Some((cut, skip)) = self.capture_parent(Key(graph(name), id))?
                    {
                        observed = Some(cut);
                        absent = skip;
                    }
                    if !absent && let Some(c) = self.replay_revision(&owners, id, intent)? {
                        return Ok(c);
                    }
                    Some((owners, id, intent))
                } else {
                    None
                };
                let mut attempt = 0;
                loop {
                    let result = match (self.mode, scope.as_ref().and_then(Selection::single_graph))
                    {
                        (mode, Some(name)) if mode != Mode::Inserts => {
                            self.commit_local(r, name, history, observed.take())
                        }
                        _ => self.wide(r, scope.as_ref(), history),
                    };
                    match result {
                        Err(e) if e.is::<Conflict>() && attempt < retries => {
                            pause(attempt);
                            attempt += 1
                        }
                        Ok((mut c, cut)) => {
                            c.conflicts = attempt;
                            if c.revision.is_some() {
                                return Ok(c);
                            }
                            if let Some((owners, id, intent)) = revision {
                                if c.replayed
                                    && let Some(winner) = self.replay_winner(
                                        &revisions::revision_id(&owners, id),
                                        intent,
                                    )?
                                {
                                    return Ok(winner);
                                }
                                let cut = match cut {
                                    Some(cut) => cut,
                                    None => self.observe_insert(&owners)?,
                                };
                                return self.revised_commit(&owners, id, intent, cut, c);
                            }
                            return Ok(c);
                        }
                        Err(e) => return Err(e),
                    }
                }
            })());
        }
        flush(&mut ready, &mut out);
        out
    }

    // The object key is listed once. A logical component can be
    // consumed independently of the other graphs in this same receipt.
    pub(super) fn shared_scope(&self, id: Graph) -> Result<Arc<[Graph]>> {
        if let Some(ids) = self.shared_scopes.lock().unwrap().get(&id).cloned() {
            return Ok(ids);
        }
        let bytes = self.insert_record(Key(SHARED, id))?;
        self.decode_owners(id, bytes)
    }

    pub(super) fn decode_owners(&self, id: Graph, bytes: Bytes) -> Result<Arc<[Graph]>> {
        let n = u32::from_le_bytes(bytes[96..100].try_into()?) as usize;
        ensure!(
            n <= MAX_CATALOG_BYTES && n + 132 <= bytes.len(),
            "bad shared catalog"
        );
        let cat = CatalogView::parse(catalog::unpack(record::catalog_bytes(&bytes, n)?)?)?;
        ensure!(cat.transaction_layout() && cat.graph_count() <= 64);
        let mut ids = std::collections::BTreeSet::new();
        for i in 0..cat.segment_count() {
            let hash = graph(match cat.segment_graph(i) {
                Some(g) => {
                    ensure!((g as usize) < cat.graph_count(), "unknown insert graph");
                    cat.graph_name(g as usize)
                }
                None => "",
            });
            ensure!(![SEED, RECEIPTS, SHARED, PROJECTIONS].contains(&hash));
            ids.insert(hash);
        }
        ensure!((2..=64).contains(&ids.len()), "invalid shared graph count");
        let ids: Arc<[Graph]> = ids.into_iter().collect::<Vec<_>>().into();
        self.shared_scopes.lock().unwrap().put(id, ids.clone());
        Ok(ids)
    }

    fn decode_insert(&self, key: Key, shared: bool) -> Result<(String, Vec<Part>, Source)> {
        let physical = if shared { Key(SHARED, key.1) } else { key };
        let bytes = self.insert_record(physical)?;
        let mut b = &bytes[40..];
        let id = take::<16>(&mut b)?;
        let digest = take::<32>(&mut b)?;
        let size = u64::from_le_bytes(take(&mut b)?);
        let n = u32::from_le_bytes(take(&mut b)?) as usize;
        ensure!(
            n <= MAX_CATALOG_BYTES && n + 32 <= b.len() && size > 0,
            "bad insert size"
        );
        let view = CatalogView::parse(catalog::unpack(record::catalog_bytes(&bytes, n)?)?)?;
        ensure!(view.transaction_layout(), "bad insert layout");
        let cat = view.into_owned();
        ensure!((shared || cat.graphs.len() <= 1) && !cat.segments.is_empty());
        let mut selected = None;
        let source = record::source(self.mode.insert_path(physical), &bytes, n, size)?;
        let blob = Blob {
            name: format!("{DATA}{}", hex::encode(id)),
            bytes: size,
            digest: hex::encode(digest),
        };
        let packed = cat.segments.len() > 1;
        let mut parts = Vec::with_capacity(cat.segments.len());
        let mut offset = 0u64;
        for segment in cat.segments {
            ensure!(
                segment.bytes > 0 && segment.bytes <= size - offset && segment.sections.len() == 1,
                "bad insert segment"
            );
            let name = match segment.graph_id {
                Some(i) => cat
                    .graphs
                    .get(i as usize)
                    .context("unknown graph")?
                    .as_str(),
                None => "",
            };
            if graph(name) == key.0 {
                selected = Some((name.to_owned(), segment.graph_id));
            } else {
                ensure!(shared, "bad insert graph");
            }
            let extent = if packed {
                Some(super::super::packing::Extent {
                    offset: offset.try_into()?,
                    total: size.try_into()?,
                })
            } else {
                None
            };
            offset += segment.bytes;
            parts.push(Part {
                origin: None,
                blob: blob.clone(),
                segment,
                index: None,
                staged: false,
                tree_id: None,
                dirty: true,
                extent,
                deleted: Default::default(),
            });
        }
        ensure!(offset == size, "incomplete insert");
        if packed {
            super::super::wire::restore_indexes(&mut parts, cat.predicate_index)?;
        } else {
            parts[0].index = cat.predicate_index;
        }
        let (name, id) = selected.context("bad insert graph")?;
        parts.retain(|p| p.segment.graph_id == id);
        Ok((name, parts, source))
    }

    pub(super) fn add_deltas(
        &self,
        cut: &Cut,
        scope: Option<&Selection>,
        all: &mut Manifest,
        sources: &mut BTreeMap<String, Source>,
    ) -> Result<()> {
        let names = scope.and_then(Selection::exact_names);
        let keys: Vec<_> = cut
            .inserts
            .iter()
            .filter_map(|(&key, &active)| {
                (active && names.as_ref().is_none_or(|n| n.contains(&key.0))).then_some(key)
            })
            .collect();
        let mut ids = all
            .graphs
            .iter()
            .enumerate()
            .map(|(i, g)| (g.clone(), i as u32))
            .collect::<BTreeMap<_, _>>();
        for chunk in keys.chunks(16) {
            let parts = chunk
                .par_iter()
                .map(|&k| self.decode_insert(k, cut.shared.contains(&k)))
                .collect::<Result<Vec<_>>>()?;
            for (key, (name, mut segments, source)) in chunk.iter().zip(parts) {
                if !name.is_empty() {
                    let id = if let Some(&i) = ids.get(&name) {
                        i
                    } else {
                        let i = all.graphs.len().try_into()?;
                        all.graphs.push(name.clone());
                        ids.insert(name, i);
                        i
                    };
                    for part in &mut segments {
                        part.segment.graph_id = Some(id);
                    }
                }
                if !matches!(source, Source::Standalone) {
                    let blob = &segments[0].blob;
                    // A prior branch can also own a folded extent of this
                    // receipt. Require matching physical contents in that case.
                    if sources.insert(blob.name.clone(), source).is_some() {
                        ensure!(
                            cut.shared.contains(key)
                                && all
                                    .parts
                                    .iter()
                                    .rev()
                                    .find(|p| p.blob.name == blob.name)
                                    .is_some_and(|p| p.blob == *blob),
                            "duplicate insert object"
                        );
                    }
                }
                all.parts.append(&mut segments);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouped_pages_are_verified_before_pruning_and_survive_promotion() -> Result<()> {
        use crate::query::Answer;
        let dir = tempfile::tempdir()?;
        let open = || Database::local(dir.path())?.into_graph_tombstones(None);
        let db = open()?;
        // Deliberately distinct dictionaries. The ninth segment has only
        // inline filters but also carries the preceding eight sections' pages.
        let groups = (0..9).map(|i| {
            let n = if i == 8 { 1 } else { 1024 };
            let mut words: Vec<_> = (0..n).map(|j| format!("<urn:o{i}-{j:04}>")).collect();
            words.push("<urn:p>".to_string());
            words.extend((0..n).map(|j| format!("<urn:s{i}-{j:04}>")));
            let rows = (0..n).map(|j| [n + 1 + j, n, j]).collect();
            Ok(("urn:big", words, rows))
        });
        let item = Insert::build(db.mode, 1024, "grouped", [9; 32], graph("urn:big"), groups)?;
        assert!(!db.publish_insert(&item)?.replayed);
        let old = db.snapshot()?;
        let query = |pattern: &str| format!("ASK {{ GRAPH <urn:big> {{ {pattern} }} }}");
        let subject = query("<urn:s3-0020> <urn:p> ?o");
        let object = query("?s <urn:p> <urn:o3-0020>");
        for sql in [&subject, &object] {
            let mut prepared = open()?.prepare_query(None, sql, false)?;
            assert_eq!(prepared.execute()?, Answer::Ask(true));
            assert_eq!(prepared.metrics().ibf_page_reads, 1);
            assert_eq!(prepared.metrics().ibf_page_bytes, 8 * 1289);
            prepared.replay();
            assert_eq!(prepared.execute()?, Answer::Ask(true));
            assert_eq!(prepared.metrics().ibf_page_reads, 0);
        }
        // Cold grouped ranges must obey the reader's coalescing and I/O budgets.
        let reader = || {
            let db = open()?;
            let (manifest, lease, _) = db.assemble(&db.current()?, None, false)?;
            manifest.reader(lease)
        };
        let mut limited = reader()?;
        limited.policy.max_range_bytes = 3 * 1289;
        assert_eq!(limited.query(&subject)?, Answer::Ask(true));
        assert_eq!(limited.metrics().ibf_page_reads, 3);
        let mut denied = reader()?;
        denied.set_read_limits(crate::reader::ReadLimits {
            bytes: 8 * 1289 - 1,
            ..Default::default()
        });
        assert!(denied.query(&subject).is_err());
        let mut invalid = reader()?;
        invalid.catalog.segments[1].sections[0].ibf[49..53]
            .copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(invalid.query(&subject).is_err());

        let mismatch = query("<urn:s3-0020> <urn:p> <urn:o3-0021>");
        assert_eq!(
            open()?.prepare_query(None, &mismatch, false)?.execute()?,
            Answer::Ask(false)
        );
        let path = dir.path().join(db.mode.insert_path(item.key));
        let mut data = std::fs::read(&path)?;
        let n = u32::from_le_bytes(data[96..100].try_into()?) as usize;
        let catalog = CatalogView::parse(catalog::unpack(Bytes::copy_from_slice(
            &data[100..100 + n],
        ))?)?;
        let first = catalog.sections(0).next().unwrap();
        let at = 132 + n + u32::from_le_bytes(first.ibf()[49..53].try_into()?) as usize;
        data[at + 12] ^= 1;
        std::fs::write(&path, &data)?;
        assert!(
            open()?
                .prepare_query(None, &subject, false)?
                .execute()
                .is_err()
        );
        assert_eq!(
            open()?.prepare_query(None, &object, false)?.execute()?,
            Answer::Ask(true)
        );
        data[at + 12] ^= 1;
        std::fs::write(&path, &data)?;
        let erase = GroupUpdate::Sparql {
            id: "erase",
            text: "DELETE DATA { GRAPH <urn:big> { <urn:s3-0020> <urn:p> <urn:o3-0020> } }",
        };
        db.commit(&[erase], 0).pop().unwrap()?;
        assert_eq!(db.compact_inserts()?, 1);
        let after = open()?;
        assert_eq!(
            after.prepare_query(None, &subject, false)?.execute()?,
            Answer::Ask(false)
        );
        assert_eq!(
            after.prepare_query(Some(old), &subject, false)?.execute()?,
            Answer::Ask(true)
        );
        assert_eq!(
            after
                .prepare_query(None, &query("<urn:s1-0005> <urn:p> ?o"), false)?
                .execute()?,
            Answer::Ask(true)
        );
        Ok(())
    }

    #[test]
    fn delta_payload_is_a_shared_verified_slice_and_eviction_is_bounded() -> Result<()> {
        let item = Insert::prepare(
            GroupUpdate::Sparql {
                id: "first",
                text: "INSERT DATA { <urn:a> <urn:b> 1 }",
            },
            Mode::Inserts,
            record::chunk_bytes(None)?,
        )?
        .unwrap();
        let payload = record::cached_upload(&item.body).unwrap();
        let record::Body::Small(data) = &item.body else {
            panic!("unexpected spill")
        };
        assert_eq!(payload.as_ptr(), data.as_ptr());
        let cache = Cache::default();
        cache.remember(item.key, payload.clone());
        cache.remember(item.key, Bytes::from_static(b"other"));
        {
            let lock = cache.0.lock().unwrap();
            assert_eq!(lock.1, payload.len() + 256);
            assert_eq!(lock.0.peek(&item.key).unwrap().as_ptr(), payload.as_ptr());
        }
        for i in 0..=8 {
            cache.remember(Key([1; 32], [i; 32]), Bytes::from(vec![0; 1 << 20]));
        }
        let lock = cache.0.lock().unwrap();
        assert!(lock.1 <= CACHE);
        assert_eq!(lock.0.len(), 7);
        assert!(!lock.0.contains(&item.key));
        Ok(())
    }
}
