//! Coalesce compatible requests already waiting at the HTTP publisher.
//! Keep the original routing and idempotency namespaces. Never combine
//! numbered history, large uploads or unknown graph scopes.
use super::super::manifest::Receipt;
use super::*;
use std::collections::BTreeSet;

const WIDTH: usize = 8;

enum Plan {
    Append,
    Wide(BTreeSet<String>),
    Remove(String),
    Edit(String),
}

fn classify(r: GroupUpdate<'_>) -> Option<(&str, Plan)> {
    if let GroupUpdate::Upload { id, data } = r {
        let names = data.graphs.as_ref()?;
        if data.sparql_digest.is_none() || data.source_bytes > crate::reader::SMALL {
            return None;
        }
        return match names.len() {
            1 => Some((id, Plan::Append)),
            2..=64 => Some((id, Plan::Wide(names.clone()))),
            _ => None,
        };
    }
    let GroupUpdate::Sparql { id, text } = r else {
        return None;
    };
    if text.len() > crate::reader::SMALL as usize {
        return None;
    }
    if let Some(groups) = super::super::insert::parse(text).ok()? {
        return match groups.len() {
            1 => Some((id, Plan::Append)),
            2..=64 => Some((id, Plan::Wide(groups.into_keys().collect()))),
            _ => None,
        };
    }
    let scope = route(r).ok()??;
    let name = scope.single_graph()?.to_owned();
    Some((
        id,
        if tombstone::eligible(text).ok()? {
            Plan::Remove(name)
        } else {
            Plan::Edit(name)
        },
    ))
}

impl GraphDatabase {
    pub(super) fn grouped(
        &self,
        requests: &[GroupUpdate<'_>],
        retries: u32,
    ) -> Vec<Result<Commit>> {
        let mut out = Vec::with_capacity(requests.len());
        for chunk in requests.chunks(WIDTH) {
            let plans: Vec<_> = chunk.iter().copied().map(classify).collect();
            let mut start = 0;
            while start < chunk.len() {
                let Some((first_id, plan)) = &plans[start] else {
                    out.extend(self.commit(&chunk[start..=start], retries));
                    start += 1;
                    continue;
                };
                let mut ids = BTreeSet::from([*first_id]);
                let mut end = start + 1;
                while let Some(Some((id, next))) = plans.get(end) {
                    if !ids.insert(*id)
                        || std::mem::discriminant(plan) != std::mem::discriminant(next)
                    {
                        break;
                    }
                    if let (Plan::Remove(g), Plan::Remove(h)) = (plan, next)
                        && g != h
                    {
                        break;
                    }
                    end += 1;
                }
                let group = &chunk[start..end];
                let batch = &plans[start..end];
                let result = if group.len() == 1 {
                    None
                } else {
                    match plan {
                        Plan::Append => None, // already parallel
                        Plan::Remove(name) => self.remove_group(name, group).ok(),
                        Plan::Edit(_) => {
                            // Each exact graph is an independent stream. Keep
                            // dependent requests on that graph in input order.
                            let mut streams = BTreeMap::<_, Vec<_>>::new();
                            for (i, p) in batch.iter().enumerate() {
                                let Some((_, Plan::Edit(g))) = p else {
                                    unreachable!()
                                };
                                streams.entry(g).or_default().push(i);
                            }
                            let jobs = streams.into_iter().collect::<Vec<_>>();
                            let mut done: Vec<_> = jobs
                                .into_par_iter()
                                .flat_map_iter(|(name, indexes)| {
                                    let items: Vec<_> = indexes.iter().map(|&i| group[i]).collect();
                                    let replies = self.group_local(name, &items, retries);
                                    indexes.into_iter().zip(replies)
                                })
                                .collect();
                            done.sort_unstable_by_key(|x| x.0);
                            Some(done.into_iter().map(|x| x.1).collect())
                        }
                        Plan::Wide(_) => {
                            let mut names = BTreeSet::new();
                            for p in batch {
                                let Some((_, Plan::Wide(gs))) = p else {
                                    unreachable!()
                                };
                                names.extend(gs.iter().cloned());
                            }
                            Selection::exact(names).and_then(|scope| {
                                self.barrier(|cut| {
                                    self.stage_group(cut, group[0], Some(&scope), &group[1..])
                                })
                                .ok()
                                .map(|c| replies(group.len(), c))
                            })
                        }
                    }
                };
                out.extend(result.unwrap_or_else(|| self.commit(group, retries)));
                start = end;
            }
        }
        out
    }

    fn group_local(
        &self,
        name: &str,
        items: &[GroupUpdate<'_>],
        retries: u32,
    ) -> Vec<Result<Commit>> {
        let publish = || -> Result<Commit> {
            let gate = *self.gate.lock().unwrap();
            ensure!(gate.active(), Conflict);
            let cut = self.list(gate, Some(graph(name)))?;
            let c = self.publish_group(gate, &cut, name, items[0], &items[1..]);
            ensure!(self.refresh()? == gate, Conflict);
            c
        };
        if items.len() > 1
            && let Ok(c) = publish()
        {
            return replies(items.len(), c);
        }
        self.commit(items, retries)
    }

    // Each document runs separately and sees the previous document's writes.
    // The enclosing slot (or epoch) publishes every receipt together. On a
    // replay or failed statement discard the private group and retry by ID.
    pub(super) fn stage_siblings(
        &self,
        cut: &Cut,
        owner: Graph,
        tx: &mut Transaction,
        rest: &[GroupUpdate<'_>],
    ) -> Result<BTreeMap<String, Receipt>> {
        let mut receipts = BTreeMap::new();
        for &item in rest {
            let id = match item {
                GroupUpdate::Sparql { id, .. } | GroupUpdate::Upload { id, .. } => id,
                _ => unreachable!(),
            };
            let check = self.transaction(cut, owner, id)?;
            ensure!(!check.replay(), Conflict);
            let version = check
                .head
                .version
                .checked_add(1)
                .context("version overflow")?;
            let intent = match item {
                GroupUpdate::Sparql { text, .. } => {
                    let first = std::mem::take(&mut tx.intent);
                    tx.apply(text)?;
                    hex::encode(std::mem::replace(&mut tx.intent, first).finalize())
                }
                GroupUpdate::Upload { data, .. } => {
                    tx.append_upload(data, None)?;
                    hex::encode(data.intent_digest())
                }
                _ => unreachable!(),
            };
            receipts.insert(check.id, Receipt { version, intent });
        }
        Ok(receipts)
    }
}

fn replies(n: usize, commit: Commit) -> Vec<Result<Commit>> {
    debug_assert!(!commit.replayed);
    (0..n)
        .map(|_| {
            Ok(Commit {
                version: commit.version,
                replayed: false,
                conflicts: commit.conflicts,
            })
        })
        .collect()
}
