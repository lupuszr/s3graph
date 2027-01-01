//! A live coordinator rotates its fence while staging immutable objects.
//! A contender may release only an unchanged, explicitly renewable fence.
//! Destructive maintenance and legacy fences always require manual recovery.
use super::*;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

const PULSE: Duration = Duration::from_secs(1);
const STALE: Duration = Duration::from_secs(3);

impl Gate {
    pub(super) fn unlocked(self) -> Self {
        Self {
            lock: [0; 16],
            renewable: false,
            ..self
        }
    }

    pub(super) fn read(db: &Backend) -> Result<(Self, String)> {
        let observed = Self::read_raw(db)?;
        if !observed.0.renewable {
            return Ok(observed);
        }
        // Use the observer's monotonic clock. No wall-clock agreement,
        // additional objects or extra GETs on an open gate are needed.
        let start = Instant::now();
        let mut delay = Duration::from_millis(20);
        loop {
            std::thread::sleep(delay.min(STALE.saturating_sub(start.elapsed())));
            let current = Self::read_raw(db)?;
            if current != observed {
                return Ok(current);
            }
            if start.elapsed() >= STALE {
                // A concurrent renewal or publication wins via If-Match.
                db.put_head(observed.0.unlocked().bytes(), Some(&observed.1))?;
                return Self::read_raw(db);
            }
            delay = (delay * 2).min(Duration::from_millis(250));
        }
    }

    fn acquire(self, db: &Backend, tag: &str) -> Result<String> {
        let outcome = db.put_head(self.bytes(), Some(tag))?;
        ensure!(outcome.written, Conflict);
        if let Some(tag) = outcome.head_tag {
            return Ok(tag);
        }
        let (actual, tag) = Self::read_raw(db)?;
        ensure!(actual == self, Conflict);
        Ok(tag)
    }
}

impl GraphDatabase {
    pub(super) fn offline_barrier<T>(
        &self,
        stage: impl FnOnce(Cut) -> Result<(T, Option<u64>)>,
    ) -> Result<T> {
        self.fenced(false, stage)
    }

    pub(super) fn barrier<T>(
        &self,
        stage: impl FnOnce(Cut) -> Result<(T, Option<u64>)>,
    ) -> Result<T> {
        self.fenced(true, stage)
    }

    fn fenced<T>(
        &self,
        renewable: bool,
        stage: impl FnOnce(Cut) -> Result<(T, Option<u64>)>,
    ) -> Result<T> {
        let (gate, tag) = Gate::read(&self.db)?;
        ensure!(gate.mode == self.mode);
        ensure!(gate.active(), Conflict);
        let locked = Gate {
            lock: rand::random(),
            renewable,
            ..gate
        };
        let tag = locked.acquire(&self.db, &tag)?;
        let prepare = || self.frozen_cut(gate).and_then(stage);
        let (staged, tag) = if renewable {
            // Join the renewer *before* the final CAS. A paused owner may
            // keep staging private data but can never publish on a lost tag.
            std::thread::scope(|scope| -> Result<_> {
                let (stop, wait) = mpsc::channel::<()>();
                let renew =
                    std::thread::Builder::new().spawn_scoped(scope, move || -> Result<_> {
                        let mut tag = tag;
                        while let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(PULSE) {
                            let next = Gate {
                                lock: rand::random(),
                                ..locked
                            };
                            tag = next.acquire(&self.db, &tag)?;
                        }
                        Ok(tag)
                    })?;
                let result = prepare();
                drop(stop);
                Ok((
                    result,
                    renew
                        .join()
                        .map_err(|_| anyhow::anyhow!("gate renewal failed"))??,
                ))
            })?
        } else {
            (prepare(), tag)
        };
        let next = match &staged {
            Ok((_, Some(base))) => Gate::new(*base, gate.mode),
            _ => gate,
        };
        // A lost final response is resolved only by replaying the request ID.
        ensure!(
            self.db.put_head(next.bytes(), Some(&tag))?.written,
            Conflict
        );
        *self.gate.lock().unwrap() = next;
        staged.map(|(c, _)| c)
    }
}
