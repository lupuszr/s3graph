//! A build table for small, dictionary-backed bindings. No per-key Vec or
//! per-row allocation survives insertion. Row widths may vary.
use super::{InternalTuple, InternalTuplesIterator, tuple_key};
use rustc_hash::FxHashMap;
use std::hash::Hash;
use std::iter::{empty, from_fn};

struct Link {
    start: usize,
    previous: usize,
}

pub(super) fn join<'a, T: Clone + Eq + Hash + 'a>(
    keys: Vec<usize>,
    build: InternalTuplesIterator<'a, T>,
    probe: impl FnOnce() -> InternalTuplesIterator<'a, T>,
) -> InternalTuplesIterator<'a, T> {
    let mut errors = Vec::new();
    let mut heads = FxHashMap::default();
    let mut links = Vec::new();
    let mut cells = Vec::new();
    for result in build {
        match result {
            Err(e) => errors.push(e),
            Ok(row) => {
                // One-based chain pointers reserve zero for end of chain.
                let previous = heads.insert(tuple_key(&keys, &row), links.len() + 1);
                links.push(Link {
                    start: cells.len(),
                    previous: previous.unwrap_or(0),
                });
                cells.extend(row.inner);
            }
        }
    }
    if links.is_empty() && errors.is_empty() {
        return Box::new(empty());
    }
    let mut probe = probe().peekable();
    if probe.peek().is_none() {
        return Box::new(empty());
    }
    // Match the ordinary hash join's reverse insertion order, including
    // errors. Keep only one probe row live even for large duplicate groups.
    let mut current = None;
    let mut next = 0usize;
    Box::new(from_fn(move || {
        if let Some(error) = errors.pop() {
            return Some(Err(error));
        }
        loop {
            if let Some(row) = &current {
                while next != 0 {
                    let link = &links[next - 1];
                    let end = links.get(next).map_or(cells.len(), |l| l.start);
                    next = link.previous;
                    // A hash match alone is never an equality proof.
                    if let Some(joined) = InternalTuple::combine_slice(row, &cells[link.start..end])
                    {
                        return Some(Ok(joined));
                    }
                }
            }
            let row = match probe.next()? {
                Ok(row) => row,
                Err(error) => return Some(Err(error)),
            };
            next = heads.get(&tuple_key(&keys, &row)).copied().unwrap_or(0);
            current = Some(row);
        }
    }))
}

/// Buffer at most 1,025 compact tuples. A new hash build is only admitted
/// when its entire input fits. Existing hash plans only need limit+1 rows.
/// Fuse the source before sampling: generator-backed scans cannot resume
/// after EOF. Every sampled tuple is moved back into the chosen iterator.
pub(super) fn choose<'a, D: super::QueryableDataset<'a>>(
    data: &D,
    planned_hash: bool,
    limit: usize,
    keys: &[usize],
    from: InternalTuple<D::InternalTerm>,
    left: &super::InternalTupleEvaluator<'a, D::InternalTerm>,
    right: &super::InternalTupleEvaluator<'a, D::InternalTerm>,
) -> InternalTuplesIterator<'a, D::InternalTerm> {
    const CAP: usize = 1024;
    if planned_hash && limit == 0 {
        data.record_join_choice(true, true);
        return join(keys.to_vec(), left(from.clone()), || right(from));
    }
    let mut input = left(from.clone()).fuse();
    let sample = if planned_hash { limit.min(CAP) } else { CAP };
    let prefix: Vec<_> = if !planned_hash && limit >= CAP {
        Vec::new()
    } else {
        input.by_ref().take(sample + 1).collect()
    };
    let hash = if prefix.is_empty() || prefix.iter().any(Result::is_err) {
        planned_hash
    } else {
        prefix.len() > limit && (planned_hash || prefix.len() <= CAP)
    };
    data.record_join_choice(planned_hash, hash);
    let rows = prefix.into_iter().chain(input);
    if hash {
        join(keys.to_vec(), Box::new(rows), || right(from))
    } else {
        let right = std::rc::Rc::clone(right);
        Box::new(rows.flat_map(move |row| match row {
            Ok(row) => right(row),
            Err(e) => Box::new(std::iter::once(Err(e))),
        }))
    }
}
