//! Optional, bounded lookahead for a single-quad dependent join. Keep a
//! continuation for the probe plan. No sampled input is evaluated twice.
use super::*;
use std::iter::from_fn;

fn charge<'a, D: QueryableDataset<'a>>(data: &D, row: &InternalTuple<D::InternalTerm>) -> usize {
    192 + row.capacity() * size_of::<Option<D::InternalTerm>>()
        + row
            .inner
            .iter()
            .flatten()
            .map(|v| data.payload_bytes(v))
            .sum::<usize>()
}

pub(super) fn choose<'a, D: QueryableDataset<'a>>(
    data: Rc<D>,
    input: InternalTuplesIterator<'a, D::InternalTerm>,
    right: InternalTupleEvaluator<'a, D::InternalTerm>,
    from: InternalTuple<D::InternalTerm>,
    role: usize,
    key: usize,
    batch: bool,
    threshold: Option<usize>,
    anchored: Option<&GraphPattern>,
) -> InternalTuplesIterator<'a, D::InternalTerm> {
    let mut input = input.fuse();
    let mut sample = Vec::new();
    if let Some(limit) = threshold {
        let mut bytes = 0;
        let mut hash = loop {
            let Some(row) = input.next() else {
                break sample.len() > limit;
            };
            let candidate = if let Ok(r) = &row {
                bytes += charge(data.as_ref(), r);
                r.contains(key) && bytes <= 4 << 20 && sample.len() < 8192
            } else {
                false
            };
            sample.push(row);
            if !candidate {
                break false;
            }
        };
        if hash && let Some(pattern) = anchored {
            use crate::spareval::BoundJoin;
            // The lookahead only authorizes this branch after the entire left
            // relation was consumed with a bound key on every input row.
            let keys: Vec<_> = sample
                .iter()
                .filter_map(|v| v.as_ref().ok()?.get(key))
                .collect();
            match data.bound_join(pattern, role, &keys) {
                Ok(BoundJoin::Filter(keep)) if keep.len() == sample.len() => {
                    data.record_join_choice(false, false);
                    return Box::new(
                        sample
                            .into_iter()
                            .zip(keep)
                            .filter_map(|(row, yes)| yes.then_some(row)),
                    );
                }
                Ok(BoundJoin::Probe | BoundJoin::Filter(_)) => hash = false,
                Ok(BoundJoin::Hash) => (),
                Err(e) => return Box::new(once(Err(QueryEvaluationError::Dataset(Box::new(e))))),
            }
        }
        data.record_join_choice(false, hash);
        if hash {
            return packed::join(vec![key], Box::new(sample.into_iter()), || right(from));
        }
    }
    let mut input = sample.into_iter().chain(input);
    if !batch {
        return Box::new(input.flat_map(move |t| match t {
            Ok(t) => right(t),
            Err(e) => Box::new(std::iter::once(Err(e))),
        }));
    }
    let mut block = Vec::new().into_iter();
    let mut current: InternalTuplesIterator<'a, D::InternalTerm> = Box::new(empty());
    let mut done = false;
    Box::new(from_fn(move || {
        loop {
            if let Some(item) = current.next() {
                return Some(item);
            }
            if let Some(row) = block.next() {
                current = right(row);
                continue;
            }
            if done {
                return None;
            }
            let mut batch = Vec::with_capacity(16);
            let mut bytes = 0;
            while batch.len() < 16 && bytes < 256 << 10 {
                match input.next() {
                    Some(Ok(row)) => {
                        bytes += charge(data.as_ref(), &row);
                        batch.push(row);
                    }
                    Some(Err(e)) => {
                        done = true;
                        return Some(Err(e));
                    }
                    None => {
                        done = true;
                        break;
                    }
                }
            }
            if batch.is_empty() {
                return None;
            }
            let keys: Vec<_> = batch.iter().filter_map(|r| r.get(key)).collect();
            if let Err(e) = data.prefetch_join_keys(role, &keys) {
                done = true;
                return Some(Err(QueryEvaluationError::Dataset(Box::new(e))));
            }
            block = batch.into_iter();
        }
    }))
}

/// REDUCED permits duplicates. Once the allowance fills, only reject tuples
/// already present in the set. The final DISTINCT is still authoritative.
pub(super) fn reduce<'a, D: QueryableDataset<'a>>(
    data: Rc<D>,
    input: InternalTuplesIterator<'a, D::InternalTerm>,
) -> InternalTuplesIterator<'a, D::InternalTerm> {
    let mut left = data.memo_bytes() / 2;
    let mut seen = std::collections::HashSet::new();
    Box::new(input.filter(move |item| {
        let Ok(row) = item else { return true };
        if seen.contains(row) {
            return false;
        }
        let bytes = charge(data.as_ref(), row);
        if bytes <= left {
            left -= bytes;
            seen.insert(row.clone());
        }
        true
    }))
}
