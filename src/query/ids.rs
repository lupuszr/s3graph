//! Compact BGP bindings. IDs never escape this query or its graph scope.
mod translated;

use super::index::IndexRange;
use crate::spareval::{InternalQuad, QueryableDataset};
use crate::{
    dict::Dict,
    format::TERMS,
    predicates::Match,
    reader::{Reader, View},
    routing::Scope,
};
use anyhow::{Context, Result, ensure};
use genawaiter::rc::{Co, Gen};
use oxrdf::Term;
use spargebra::{Query, algebra::GraphPattern as G, term::NamedNodePattern};
use std::{cell::RefCell, io, num::NonZeroU32, rc::Rc};
use translated::Translated;

// IDs are one-based. None uses the zero niche, even in a sparse tuple.
pub(super) type Id = NonZeroU32;
const _: () = assert!(size_of::<Option<Id>>() == 4);
type Item = io::Result<InternalQuad<Id>>;

pub(super) struct Bindings<'a> {
    data: Rc<Dictionary<'a>>,
    pub(super) graph: Option<Id>,
    thresholds: RefCell<std::collections::VecDeque<(bool, usize)>>,
}

enum Dictionary<'a> {
    One(Section<'a>),
    Many(Translated<'a>),
}

struct Section<'a> {
    view: View<'a>,
    dict: Rc<Dict>,
    ordinal: usize,
    // Only constants in the query, never a map of all encountered RDF terms.
    constants: RefCell<Vec<(Term, Id)>>,
}

impl<'a> Bindings<'a> {
    fn reader(&self) -> &'a Reader {
        match &*self.data {
            Dictionary::One(data) => data.view.rd,
            Dictionary::Many(data) => data.rd,
        }
    }
    /// Called only after the planner has accepted a plain single-scope BGP.
    pub(super) fn for_bgp(rd: &'a Reader, query: &Query) -> Result<Option<Self>> {
        let Query::Select {
            pattern: G::Project { inner, .. },
            dataset: None,
            ..
        } = query
        else {
            return Ok(None);
        };
        let (scope, name, body) = match inner.as_ref() {
            G::Graph {
                name: NamedNodePattern::NamedNode(name),
                inner,
            } => (
                Some(rd.graph_id(name.as_str()).context("missing graph")?),
                Some(name),
                inner.as_ref(),
            ),
            body if !rd.policy.union => (None, None, body),
            _ => return Ok(None),
        };
        let G::Bgp { patterns } = body else {
            return Ok(None);
        };
        let mut sections = rd
            .segments_for(Scope::One(scope), true)
            .flat_map(|(i, base)| {
                rd.catalog
                    .sections(i)
                    .enumerate()
                    .map(move |(j, s)| (i, base + j, s))
            });
        let Some((i, ordinal, s)) = sections.next() else {
            return Ok(None);
        };
        rd.check_cancelled()?;
        if sections.next().is_some() {
            let data = Translated::new(rd, scope);
            let graph = name.map(|n| data.encode(n.clone().into())).transpose()?;
            rd.stats.borrow_mut().planning.translated_ids = true;
            return Ok(Some(Self {
                thresholds: std::mem::take(&mut rd.stats.borrow_mut().planning.thresholds).into(),
                data: Rc::new(Dictionary::Many(data)),
                graph,
            }));
        }
        // Preserve catalog-only negative lookups. Do not eagerly open a
        // dictionary that the ordinary scan can rule out before any I/O.
        for pattern in patterns {
            let predicate = pattern.predicate.to_string();
            if s.predicate(&predicate) == Some(false)
                || matches!(
                    rd.catalog.lookup(&predicate).map(|p| p.section(ordinal)),
                    Some(Match::Absent)
                )
            {
                return Ok(None);
            }
        }
        rd.prefetch_batch(&[(i, s)])?;
        let view = rd.section(i, s);
        let dict = view.dict()?;
        // Leave room for absent constants, including the graph name.
        if dict.n > u32::MAX as usize - (3 * patterns.len() + 1) {
            return Ok(None);
        }
        let data = Section {
            view,
            dict,
            ordinal,
            constants: RefCell::default(),
        };
        let graph = name.map(|n| data.encode(n.clone().into())).transpose()?;
        rd.stats.borrow_mut().planning.local_ids = true;
        Ok(Some(Self {
            thresholds: std::mem::take(&mut rd.stats.borrow_mut().planning.thresholds).into(),
            data: Rc::new(Dictionary::One(data)),
            graph,
        }))
    }
}

impl Section<'_> {
    fn encode(&self, term: Term) -> Result<Id> {
        if let Some((_, id)) = self.constants.borrow().iter().find(|(t, _)| *t == term) {
            return Ok(*id);
        }
        let text = term.to_string();
        let rd = self.view.rd;
        let local = match rd.catalog.lookup(&text).map(|p| p.section(self.ordinal)) {
            Some(Match::Local(id)) => {
                ensure!(
                    (id as usize) < self.dict.n,
                    "catalog predicate ID outside dictionary"
                );
                rd.record(|m| m.predicate_id_hits += 1);
                Some(id)
            }
            // An absent predicate can still occur as a subject or object.
            _ => self.view.lookup(&self.dict, text.as_bytes())?,
        };
        let mut constants = self.constants.borrow_mut();
        let slot = local.map_or(self.dict.n + constants.len(), |n| n as usize);
        let id = Id::try_from(u32::try_from(slot + 1)?)?;
        constants.push((term, id));
        Ok(id)
    }

    fn decode(&self, id: Id) -> Result<Term> {
        let offset = (id.get() - 1) as usize;
        let d = &self.dict;
        if offset >= d.n {
            let constants = self.constants.borrow();
            let (term, saved) = constants.get(offset - d.n).context("unknown constant")?;
            ensure!(*saved == id);
            return Ok(term.clone());
        }
        let data = self.view.dictionary_block(d, offset)?;
        let page = d.block(offset / TERMS, offset % TERMS / d.frame_terms, &data)?;
        let word = page.word(offset % d.frame_terms)?;
        self.view
            .rd
            .record(|m| m.prefix_lookups += d.lookups.replace(0));
        Ok(std::str::from_utf8(&word)?.parse()?)
    }

    async fn scan(
        &self,
        bound: [Option<Id>; 3],
        graph_name: Option<Id>,
        co: &Co<Item>,
    ) -> Result<()> {
        let view = &self.view;
        let rd = view.rd;
        rd.check_cancelled()?;
        let ids = bound.map(|x| x.map(|id| id.get() - 1));
        if ids.iter().flatten().any(|&n| n as usize >= self.dict.n) {
            return Ok(());
        }
        let range = IndexRange::new(ids);
        let deleted = rd.deleted.get(view.i, view.s.start);
        for page in range.pages(view, &self.dict, None)? {
            let (bytes, _) = page?;
            // Coalesce neighboring pages for projection on both disk and S3.
            range.gather_words(view, &self.dict, &bytes, ids[1], None)?;
            for row in range.rows(&bytes) {
                if deleted.is_some_and(|mask| mask.contains(&row)) {
                    continue;
                }
                // pages() checked every ID against the dictionary length.
                let [subject, predicate, object] = row.map(|n| Id::new(n + 1).unwrap());
                rd.record(|m| m.yielded += 1);
                co.yield_(Ok(InternalQuad {
                    subject,
                    predicate,
                    object,
                    graph_name,
                }))
                .await;
            }
        }
        Ok(())
    }
}

impl<'a> QueryableDataset<'a> for Bindings<'a> {
    const PACKED_HASH_JOIN: bool = true;
    fn join_probe_limit(&self, hash: bool) -> Option<usize> {
        let mut queue = self.thresholds.borrow_mut();
        let (expected, limit) = queue.pop_front()?;
        if hash != expected {
            queue.clear();
            return None;
        }
        Some(limit)
    }
    fn record_join_choice(&self, planned_hash: bool, hash: bool) {
        if !self.reader().diagnostics {
            return;
        }
        let m = &mut self.reader().stats.borrow_mut().planning;
        m.join_checks += 1;
        m.hash_to_probe += u32::from(planned_hash && !hash);
        m.probe_to_hash += u32::from(!planned_hash && hash);
    }
    type InternalTerm = Id;
    type Error = io::Error;

    fn internalize_term(&self, term: Term) -> io::Result<Id> {
        match &*self.data {
            Dictionary::One(data) => data.encode(term),
            Dictionary::Many(data) => data.encode(term),
        }
        .map_err(io::Error::other)
    }

    fn externalize_term(&self, id: Id) -> io::Result<Term> {
        match &*self.data {
            Dictionary::One(data) => data.decode(id),
            Dictionary::Many(data) => data.decode(id),
        }
        .map_err(io::Error::other)
    }

    fn internal_quads_for_pattern(
        &self,
        s: Option<&Id>,
        p: Option<&Id>,
        o: Option<&Id>,
        g: Option<Option<&Id>>,
    ) -> impl Iterator<Item = Item> + use<'a> {
        let data = self.data.clone();
        let ids = [s.copied(), p.copied(), o.copied()];
        let graph = self.graph;
        let matches = g.map_or(graph.is_some(), |name| name.copied() == graph);
        let rd = match &*data {
            Dictionary::One(data) => data.view.rd,
            Dictionary::Many(data) => data.rd,
        };
        rd.record(|m| m.calls += 1);
        Gen::new(move |co| async move {
            if !matches {
                return;
            }
            let result = match &*data {
                Dictionary::One(data) => data.scan(ids, graph, &co).await,
                Dictionary::Many(data) => data.scan(ids, graph, &co).await,
            };
            if let Err(e) = result {
                co.yield_(Err(io::Error::other(e))).await
            }
        })
        .into_iter()
        .fuse()
    }
}
