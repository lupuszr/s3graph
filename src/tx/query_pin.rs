//! Independent pools for immutable reader versions and active writers.
//! A writer registration may carry one speculative base for conditional publication.
use super::{
    Backend, Database, Head, HistoryError, Lease,
    history::{self, Selected, Target},
    tree::Cache,
};
use anyhow::{Result, ensure};
use bytes::Bytes;
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, Weak},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAGIC: &[u8; 8] = b"S3GRPIN1";
const SIZE: usize = 24;

pub(super) fn encode(version: u64) -> Bytes {
    let mut body = Vec::with_capacity(SIZE);
    body.extend(MAGIC);
    body.extend(version.to_le_bytes());
    body.extend((!version).to_le_bytes());
    body.into()
}

fn decode(body: &[u8]) -> Result<u64> {
    ensure!(body != b"active", "active reader or transaction");
    ensure!(
        body.len() == SIZE && body.starts_with(MAGIC),
        "unknown reader pin"
    );
    let v = u64::from_le_bytes(body[8..16].try_into().unwrap());
    ensure!(body[16..] == (!v).to_le_bytes(), "corrupt reader pin");
    Ok(v)
}

// A missing key was released between LIST and GET. Pin names are never
// reused. Unknown formats, active writers and failed reads all stop GC.
pub(super) fn floor(db: &Backend) -> Result<u64> {
    let mut oldest = u64::MAX;
    for name in db.list(super::PIN)? {
        if let Some((body, _)) = db.read(&name, SIZE)? {
            oldest = oldest.min(decode(&body)?);
        }
    }
    Ok(oldest)
}

pub(super) struct View {
    pub version: u64,
    pub time: Option<u64>,
    pub selected: Selected,
    pub lease: Arc<Lease>,
    pub usage: Option<Usage>,
}

impl Database {
    /// Use a dedicated owner for each S3 pin pool. Configure before cloning.
    /// Cold registration I/O only blocks callers of the same version.
    pub fn with_pin_owner(mut self, enabled: bool) -> Result<Self> {
        let backend = crate::tx::Backend::configure(&mut self.0)?;
        if backend.remote() && backend.pin_owner != enabled {
            self.1 = self
                .1
                .as_ref()
                .map(|p| Pool::configured(p.idle, false, enabled))
                .transpose()?;
            self.2 = self
                .2
                .as_ref()
                .map(|p| Pool::configured(p.idle, true, enabled))
                .transpose()?;
            backend.pin_owner = enabled;
        }
        Ok(self)
    }
    /// Reuse S3 pins for prepared queries on this handle and its clones.
    /// The last reader starts the idle timer. Zero disables reuse.
    /// Ordinary snapshots, writers and local reader locks are independent.
    pub fn with_query_pin_idle(mut self, idle: Duration) -> Result<Self> {
        self.1 = if self.0.remote() && !idle.is_zero() {
            Some(Pool::configured(idle, false, self.0.pin_owner)?)
        } else {
            None
        };
        Ok(self)
    }

    pub(super) fn writer_lease(&self) -> Result<(Arc<Lease>, Option<Usage>)> {
        if let Some(pool) = &self.2 {
            // Version zero is only a slot within the separate writer pool.
            let (lease, usage) = pool.acquire(&self.0, 0, true)?;
            Ok((lease.writer(), usage))
        } else {
            Ok((self.0.lease()?.writer(), None))
        }
    }

    pub(super) fn open_view(
        &self,
        target: Option<Target>,
        cache: &mut Cache,
        prepared: bool,
    ) -> Result<View> {
        let db = &self.0;
        let pool = self.1.as_ref().filter(|_| prepared);
        if !db.remote() && pool.is_none() {
            let lease = db.lease()?;
            let head = Head::read(db)?.0;
            let target = target.unwrap_or(Target::Version(head.version));
            let (version, time, selected) = history::select(db, &head, target, cache)?;
            return Ok(View {
                version,
                time,
                selected,
                lease,
                usage: None,
            });
        }

        // A historical lookup can traverse history pages outside the target
        // catalog. Protect that traversal until the exact version is pinned.
        let lookup = target.as_ref().map(|_| db.lease()).transpose()?;
        loop {
            // A warm hit is safe with one HEAD GET only if this same unique
            // registration was already present before reading HEAD.
            let prior = pool.and_then(|p| p.warm_pin());
            let head = Head::read(db)?.0;
            let historical = target
                .map(|requested| history::select(db, &head, requested, cache))
                .transpose()?;
            let version = historical.as_ref().map_or(head.version, |x| x.0);
            let (lease, usage) = match pool {
                Some(pool) => pool.acquire(db, version, target.is_none())?,
                None => (db.reader_lease(version)?, None),
            };
            if !prior.is_some_and(|p| p.ptr_eq(&Arc::downgrade(&lease))) {
                // Registration could have raced a fence that already retired
                // the observed version. Never dereference that snapshot.
                let confirmed = Head::read(db)?.0;
                ensure!(version <= confirmed.version, "HEAD moved backwards");
                if confirmed.oldest > version {
                    ensure!(target.is_none(), HistoryError::Expired);
                    continue;
                }
            }
            drop(lookup);
            let (version, time, selected) = match historical {
                Some(resolved) => resolved,
                None => history::select(db, &head, Target::Version(version), cache)?,
            };
            return Ok(View {
                version,
                time,
                selected,
                lease,
                usage,
            });
        }
    }
}

// The handle owns the pool. An idle lease keeps the backend alive.
pub(super) struct Pool {
    writer: bool,
    idle: Duration,
    registry: Registry,
}

enum Registry {
    Inline(Arc<Shared>),
    Owned(owner::Owner),
}

mod owner;

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

// Only contenders for this exact registration wait for its PUT.
type Pin = Arc<std::sync::OnceLock<Result<Arc<Lease>, String>>>;

#[derive(Default)]
struct Entry {
    pin: Pin,
    users: usize,
    writer_head: Option<Box<(Head, String)>>,
}

#[derive(Default)]
struct State {
    entries: BTreeMap<u64, Entry>,
    warm: Option<u64>,
    idle_since: Option<Instant>,
    worker: Option<JoinHandle<()>>,
    stopped: bool,
}

impl State {
    fn drain_idle(&mut self) -> Option<Entry> {
        self.idle_since.take()?;
        let key = self.warm.take().unwrap();
        debug_assert_eq!(self.entries[&key].users, 0);
        self.entries.remove(&key)
    }

    fn acquire(&mut self, version: u64) -> Pin {
        if self.warm == Some(version) {
            self.idle_since = None;
        }
        let entry = self.entries.entry(version).or_default();
        entry.users += 1;
        entry.pin.clone()
    }

    // Promote only successful registrations. Delayed readers must never
    // replace a newer idle version. Drop retired pins outside the registry.
    fn promote(&mut self, version: u64) -> Option<Entry> {
        if self.warm.is_some_and(|v| v >= version) {
            return None;
        }
        let retired = self.drain_idle();
        self.warm = Some(version);
        retired
    }

    fn release(&mut self, version: u64) -> Option<Entry> {
        let entry = self.entries.get_mut(&version).unwrap();
        entry.users -= 1;
        if entry.users != 0 {
            None
        } else if self.warm == Some(version) {
            self.idle_since = Some(Instant::now());
            None
        } else {
            self.entries.remove(&version)
        }
    }
}

pub(super) struct Usage(Arc<Pool>, u64);

impl Usage {
    pub(super) fn take_writer_head(&self) -> Option<(Head, String)> {
        debug_assert!(self.0.writer);
        let version = self.1;
        self.0
            .access(move |s| s.entries.get_mut(&version)?.writer_head.take().map(|h| *h))
    }

    pub(super) fn remember_writer_head(&self, head: &Head, tag: String) {
        debug_assert!(self.0.writer);
        let version = self.1;
        let head = head.clone();
        self.0.access(move |s| {
            let slot = &mut s.entries.get_mut(&version).unwrap().writer_head;
            if slot.as_ref().is_none_or(|old| old.0.version < head.version) {
                *slot = Some(Box::new((head, tag)));
            }
        });
    }
}

impl Pool {
    pub(super) fn configured(idle: Duration, writer: bool, owned: bool) -> Result<Arc<Self>> {
        let registry = if owned {
            Registry::Owned(owner::Owner::new(idle)?)
        } else {
            Registry::Inline(Arc::default())
        };
        Ok(Arc::new(Self {
            writer,
            idle,
            registry,
        }))
    }

    fn access<R: Send + 'static>(&self, f: impl FnOnce(&mut State) -> R + Send + 'static) -> R {
        match &self.registry {
            Registry::Inline(shared) => f(&mut shared.state.lock().unwrap()),
            Registry::Owned(owner) => owner.call(f),
        }
    }

    pub(super) fn drain_idle(&self) {
        drop(self.access(State::drain_idle));
    }

    fn warm_pin(&self) -> Option<Weak<Lease>> {
        self.access(|state| {
            Some(Arc::downgrade(
                state.entries.get(&state.warm?)?.pin.get()?.as_ref().ok()?,
            ))
        })
    }

    fn acquire(
        self: &Arc<Self>,
        backend: &Arc<Backend>,
        version: u64,
        latest: bool,
    ) -> Result<(Arc<Lease>, Option<Usage>)> {
        let register = || {
            if self.writer {
                backend.lease()
            } else {
                backend.reader_lease(version)
            }
        };
        let pin = match &self.registry {
            Registry::Inline(shared) => {
                let mut state = shared.state.lock().unwrap();
                if latest && state.worker.is_none() {
                    let timer = shared.clone();
                    let idle = self.idle;
                    state.worker = Some(
                        thread::Builder::new()
                            .name("s3graph-pin".into())
                            .spawn(move || timer.reap(idle))?,
                    );
                }
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    state.entries.entry(version)
                {
                    let pin = Arc::new(std::sync::OnceLock::from(Ok(register()?)));
                    slot.insert(Entry {
                        pin,
                        ..Default::default()
                    });
                }
                state.acquire(version)
            }
            Registry::Owned(owner) => owner.call(move |s| s.acquire(version)),
        };
        let usage = Usage(self.clone(), version);
        let lease = pin
            .get_or_init(|| register().map_err(|e| e.to_string()))
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .clone();
        if latest {
            drop(self.access(move |s| s.promote(version)));
        }
        Ok((lease, Some(usage)))
    }
}

impl Drop for Usage {
    fn drop(&mut self) {
        let version = self.1;
        drop(self.0.access(move |s| s.release(version)));
        if let Registry::Inline(shared) = &self.0.registry {
            shared.changed.notify_one();
        }
    }
}

impl Shared {
    fn reap(&self, idle: Duration) {
        let mut state = self.state.lock().unwrap();
        while !state.stopped {
            let Some(start) = state.idle_since else {
                state = self.changed.wait(state).unwrap();
                continue;
            };
            let left = idle.saturating_sub(start.elapsed());
            if !left.is_zero() {
                state = self.changed.wait_timeout(state, left).unwrap().0;
                continue;
            }
            let version = state.warm.take().unwrap();
            debug_assert_eq!(state.entries[&version].users, 0);
            state.idle_since = None;
            let expired = state.entries.remove(&version);
            drop(state);
            drop(expired);
            state = self.state.lock().unwrap();
        }
        let last = std::mem::take(&mut state.entries);
        drop(state);
        drop(last);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let Registry::Inline(shared) = &self.registry else {
            return;
        };
        let mut state = shared.state.lock().unwrap();
        state.stopped = true;
        let worker = state.worker.take();
        drop(state);
        shared.changed.notify_one();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        query::Answer,
        tx::{DATA, PIN, unique},
    };
    use std::sync::Barrier;

    // Exercise the same pool without network access. The local lock makes a
    // premature release observable through GC on a separate database handle.
    fn pooled(dir: &std::path::Path, idle: Duration) -> Result<Database> {
        let mut db = Database::local(dir)?;
        db.1 = Some(Pool::configured(
            idle,
            false,
            super::super::DEFAULT_PIN_OWNER,
        )?);
        Ok(db)
    }

    #[test]
    fn local_handles_still_release_immediately() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?.with_query_pin_idle(Duration::from_secs(60))?;
        assert!(db.1.is_none());
        let read = db.prepare_query(None, "ASK {}", false)?;
        assert!(db.gc(1).is_err());
        drop(read);
        db.gc(1)?;
        Ok(())
    }

    #[test]
    fn simultaneous_users_share_one_lease_and_keep_it_past_idle() -> Result<()> {
        for owned in [false, true] {
            let dir = tempfile::tempdir()?;
            let idle = Duration::from_millis(30);
            let mut db = Database::local(dir.path())?;
            db.1 = Some(Pool::configured(idle, false, owned)?);
            let writer = Database::local(dir.path())?;
            let start = Barrier::new(9);
            let hold = Barrier::new(9);
            let (lease, usage) = thread::scope(|s| {
                let tasks: Vec<_> = (0..8)
                    .map(|_| {
                        s.spawn(|| {
                            start.wait();
                            let (lease, _usage) =
                                db.1.as_ref().unwrap().acquire(&db.0, 1, true).unwrap();
                            hold.wait();
                            Arc::as_ptr(&lease) as usize
                        })
                    })
                    .collect();
                start.wait();
                let (first, usage) = db.1.as_ref().unwrap().acquire(&db.0, 1, true).unwrap();
                hold.wait();
                for task in tasks {
                    assert_eq!(task.join().unwrap(), Arc::as_ptr(&first) as usize);
                }
                (first, usage)
            });
            let pin = Arc::downgrade(&lease);
            drop(lease);
            thread::sleep(3 * idle);
            assert!(writer.gc(1).is_err());
            let (second, second_usage) = db.1.as_ref().unwrap().acquire(&db.0, 1, true)?;
            assert!(pin.ptr_eq(&Arc::downgrade(&second)));
            drop(usage);
            drop(second);
            drop(second_usage);
            let until = Instant::now() + Duration::from_secs(5);
            while writer.gc(1).is_err() {
                assert!(Instant::now() < until, "idle pin was not released");
                thread::sleep(Duration::from_millis(5));
            }
            assert!(pin.upgrade().is_none());
            let (later, _usage) = db.1.as_ref().unwrap().acquire(&db.0, 1, true)?;
            assert!(!pin.ptr_eq(&Arc::downgrade(&later)));
        }
        Ok(())
    }

    #[test]
    fn owner_allows_warm_reads_during_a_blocked_registration() -> Result<()> {
        let db_dir = tempfile::tempdir()?;
        let db = Database::local(db_dir.path())?;
        let pool = Pool::configured(Duration::from_secs(60), false, true)?;
        let (lease, registration) = pool.acquire(&db.0, 2, true)?;
        drop(registration);
        // Block creation of the historical lease at the OS file lock.
        // A separate directory lets the warm lease remain alive throughout.
        let slow_dir = tempfile::tempdir()?;
        let slow = Database::local(slow_dir.path())?;
        let fence = slow.0.exclusive()?.unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let history = pool.clone();
        let task = thread::spawn(move || history.acquire(&slow.0, 1, false));
        let warm = pool.clone();
        let probe = thread::spawn(move || {
            let start = Instant::now();
            while !warm.access(|s| s.entries.contains_key(&1)) {
                if start.elapsed() > Duration::from_secs(4) {
                    return;
                }
                thread::yield_now();
            }
            let (second, _usage) = warm.acquire(&db.0, 2, true).unwrap();
            tx.send(Arc::ptr_eq(&second, &lease)).unwrap();
        });
        let same = rx.recv_timeout(Duration::from_secs(5));
        drop(fence);
        drop(task.join().unwrap()?);
        probe.join().unwrap();
        assert!(same?);
        assert!(pool.access(|s| s.warm == Some(2) && s.entries.len() == 1));
        Ok(())
    }

    #[test]
    fn owner_removes_a_failed_registration_before_retry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let pool = Pool::configured(Duration::from_secs(60), false, true)?;
        let file = dir.path().join(".tx-readers");
        std::fs::create_dir(&file)?;
        assert!(pool.acquire(&db.0, 1, true).is_err());
        assert!(pool.access(|s| s.entries.is_empty() && s.warm.is_none()));
        std::fs::remove_dir(file)?;
        let (_lease, _usage) = pool.acquire(&db.0, 1, true)?;
        assert!(pool.warm_pin().is_some());
        Ok(())
    }

    #[test]
    fn shared_protection_preserves_versions_and_drops_on_shutdown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = pooled(dir.path(), Duration::from_secs(60))?;
        let writer = Database::local(dir.path())?;
        let query = "ASK { <urn:a> <urn:p> 1 }";
        writer.update("first", "INSERT DATA { <urn:a> <urn:p> 1 }")?;
        let first = db.prepare_query(None, query, false)?;
        let at = first.timestamp_micros.unwrap();
        writer.update("second", "DELETE DATA { <urn:a> <urn:p> 1 }")?;
        let latest = db.prepare_query(None, query, false)?;
        assert_eq!(latest.version, 2);
        assert_eq!(latest.execute()?, Answer::Ask(false));
        assert_eq!(first.execute()?, Answer::Ask(true));
        assert_eq!(db.prepare_query_at(at, query, false)?.version, 1);
        assert_eq!(
            db.prepare_query(Some(1), query, false)?.execute()?,
            Answer::Ask(true)
        );
        assert!(db.prepare_query(Some(3), query, false).is_err());
        assert!(db.prepare_query(None, "invalid", false).is_err());
        drop(latest);
        drop(db);
        assert!(writer.gc(1).is_err());
        drop(first);
        writer.gc(1)?;
        let restarted = pooled(dir.path(), Duration::from_secs(60))?;
        assert!(restarted.prepare_query(Some(1), query, false).is_err());
        assert_eq!(restarted.prepare_query(None, query, false)?.version, 2);
        drop(restarted);
        writer.gc(1)?;
        Ok(())
    }

    #[test]
    fn pins_are_bounded_and_fail_closed() -> Result<()> {
        for v in [0, 1, 980, u64::MAX] {
            let pin = encode(v);
            assert_eq!(pin.len(), 24);
            assert_eq!(decode(&pin)?, v);
            for i in 0..pin.len() {
                let mut damaged = pin.to_vec();
                damaged[i] ^= 1;
                assert!(decode(&damaged).is_err());
            }
            assert!(decode(&pin[..23]).is_err());
        }
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let path = dir.path().join(unique(PIN));
        for body in [b"active".as_slice(), b"other", &[0; SIZE + 1]] {
            std::fs::write(&path, body)?;
            assert!(db.gc(1).is_err());
        }
        Ok(())
    }

    #[test]
    fn collector_respects_the_oldest_version_across_owners() -> Result<()> {
        // Feed actual on-disk S3 pin bytes to the same GC code as the remote
        // backend. Use fresh readers to rule out success from cached bytes.
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let pin = |v| -> Result<_> {
            let path = dir.path().join(unique(PIN));
            std::fs::write(&path, encode(v))?;
            Ok(path)
        };
        let check = |v| -> Result<()> {
            let other = Database::local(dir.path())?;
            let snap = other.snapshot(Some(v))?;
            assert_eq!(
                snap.query(&format!("ASK {{ <urn:s> <urn:p> {v} }}"))?,
                Answer::Ask(true)
            );
            Ok(())
        };
        for n in 1..=6 {
            db.update(
                &format!("v{n}"),
                &format!("CLEAR ALL; INSERT DATA {{ <urn:s> <urn:p> {n} }}"),
            )?;
        }
        let a = pin(3)?;
        let b = pin(5)?;
        let c = pin(3)?;
        let swept = db.gc(1)?;
        assert_eq!(swept.oldest, 3);
        assert!(swept.deleted > 0);
        assert!(db.snapshot(Some(2)).is_err());
        check(3)?;
        check(4)?;
        check(5)?;
        std::fs::remove_file(a)?;
        assert_eq!(db.gc(1)?.oldest, 3);
        std::fs::remove_file(c)?;
        assert_eq!(db.gc(3)?.oldest, 4);
        assert_eq!(db.gc(1)?.oldest, 5);
        check(5)?;
        std::fs::remove_file(b)?;
        assert_eq!(db.gc(1)?.oldest, 6);
        check(6)?;
        assert!(db.snapshot(Some(5)).is_err());
        Ok(())
    }

    #[test]
    fn stale_registration_cannot_reopen_history_or_allow_a_sweep() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        db.update("a", "INSERT DATA { <urn:s> <urn:p> 1 }")?;
        db.update("b", "CLEAR ALL")?;
        db.gc(1)?;
        // Model the second pin scan after a fence has already advanced.
        let late = dir.path().join(unique(PIN));
        std::fs::write(&late, encode(1))?;
        let garbage = dir.path().join(unique(DATA));
        std::fs::write(&garbage, b"unreachable")?;
        assert!(
            db.gc(99)
                .unwrap_err()
                .to_string()
                .contains("sweep deferred")
        );
        assert!(garbage.exists());
        assert!(db.snapshot(Some(1)).is_err());
        std::fs::remove_file(late)?;
        assert_eq!(db.gc(99)?.oldest, 2);
        assert!(!garbage.exists());
        Ok(())
    }

    #[test]
    fn late_readers_cannot_displace_the_latest_idle_pin() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = pooled(dir.path(), Duration::from_secs(60))?;
        let pool = db.1.as_ref().unwrap();
        let old = pool.acquire(&db.0, 3, true)?;
        let other = pool.acquire(&db.0, 3, false)?;
        let latest = pool.acquire(&db.0, 5, true)?;
        let late = pool.acquire(&db.0, 4, true)?;
        assert!(Arc::ptr_eq(&old.0, &other.0));
        assert!(pool.warm_pin().unwrap().ptr_eq(&Arc::downgrade(&latest.0)));
        drop((late, latest, old));
        assert_eq!(pool.access(|s| s.entries.len()), 2);
        drop(other);
        assert_eq!(pool.access(|s| s.entries.len()), 1);
        let newer = pool.acquire(&db.0, 6, true)?;
        assert_eq!(pool.access(|s| s.entries.len()), 1);
        assert!(pool.warm_pin().unwrap().ptr_eq(&Arc::downgrade(&newer.0)));
        Ok(())
    }
}
