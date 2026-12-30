//! Admit writes before parsing their body. Every acquisition takes permits in
//! the same order. A client waiting for byte credits cannot hold a read slot.
use super::{Error, Server, header_value, slot};
use axum::http::{Method, StatusCode, request::Parts};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::Relaxed},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const KIB: usize = 1024;
pub(super) struct Admission {
    writes: Option<Arc<Semaphore>>,
    waiting: Option<Arc<Semaphore>>,
    bytes: Option<Arc<Semaphore>>,
    max_waiting: usize,
    budget: usize,
    pub peak_bytes: AtomicUsize,
    pub peak_waiting: AtomicUsize,
}

pub(super) struct Permit {
    pub slot: OwnedSemaphorePermit,
    _write: Option<OwnedSemaphorePermit>,
    // A cancelled streaming upload can still have a blocking parser.
    pub bytes: Option<Arc<OwnedSemaphorePermit>>,
}

impl Admission {
    pub fn new(
        cap: usize,
        reserve: Option<usize>,
        queue: usize,
        mib: usize,
    ) -> anyhow::Result<Self> {
        // Never reserve the last slot on a small server. Explicit settings
        // still fail fast if no writer could make progress.
        let reserve = reserve.unwrap_or_else(|| (cap / 4).clamp(1, 4).min(cap.saturating_sub(1)));
        anyhow::ensure!(
            reserve < cap,
            "read reserve must leave at least one write slot"
        );
        anyhow::ensure!(queue <= Semaphore::MAX_PERMITS, "write queue too large");
        let budget = mib
            .checked_mul(1 << 20)
            .ok_or_else(|| anyhow::anyhow!("write budget too large"))?;
        anyhow::ensure!(
            budget / KIB <= Semaphore::MAX_PERMITS.min(u32::MAX as usize),
            "write budget too large"
        );
        let pool = |n| (n != 0).then(|| Arc::new(Semaphore::new(n)));
        Ok(Self {
            writes: pool(if reserve == 0 { 0 } else { cap - reserve }),
            waiting: pool(queue),
            bytes: pool(budget / KIB),
            budget,
            max_waiting: queue,
            peak_bytes: AtomicUsize::new(0),
            peak_waiting: AtomicUsize::new(0),
        })
    }
    pub fn close(&self) {
        for gate in [&self.writes, &self.bytes, &self.waiting]
            .into_iter()
            .flatten()
        {
            gate.close();
        }
    }
    pub fn queued(&self) -> usize {
        self.waiting
            .as_ref()
            .map_or(0, |q| self.max_waiting - q.available_permits())
    }
    pub fn held(&self) -> usize {
        self.bytes
            .as_ref()
            .map_or(0, |b| self.budget - b.available_permits() * KIB)
    }

    pub async fn request(&self, s: &Server, parts: &Parts) -> Result<(Permit, usize), Error> {
        // Form bodies on the shared endpoint may contain either operation.
        // Use write admission until their operation is known.
        let query = parts.method == Method::GET
            || parts.uri.path() == "/query"
            || header_value(&parts.headers, "content-type")?
                .and_then(|h| h.split(';').next())
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/sparql-query"));
        if query {
            return Ok((
                Permit {
                    slot: slot(s)?,
                    _write: None,
                    bytes: None,
                },
                s.limit,
            ));
        }
        let limit = s.limit;
        let length = header_value(&parts.headers, "content-length")?
            .map(|n| {
                n.parse::<usize>()
                    .map_err(|_| Error::bad("invalid content length"))
            })
            .transpose()?;
        if length.is_some_and(|n| n > limit) {
            return Err(Error(StatusCode::PAYLOAD_TOO_LARGE, "request too large"));
        }
        // Admission controls concurrency. Only max-request-bytes caps a body.
        // Large and unbounded streams take the full budget in one acquisition
        // so they cannot deadlock waiting to grow a partial reservation.
        let size = length.unwrap_or(limit).min(self.budget).div_ceil(KIB) as u32;
        Ok((self.write(s, size).await?, limit))
    }

    pub async fn write(&self, s: &Server, units: u32) -> Result<Permit, Error> {
        let reject = || {
            s.metrics.rejected.fetch_add(1, Relaxed);
            Error(StatusCode::SERVICE_UNAVAILABLE, "write capacity exhausted")
        };
        // Only hold a waiting credit when the first acquisition fails.
        let mut waiting = None;
        let mut permits = [None, None, None];
        for ((gate, n), dst) in [
            (self.bytes.as_ref(), units),
            (self.writes.as_ref(), 1),
            (Some(&s.slots), 1),
        ]
        .into_iter()
        .zip(&mut permits)
        {
            let Some(gate) = gate.filter(|_| n != 0) else {
                continue;
            };
            let permit = match gate.clone().try_acquire_many_owned(n) {
                Ok(p) => p,
                Err(_) => {
                    if waiting.is_none() {
                        let q = self.waiting.as_ref().ok_or_else(reject)?;
                        waiting = Some(q.clone().try_acquire_owned().map_err(|_| reject())?);
                        self.peak_waiting.fetch_max(self.queued(), Relaxed);
                    }
                    gate.clone()
                        .acquire_many_owned(n)
                        .await
                        .map_err(|_| reject())?
                }
            };
            *dst = Some(permit);
            if self.bytes.as_ref().is_some_and(|b| Arc::ptr_eq(gate, b)) {
                self.peak_bytes.fetch_max(self.held(), Relaxed);
            }
        }
        let [bytes, write, slot] = permits;
        Ok(Permit {
            slot: slot.unwrap(),
            _write: write,
            bytes: bytes.map(Arc::new),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Admission;

    #[test]
    fn automatic_reserve_leaves_capacity_for_writes() {
        for (capacity, writable) in [(1, 1), (2, 1), (3, 2), (8, 6), (16, 12), (64, 60)] {
            let a = Admission::new(capacity, None, 0, 0).unwrap();
            assert_eq!(
                a.writes.map_or(capacity, |p| p.available_permits()),
                writable
            );
        }
        assert!(Admission::new(1, Some(1), 0, 0).is_err());
        assert!(Admission::new(16, Some(0), 0, 0).unwrap().writes.is_none());
    }
}
