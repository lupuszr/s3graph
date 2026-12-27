//! Bound speculative graph navigation independently of answer verification.
//! The outer cursor's cumulative time, byte and HTTP limits remain in force.
use super::*;
use crate::reader::Reader;

#[derive(Clone, Copy)]
pub(crate) struct ProbeGate {
    end: u64,
    stopped: bool,
}
impl ProbeGate {
    pub(crate) fn remaining(self, reads: u64) -> u64 {
        self.end.saturating_sub(reads)
    }

    pub(crate) fn check(mut self, rd: &Reader, reads: u64) -> Result<()> {
        if reads >= self.end {
            self.stopped = true;
            rd.probe_gate.set(Some(self));
            return Err(Stop::Requests.into());
        }
        Ok(())
    }
}
struct Restore<'a>(&'a Reader);
impl Drop for Restore<'_> {
    fn drop(&mut self) {
        self.0.probe_gate.set(None)
    }
}

/// Stop only on our own allowance. Storage failures, cancellation and the
/// reader's global limits must still propagate through the evaluator.
pub(crate) fn explore(rd: &Reader, allowance: u64, f: impl FnOnce() -> Result<()>) -> Result<bool> {
    ensure!(rd.probe_gate.get().is_none(), "recursive probe guard");
    let end = rd.traversal_io()[0].saturating_add(allowance);
    rd.probe_gate.set(Some(ProbeGate {
        end,
        stopped: false,
    }));
    let _restore = Restore(rd);
    let result = f();
    if rd.probe_gate.get().is_some_and(|g| g.stopped) {
        return Ok(true);
    }
    result?;
    Ok(false)
}

/// Estimate fan-out without I/O. An already directed probe can be much
/// cheaper than a reverse traversal from a popular resource.
pub(crate) fn fanout(rd: &Reader, focus: &Term, inverse: bool) -> usize {
    let mut pat = [None, None, None];
    pat[if inverse { 2 } else { 0 }] = Some(focus.to_string());
    if let Some(routes) = rd
        .entity_index
        .as_ref()
        .and_then(|idx| idx.candidates(&pat))
    {
        return routes.len();
    }
    rd.interleaved
        .as_ref()
        .and_then(|bank| bank.candidates(&pat))
        .map_or(rd.catalog.segment_count(), |v| v.len())
}

// A page that failed halfway through a fetch must never be reviewed as
// complete. Verification and other cursors do not inherit this gate.
pub(crate) fn bounded<T>(rd: &Reader, reads: u64, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let mut value = None;
    let exhausted = explore(rd, reads, || {
        value = Some(f()?);
        Ok(())
    })?;
    ensure!(!exhausted, Stop::Exploration);
    value.context("missing page after successful read")
}
