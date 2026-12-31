use super::*;
use crate::{catalog::CatalogView, routing::Scope};
use bytes::Bytes;
use std::collections::BTreeSet;

pub(in crate::reader) enum Routing {
    Missing,
    Local,
    External {
        slots: Vec<(usize, usize)>,
        layout: [u8; 32],
    },
}

impl Routing {
    fn open(catalog: &CatalogView) -> Result<Self> {
        if catalog.ibf_directory().is_empty() {
            return Ok(
                if (0..catalog.segment_count())
                    .any(|i| catalog.sections(i).any(|s| !s.ibf().is_empty()))
                {
                    Self::Local
                } else {
                    Self::Missing
                },
            );
        }
        let mut slots = vec![];
        let mut digest = Sha256::new();
        for i in 0..catalog.segment_count() {
            for (j, s) in catalog.sections(i).enumerate() {
                bind(&mut digest, s);
                slots.push((i, j));
            }
        }
        let layout = digest.finalize().into();
        Directory::parse(catalog.ibf_directory(), slots.len(), layout, true)?;
        Ok(Self::External { slots, layout })
    }
}

impl Reader {
    pub(in crate::reader) fn has_disk_ibf(&self) -> bool {
        matches!(
            self.disk_ibf.get(),
            Some(Routing::Local | Routing::External { .. })
        )
    }

    pub(super) fn disk_routing(&self) -> Result<Option<&Routing>> {
        if self.disk_ibf.get().is_none() {
            let _ = self.disk_ibf.set(Routing::open(&self.catalog)?);
        }
        Ok(self.disk_ibf.get())
    }

    fn fetch_ibf(
        &self,
        dir: &Directory<'_>,
        local: Option<(usize, SectionRef<'_>)>,
        role: usize,
        h: u64,
    ) -> Result<Bytes> {
        let (off, n, pin) = dir.range(role, h);
        let (id, base) = local.map_or((usize::MAX, 0), |(i, s)| (i, s.start));
        let start = base.checked_add(off).context("IBF offset overflow")?;
        let key = (id, start, (n as u32) | 0x8000_0000);
        if let Some(bytes) = self.cache.borrow_mut().get(key) {
            self.record(|m| m.ibf_page_hits += 1);
            return Ok(bytes);
        }
        self.check_cancelled()?;
        let bytes = if n == 0 {
            Bytes::new()
        } else if let Some((i, s)) = local {
            ensure!(
                base.checked_add(dir.len())
                    .is_some_and(|v| v <= s.index(0).0),
                "IBF overlaps SPO"
            );
            self.read_segment(i, start, n as u64)?.into_bytes()
        } else {
            self.account(None, n)?;
            self.source.get(OBJECT, start, n, dir.len())?
        };
        if n != 0 {
            self.record(|m| {
                m.ibf_page_reads += 1;
                m.ibf_page_bytes += bytes.len() as u64;
            });
        }
        ensure!(
            bytes.len() == n && &Sha256::digest(&bytes)[..] == pin,
            "IBF page digest mismatch"
        );
        self.cache.borrow_mut().put(key, bytes.clone());
        Ok(bytes)
    }

    pub(crate) fn routed_hits(
        &self,
        pat: &[Option<String>; 3],
        graph: Scope,
        from: Option<&BTreeSet<u32>>,
    ) -> Result<Option<Vec<Hit>>> {
        if let Some(bank) = &self.interleaved {
            return Ok(bank.candidates(pat));
        }
        if !self.routing_eligible(pat, graph, from) {
            return Ok(None);
        }
        let routing = self.disk_routing()?.context("missing IBF directory")?;
        let keys = [pat[0].as_deref(), pat[2].as_deref()].map(|v| v.map(|s| hash(s.as_bytes())));
        match routing {
            Routing::Missing => Ok(self.memory_hits(pat)),
            Routing::External { slots, layout } => {
                let dir =
                    Directory::open(self.catalog.ibf_directory(), slots.len(), *layout, true)?;
                let mut hits: Option<Vec<usize>> = None;
                let tuned = self.optimizations.partition_probes;
                let mut order = [0, 1];
                if tuned {
                    order.sort_by_key(|&role| {
                        keys[role].map_or(usize::MAX, |h| {
                            if dir.cached(self, role, h) {
                                0
                            } else {
                                dir.range(role, h).1
                            }
                        })
                    });
                }
                for role in order {
                    let Some(h) = keys[role] else { continue };
                    if tuned && !dir.cached(self, role, h) {
                        let bytes = dir.range(role, h).1;
                        if let Some(ids) = &hits {
                            if ids.len() <= 4
                                && self.direct_cheaper(
                                    &ids.iter()
                                        .map(|&id| (slots[id].0, slots[id].1, id))
                                        .collect::<Vec<_>>(),
                                    bytes,
                                )
                            {
                                self.record(|m| m.ibf_bypasses += 1);
                                break;
                            }
                        } else if let Some(p) = pat[1].as_deref()
                            && let Some(short) = self.shortlist(p, slots)
                            && self.direct_cheaper(&short, bytes)
                        {
                            self.record(|m| m.ibf_bypasses += 1);
                            return Ok(Some(short));
                        }
                    }
                    let page = self.fetch_ibf(&dir, None, role, h)?;
                    let mut found = vec![];
                    probe(&page, dir.count, h, |id| found.push(id))?;
                    if tuned
                        && keys.iter().all(Option::is_some)
                        && hits.is_none()
                        && let Some(posting) =
                            pat[1].as_deref().and_then(|p| self.catalog.lookup(p))
                    {
                        found.retain(|&id| {
                            !matches!(posting.section(id), crate::predicates::Match::Absent)
                        });
                    }
                    found.sort_unstable();
                    ensure!(found.windows(2).all(|v| v[0] < v[1]), "duplicate IBF lane");
                    if let Some(prev) = &mut hits {
                        prev.retain(|x| found.binary_search(x).is_ok());
                    } else {
                        hits = Some(found);
                    }
                    if hits.as_ref().is_some_and(Vec::is_empty) {
                        break;
                    }
                }
                Ok(hits.map(|ids| {
                    ids.into_iter()
                        .map(|id| {
                            let (i, j) = slots[id];
                            (i, j, id)
                        })
                        .collect()
                }))
            }
            Routing::Local => {
                let mut pending = grouped::Probes::default();
                let mut hits = vec![];
                let postings = pat[1].as_deref().and_then(|p| self.catalog.lookup(p));
                for (i, first) in self.segments_for(graph, true) {
                    if from.is_some_and(|ids| {
                        !self
                            .catalog
                            .segment_graph(i)
                            .is_some_and(|g| ids.contains(&g))
                    }) {
                        continue;
                    }
                    self.check_cancelled()?;
                    for (j, s) in self.catalog.sections(i).enumerate() {
                        let ordinal = first + j;
                        if matches!(
                            postings.as_ref().map(|p| p.section(ordinal)),
                            Some(crate::predicates::Match::Absent)
                        ) {
                            continue;
                        }
                        // Legacy or uncovered sections always go to exact lookup.
                        if !s.ibf().is_empty() {
                            let dir = Directory::local(s, self.catalog.ibf_check(i, j))?;
                            if dir.mode == GROUPED {
                                pending.push(self, (i, j, ordinal), dir)?;
                                if pending.full() {
                                    pending.flush(self, &keys, &mut hits)?;
                                }
                                continue;
                            }
                            let mut matched = true;
                            for (role, key) in keys.iter().enumerate() {
                                let Some(&h) = key.as_ref() else { continue };
                                let mut yes = false;
                                if dir.mode == INLINE {
                                    // The inline bytes share the authenticated catalog record.
                                    let (off, len, _) = dir.range(role, h);
                                    probe(&dir.inline[off as usize..][..len], 1, h, |_| {
                                        yes = true
                                    })?;
                                } else {
                                    let page = self.fetch_ibf(&dir, Some((i, s)), role, h)?;
                                    probe(&page, 1, h, |_| yes = true)?;
                                }
                                if !yes {
                                    matched = false;
                                    break;
                                }
                            }
                            if !matched {
                                continue;
                            }
                        }
                        pending.flush(self, &keys, &mut hits)?;
                        hits.push((i, j, ordinal));
                    }
                }
                pending.flush(self, &keys, &mut hits)?;
                Ok(Some(hits))
            }
        }
    }
}
