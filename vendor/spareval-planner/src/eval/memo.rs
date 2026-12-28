//! Query-scoped memo join for repeated bound probes. Store the free column
//! only. Incomplete reads, errors and oversized fan-outs are never admitted.
use super::*;
use std::cell::RefCell;
use std::collections::HashMap;

type Stream<'a, T> = Box<dyn Iterator<Item = Result<InternalQuad<T>, QueryEvaluationError>> + 'a>;
type Key<T> = (Option<T>, T, Option<T>);
struct Entry<T> {
    key: Key<T>,
    values: Vec<T>,
}
pub(super) struct Memo<T> {
    // A fingerprint is a hint for admission, never an identity.
    seen: Vec<u64>,
    slots: HashMap<u64, Rc<Entry<T>>>,
    remaining: usize,
}
impl<T> Memo<T> {
    pub(super) fn new(bytes: usize) -> Option<Rc<RefCell<Self>>> {
        if bytes < 65536 {
            return None;
        }
        Some(Rc::new(RefCell::new(Self {
            seen: vec![0; 4096],
            slots: HashMap::new(),
            remaining: bytes - 32768,
        })))
    }
}

impl<'a, D: QueryableDataset<'a>> EvalDataset<'a, D> {
    pub(super) fn repeated_probe(
        &self,
        s: Option<&D::InternalTerm>,
        p: &D::InternalTerm,
        o: Option<&D::InternalTerm>,
    ) -> Option<Stream<'a, D::InternalTerm>> {
        let cache = self.memo.as_ref()?;
        let mut hash = rustc_hash::FxHasher::default();
        (s, p, o).hash(&mut hash);
        let hash = hash.finish();
        let mut state = cache.borrow_mut();
        if let Some(found) = state.slots.get(&hash) {
            if (found.key.0.as_ref(), &found.key.1, found.key.2.as_ref()) != (s, p, o) {
                return None;
            }
            let found = Rc::clone(found);
            let cancel = self.cancellation_token.clone();
            self.dataset.record_memo_hit();
            if let Err(e) = cancel.ensure_alive() {
                return Some(Box::new(once(Err(e))));
            }
            return Some(Box::new((0..found.values.len()).map(move |i| {
                cancel.ensure_alive()?;
                let (s, p, o) = &found.key;
                Ok(InternalQuad {
                    subject: s.as_ref().unwrap_or(&found.values[i]).clone(),
                    predicate: p.clone(),
                    object: o.as_ref().unwrap_or(&found.values[i]).clone(),
                    graph_name: None,
                })
            })));
        }
        // Defer copies until an endpoint pattern has actually been repeated.
        let idx = hash as usize & (state.seen.len() - 1);
        if state.remaining < 256 || std::mem::replace(&mut state.seen[idx], hash) != hash {
            return None;
        }
        let key_size = 128
            + size_of::<Entry<D::InternalTerm>>()
            + [s, Some(p), o]
                .into_iter()
                .flatten()
                .map(|v| self.dataset.payload_bytes(v))
                .sum::<usize>();
        let limit = state.remaining.min(32 << 10);
        if key_size > limit {
            return None;
        }
        drop(state);
        let mut input = self
            .underlying_internal_quads_for_pattern(s, Some(p), o, Some(None))
            .fuse();
        let mut entry = Some(Entry {
            key: (s.cloned(), p.clone(), o.cloned()),
            values: Vec::new(),
        });
        let mut size = key_size;
        let cache = Rc::clone(cache);
        let data = Rc::clone(&self.dataset);
        Some(Box::new(std::iter::from_fn(move || {
            let next = input.next();
            if let Some(e) = &mut entry {
                match &next {
                    Some(Ok(q)) => {
                        let value = if e.key.0.is_none() {
                            &q.subject
                        } else {
                            &q.object
                        };
                        size += data.payload_bytes(value);
                        let predicted = if e.values.len() == e.values.capacity() {
                            (e.values.capacity() * 2).max(4)
                        } else {
                            e.values.capacity()
                        };
                        if size + predicted * size_of::<D::InternalTerm>() <= limit {
                            e.values.push(value.clone());
                        } else {
                            entry = None;
                        }
                    }
                    Some(Err(_)) => entry = None,
                    None => {
                        let mut state = cache.borrow_mut();
                        let charge = size + e.values.capacity() * size_of::<D::InternalTerm>();
                        if state.remaining >= charge {
                            state.remaining -= charge;
                            state.slots.insert(hash, Rc::new(entry.take().unwrap()));
                        }
                    }
                }
            }
            next
        })))
    }
}
