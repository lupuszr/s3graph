//! One independent catalog per repository. No caller-supplied paths or prefixes.
use super::{
    Counters, ORDER, Ticket,
    minio::LocalS3,
    workload::{self, Journal},
};
use anyhow::{Context, Result, ensure};
use reqwest::Method;
use s3graph::tx::Database;
use std::{
    fs,
    sync::{Arc, Mutex, RwLock, Weak},
};
use tempfile::TempDir;

enum Place {
    Disk(TempDir),
    Remote(String),
}

pub(super) struct Namespace {
    pub id: u64,
    place: Place,
    // A busy namespace shares its transport. Idle ones retain no client threads.
    handle: Mutex<Weak<Database>>,
    gate: RwLock<()>,
    log: Mutex<Journal>,
}

impl Namespace {
    pub fn create(id: u64, remote: bool) -> Result<Self> {
        let place = if remote {
            let nonce = hex::encode(rand::random::<[u8; 16]>());
            let admin = LocalS3::config(&nonce)?;
            admin.unversioned()?;
            ensure!(admin.inventory()?.is_empty(), "prefix already in use");
            eprintln!("created isolated namespace {id} nonce={nonce}");
            Place::Remote(nonce)
        } else {
            Place::Disk(tempfile::tempdir()?)
        };
        Ok(Self {
            id,
            place,
            handle: Mutex::default(),
            gate: RwLock::new(()),
            log: Mutex::default(),
        })
    }

    fn open(&self) -> Result<Arc<Database>> {
        let mut h = self
            .handle
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned database handle"))?;
        if let Some(db) = h.upgrade() {
            return Ok(db);
        }
        let db = Arc::new(match &self.place {
            Place::Disk(dir) => Database::local(dir.path())?,
            Place::Remote(nonce) => Database::s3(LocalS3::config(nonce)?.s3)?,
        });
        *h = Arc::downgrade(&db);
        Ok(db)
    }

    pub fn run(&self, ticket: &Ticket<'_>, op: super::Op) -> Result<()> {
        // All ordinary operations, including writes, hold the shared lock.
        let guard = self.gate.read().unwrap();
        ticket.check()?;
        let db = self.open()?;
        let result = workload::execute(&db, &self.log, ticket, op);
        ticket.counters.account(db.take_io());
        drop(guard);
        result?;
        if self.log.lock().unwrap().due() {
            let _exclusive = self.gate.write().unwrap();
            let mut log = self.log.lock().unwrap();
            if log.due() {
                let removed = log.check(&db, true).context("maintenance checkpoint")?;
                ticket.counters.removed.fetch_add(removed, ORDER);
                ticket.counters.account(db.take_io());
                ticket.counters.checkpoints.fetch_add(1, ORDER);
            }
        }
        Ok(())
    }

    fn verify(&self, counters: &Counters) -> Result<()> {
        let db = self.open()?;
        let removed = self
            .log
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned journal"))?
            .check(&db, false)?;
        counters.removed.fetch_add(removed, ORDER);
        ensure!(db.pins()?.is_empty(), "leaked transaction or reader pin");
        counters.account(db.take_io());
        Ok(())
    }

    // The registry removes an entry only when it owns the last reference.
    // Run cleanup even on a failed model check. Refuse unexpected remote keys.
    pub fn finish(self, counters: &Counters) -> Result<()> {
        let result = self.verify(counters);
        let (n, bytes) = match self.place {
            Place::Disk(dir) => {
                let mut count = 0;
                let mut bytes = 0;
                for entry in fs::read_dir(dir.path())? {
                    let entry = entry?;
                    if !entry.file_name().to_string_lossy().starts_with('.') {
                        count += 1;
                        bytes += entry.metadata()?.len();
                    }
                }
                dir.close()?;
                (count, bytes)
            }
            Place::Remote(nonce) => {
                let admin = LocalS3::config(&nonce)?;
                admin.unversioned()?;
                let files = admin.inventory()?;
                ensure!(
                    files.keys().all(|k| k == "HEAD"
                        || ["tx-data-", "tx-version-", "tx-pin-"].iter().any(|p| k
                            .strip_prefix(p)
                            .is_some_and(
                                |id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
                            ))),
                    "unexpected key in isolated namespace {nonce}"
                );
                for key in files.keys() {
                    let res = admin
                        .s3
                        .request(Method::DELETE, key, "")?
                        .send()
                        .map_err(|_| anyhow::anyhow!("cleanup transport error in {nonce}"))?;
                    ensure!(res.status().is_success(), "cleanup failed in {nonce}");
                }
                ensure!(
                    admin.inventory()?.is_empty(),
                    "cleanup incomplete in {nonce}"
                );
                (files.len() as u64, files.values().sum())
            }
        };
        counters.cleaned.fetch_add(1, ORDER);
        counters.objects.fetch_add(n, ORDER);
        counters.bytes.fetch_add(bytes, ORDER);
        result
    }
}
