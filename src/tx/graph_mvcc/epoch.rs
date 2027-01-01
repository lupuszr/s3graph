//! A single renewable low-water mark per open graph store. Readers hold a
//! local ticket through the last lazy range read. Only the worker updates
//! the remote registration, never the request thread.
use super::super::{
    RegistrationExpired,
    backend::{PIN, unique},
};
use super::*;
use bytes::Bytes;
use std::{
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

pub(in crate::tx) const PREFIX: &str = "tx-gl-";
const MAGIC: &[u8; 8] = b"R226LOW1";
const PULSE: Duration = Duration::from_secs(2);
const VALID: Duration = Duration::from_secs(12);
const REVOKE_AFTER: Duration = Duration::from_secs(15);
const WAIT: Duration = Duration::from_secs(30);

// Measure from the start of the confirmed PUT. Stop locally before
// another host can revoke the same validator. Instant may pause across
// machine sleep, so also reject a wall-clock gap or a backwards jump.
pub(in crate::tx) struct Clock {
    start: Instant,
    wall: SystemTime,
    stopped: bool,
}
impl Clock {
    fn now() -> Self {
        Self {
            start: Instant::now(),
            wall: SystemTime::now(),
            stopped: false,
        }
    }
    fn check(&mut self) -> Result<(), RegistrationExpired> {
        self.stopped |=
            self.start.elapsed() >= VALID || !self.wall.elapsed().is_ok_and(|t| t < VALID);
        if self.stopped {
            Err(RegistrationExpired)
        } else {
            Ok(())
        }
    }
    #[cfg(test)]
    pub(super) fn simulate_suspend(&mut self) {
        self.wall -= VALID;
    }
}
impl Backend {
    pub(in crate::tx) fn check_epoch(&self) -> Result<(), RegistrationExpired> {
        if let Some(clock) = self.lease_clock.get() {
            clock.lock().unwrap().check()?;
        }
        Ok(())
    }
}

fn encode(name: &str, epoch: u64) -> Bytes {
    let mut b = MAGIC.to_vec();
    b.extend(epoch.to_le_bytes());
    // The validator must change on every pulse, even if the oldest read
    // has not finished. Zero is reserved for a revoked registration.
    b.extend(rand::random::<[u8; 16]>());
    storage::seal(name, b)
}

fn decode(name: &str, raw: Bytes) -> Result<u64> {
    let b = storage::open(name, raw, MAGIC)?;
    ensure!(b.len() == 24, "invalid graph lease");
    Ok(u64::from_le_bytes(b[..8].try_into()?))
}

#[derive(Default)]
struct Activity {
    generation: u64,
    counts: BTreeMap<u64, usize>,
}
impl Activity {
    fn oldest(&self) -> u64 {
        self.counts
            .first_key_value()
            .map_or(self.generation, |(&n, _)| n)
    }
}

pub(super) struct Session {
    active: Arc<Mutex<Activity>>,
    wake: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

pub(in crate::tx) struct Ticket {
    session: Arc<Session>,
    generation: u64,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut active = self.session.active.lock().unwrap();
        let n = active.counts.get_mut(&self.generation).unwrap();
        *n -= 1;
        if *n == 0 {
            active.counts.remove(&self.generation);
            if self.generation < active.generation {
                self.session.pulse();
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.wake.take();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

impl Session {
    fn pulse(&self) {
        let _ = self.wake.as_ref().unwrap().try_send(());
    }
    fn enter(self: &Arc<Self>) -> Ticket {
        let mut active = self.active.lock().unwrap();
        let generation = active.generation;
        *active.counts.entry(generation).or_default() += 1;
        Ticket {
            session: self.clone(),
            generation,
        }
    }
    pub(super) fn register(db: &Arc<Backend>, generation: u64) -> Result<Arc<Self>> {
        let name = unique(PREFIX);
        let mut clock = Clock::now();
        let body = encode(&name, generation);
        ensure!(db.put(&name, body.clone(), None)?, Conflict);
        let (stored, mut tag) = db.read_physical(&name, 64)?.context(RegistrationExpired)?;
        ensure!(stored == body, RegistrationExpired);
        clock.check()?;
        db.lease_clock
            .set(Mutex::new(clock))
            .map_err(|_| anyhow::anyhow!("already registered"))?;
        let active = Arc::new(Mutex::new(Activity {
            generation,
            ..Default::default()
        }));
        let (wake, rx) = mpsc::sync_channel(1);
        let state = active.clone();
        let db = db.clone();
        let worker = std::thread::Builder::new()
            .name("s3graph-lease".into())
            .spawn(move || {
                loop {
                    if let Err(RecvTimeoutError::Disconnected) = rx.recv_timeout(PULSE) {
                        // Only the last local owner can remove this unique key.
                        let _ = db.remove(&name);
                        return;
                    }
                    if db.check_epoch().is_err() {
                        return;
                    }
                    let result = (|| -> Result<()> {
                        let gate = Gate::read_raw(&db)?.0;
                        let oldest = {
                            let mut a = state.lock().unwrap();
                            ensure!(gate.generation >= a.generation, Conflict);
                            a.generation = gate.generation;
                            a.oldest()
                        };
                        let mut next_clock = Clock::now();
                        let body = encode(&name, oldest);
                        let outcome = db.put_registration(&name, body.clone(), &tag)?;
                        if let Some(next) = outcome.head_tag {
                            tag = next;
                        } else {
                            // Resolve ambiguous acknowledgements. A new validator
                            // on our private key can only be our pulse or revocation.
                            let (stored, next) =
                                db.read_physical(&name, 64)?.context(RegistrationExpired)?;
                            ensure!(decode(&name, stored.clone())? != 0, RegistrationExpired);
                            tag = next;
                            ensure!(stored == body, Conflict);
                        }
                        let mut clock = db.lease_clock.get().unwrap().lock().unwrap();
                        clock.check()?;
                        next_clock.check()?;
                        *clock = next_clock;
                        Ok(())
                    })();
                    if result.is_err() && db.check_epoch().is_err() {
                        return;
                    }
                }
            })?;
        Ok(Arc::new(Self {
            active,
            wake: Some(wake),
            thread: Some(worker),
        }))
    }
}

impl GraphDatabase {
    /// One-time format upgrade. Stop every other client first, including
    /// programs with pre-upgrade handles that do not register live reads.
    pub fn enable_online_gc(mut self) -> Result<Self> {
        if self.session.is_some() {
            return Ok(self);
        }
        ensure!(
            self.independent_deletes() && !self.db.optimistic_write,
            "unsupported reclamation layout"
        );
        let _guard = self.db.exclusive()?;
        ensure!(self.db.list(PIN)?.is_empty(), "active pin");
        let (mut gate, tag) = Gate::read_raw(&self.db)?;
        ensure!(
            gate.active() && gate.generation == 0 && gate.mode == self.mode,
            Conflict
        );
        gate.generation = 1;
        ensure!(
            self.db.put_head(gate.bytes(), Some(&tag))?.written,
            Conflict
        );
        self.session = Some(Session::register(&self.db, 1)?);
        *self.gate.lock().unwrap() = gate;
        Ok(self)
    }

    pub fn online_gc_enabled(&self) -> bool {
        self.session.is_some()
    }

    pub(super) fn ticket(&self) -> Result<Option<Ticket>, RegistrationExpired> {
        self.db.check_epoch()?;
        Ok(self.session.as_ref().map(Session::enter))
    }

    pub(super) fn writer_gate(&self) -> Result<Gate> {
        let gate = *self.gate.lock().unwrap();
        if let Some(s) = &self.session
            && gate.generation < s.active.lock().unwrap().generation
        {
            return self.refresh();
        }
        Ok(gate)
    }

    // New registrations appear before their second HEAD read. Anyone who
    // could have seen the previous cut is therefore in this post-rotation
    // inventory. Wait only for those clients, not for a globally idle store.
    pub(super) fn drain(&self, generation: u64) -> Result<()> {
        self.session.as_ref().context("online GC disabled")?.pulse();
        let start = Instant::now();
        let mut pins = self.db.list(PIN)?;
        let mut waiting = self.db.observed_keys(PREFIX)?;
        let mut seen = BTreeMap::new();
        let mut delay = Duration::from_millis(10);
        loop {
            if !pins.is_empty() {
                let current = self.db.list(PIN)?;
                pins.retain(|p| current.contains(p));
            }
            let mut busy = Vec::new();
            for name in waiting {
                let Some((raw, tag)) = self.db.read_physical(&name, 64)? else {
                    continue;
                };
                let low = decode(&name, raw)?;
                if low >= generation {
                    continue;
                }
                if low == 0 {
                    self.db.remove(&name)?;
                    continue;
                }
                let entry = seen
                    .entry(name.clone())
                    .or_insert_with(|| (tag.clone(), Instant::now()));
                if entry.0 != tag {
                    *entry = (tag.clone(), Instant::now());
                }
                if entry.1.elapsed() >= REVOKE_AFTER
                    && self
                        .db
                        .put_registration(&name, encode(&name, 0), &tag)?
                        .written
                {
                    self.db.remove(&name)?;
                    continue;
                }
                busy.push(name);
            }
            if busy.is_empty() && pins.is_empty() {
                return Ok(());
            }
            ensure!(
                start.elapsed() < WAIT,
                "old graph operations still active, sweep deferred"
            );
            waiting = busy;
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(250));
        }
    }
}
