//! Opt-in concurrent stress workload. See benches/CONCURRENCY.md.
#[path = "support/rss.rs"]
mod memory;
#[path = "support/minio.rs"]
#[allow(dead_code)]
mod minio;
#[path = "support/footprint.rs"]
mod physical;
#[path = "concurrency/storage.rs"]
mod storage;
#[path = "concurrency/workload.rs"]
mod workload;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use rand::{Rng, SeedableRng, rngs::StdRng};
use s3graph::tx::Io;
use serde_json::{Value, json};
use std::{
    env, fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use storage::Namespace;

const ORDER: Ordering = Ordering::Relaxed;
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
fn install_handlers() -> Result<()> {
    extern "C" fn stop(_: libc::c_int) {
        STOP_REQUESTED.store(true, ORDER);
    }
    for sig in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: this benchmark process only installs a static C handler
        // that stores to a lock-free atomic. Cleanup runs on the main thread.
        let previous = unsafe { libc::signal(sig, stop as *const () as libc::sighandler_t) };
        ensure!(previous != libc::SIG_ERR, "could not set signal handler");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Profile {
    Smoke,
    #[value(name = "10m")]
    Minutes,
    #[value(name = "2h")]
    Hours,
    #[value(name = "24h")]
    Day,
}
impl Profile {
    fn limits(self) -> (u64, u64, u64) {
        match self {
            Self::Smoke => (10, 4_000, 1_000),
            Self::Minutes => (600, 1 << 20, 5_000),
            Self::Hours => (7_200, 1 << 20, 5_000),
            Self::Day => (86_400, 1 << 20, 5_000),
        }
    }
}

#[derive(Parser)]
pub(crate) struct Args {
    profile: Profile,
    #[arg(long, default_value="disk", value_parser=["disk","minio","rustfs"])]
    backend: String,
    #[arg(long, default_value_t = 226)]
    seed: u64,
    #[arg(long, default_value_t = 16)]
    clients: usize,
    #[arg(long, default_value_t = 20)]
    namespaces: usize,
    #[arg(long)]
    seconds: Option<u64>,
    /// Replace the preset trial cap. Zero runs until the time limit.
    #[arg(long)]
    trials: Option<u64>,
    /// Zero disables scheduled cancellation.
    #[arg(long)]
    cancel_ms: Option<u64>,
    /// Fail the run if the worker high-water mark exceeds this value. Zero disables.
    #[arg(long, default_value_t = 256)]
    rss_mib: u64,
    #[arg(long, default_value_t = 60)]
    report_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
enum Op {
    Select,
    Construct,
    Ask,
    DropAll,
    Load,
    CopyDefault,
    CopyNamed,
    Insert1k,
    Insert10k,
    Delete1k,
    Delete10k,
    Describe,
    Create,
    Properties,
    Destroy,
}
// Relative weights in hundredths, following the Blazegraph quad workload.
const OPS: [(Op, u32); 15] = [
    (Op::Select, 100),
    (Op::Construct, 100),
    (Op::Ask, 100),
    (Op::DropAll, 1),
    (Op::Load, 100),
    (Op::CopyDefault, 100),
    (Op::CopyNamed, 100),
    (Op::Insert1k, 20),
    (Op::Insert10k, 1),
    (Op::Delete1k, 20),
    (Op::Delete10k, 1),
    (Op::Describe, 5),
    (Op::Create, 3),
    (Op::Properties, 20),
    (Op::Destroy, 1),
];
impl Op {
    fn batch(self) -> usize {
        match self {
            Self::Insert1k | Self::Delete1k => 1_000,
            Self::Insert10k | Self::Delete10k => 10_000,
            _ => unreachable!(),
        }
    }
    fn draw(rng: &mut StdRng) -> Self {
        let mut x = rng.random_range(0..OPS.iter().map(|e| e.1).sum::<u32>());
        for (op, w) in OPS {
            if x < w {
                return op;
            }
            x -= w;
        }
        unreachable!()
    }
}

#[derive(Debug)]
struct Cancelled;
impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled before publication")
    }
}
impl std::error::Error for Cancelled {}

#[derive(Default)]
struct Counters {
    completed: [AtomicU64; OPS.len()],
    micros: [AtomicU64; OPS.len()],
    interrupted: AtomicU64,
    unfinished: AtomicU64,
    failed: AtomicU64,
    requests: AtomicU64,
    conflicts: AtomicU64,
    retries: AtomicU64,
    selected: AtomicU64,
    removed: AtomicU64,
    checkpoints: AtomicU64,
    cleaned: AtomicU64,
    objects: AtomicU64,
    bytes: AtomicU64,
    gets: AtomicU64,
    lists: AtomicU64,
    puts: AtomicU64,
    deletes: AtomicU64,
    read_bytes: AtomicU64,
    put_bytes: AtomicU64,
    destroyed: AtomicU64,
}
impl Counters {
    fn account(&self, io: Io) {
        self.conflicts.fetch_add(io.conflicts, ORDER);
        self.gets.fetch_add(io.gets, ORDER);
        self.lists.fetch_add(io.lists, ORDER);
        self.puts.fetch_add(io.puts, ORDER);
        self.deletes.fetch_add(io.deletes, ORDER);
        self.read_bytes.fetch_add(io.read_bytes, ORDER);
        self.put_bytes.fetch_add(io.put_bytes, ORDER);
    }
}

struct Ticket<'a> {
    id: u64,
    seed: u64,
    slot: &'a AtomicU64,
    counters: &'a Counters,
    end: Instant,
    stop: &'a AtomicBool,
}
impl Ticket<'_> {
    fn expired(&self) -> bool {
        self.stop.load(ORDER) || Instant::now() >= self.end || self.slot.load(ORDER) != self.id
    }
    fn check(&self) -> Result<()> {
        if self.expired() {
            return Err(Cancelled.into());
        }
        Ok(())
    }
}

struct Run<'a> {
    args: &'a Args,
    live: Mutex<Vec<Arc<Namespace>>>,
    counters: Counters,
    slots: Vec<AtomicU64>,
    next: AtomicU64,
    stop: AtomicBool,
    limit: u64,
}
impl<'a> Run<'a> {
    fn new(args: &'a Args, cap: u64) -> Self {
        Self {
            args,
            live: Mutex::default(),
            counters: Counters::default(),
            slots: (0..args.clients).map(|_| AtomicU64::default()).collect(),
            next: AtomicU64::new(1),
            stop: AtomicBool::new(false),
            limit: if cap == 0 { u64::MAX } else { cap },
        }
    }

    fn perform(&self, t: &Ticket<'_>, op: Op, rng: &mut StdRng) -> Result<()> {
        t.check()?;
        match op {
            Op::Create => {
                let ns = Namespace::create(
                    t.id + self.args.namespaces as u64,
                    self.args.backend != "disk",
                )?;
                self.live.lock().unwrap().push(Arc::new(ns));
            }
            Op::Describe => {
                let live = self.live.lock().unwrap();
                ensure!(live.len() >= self.args.namespaces);
                let names: std::collections::HashSet<_> = live.iter().map(|ns| ns.id).collect();
                ensure!(names.len() == live.len(), "duplicate namespace ID");
            }
            Op::Destroy => {
                let ns = {
                    let mut live = self.live.lock().unwrap();
                    if live.len() <= self.args.namespaces {
                        return Ok(());
                    }
                    let start = rng.random_range(0..live.len());
                    let Some(i) = (0..live.len())
                        .map(|j| (start + j) % live.len())
                        .find(|&i| Arc::strong_count(&live[i]) == 1)
                    else {
                        return Ok(());
                    };
                    Arc::into_inner(live.swap_remove(i)).context("namespace still active")?
                };
                ns.finish(&self.counters)?;
                self.counters.destroyed.fetch_add(1, ORDER);
            }
            _ => {
                let ns = {
                    let live = self.live.lock().unwrap();
                    live[rng.random_range(0..live.len())].clone()
                };
                ns.run(t, op)
                    .with_context(|| format!("namespace {}", ns.id))?;
            }
        }
        Ok(())
    }

    fn worker(&self, slot: &AtomicU64, end: Instant) -> Result<()> {
        while !self.stop.load(ORDER) && Instant::now() < end {
            let id = self.next.fetch_add(1, ORDER);
            if id > self.limit {
                break;
            }
            let mut rng = StdRng::seed_from_u64(self.args.seed.wrapping_add(id));
            let op = Op::draw(&mut rng);
            let t = Ticket {
                id,
                seed: rng.random(),
                slot,
                counters: &self.counters,
                end,
                stop: &self.stop,
            };
            let start = Instant::now();
            slot.store(id, ORDER);
            let result = self.perform(&t, op, &mut rng);
            let cancelled = slot.swap(0, ORDER) == 0;
            match result {
                Ok(()) => {
                    self.counters.micros[op as usize]
                        .fetch_add(start.elapsed().as_micros() as u64, ORDER);
                    self.counters.completed[op as usize].fetch_add(1, ORDER);
                }
                Err(e) if e.is::<Cancelled>() => {
                    if cancelled {
                        self.counters.interrupted.fetch_add(1, ORDER);
                    } else {
                        self.counters.unfinished.fetch_add(1, ORDER);
                    }
                }
                Err(e) => {
                    self.counters.failed.fetch_add(1, ORDER);
                    self.stop.store(true, ORDER);
                    return Err(e.context(format!("trial {id} {op:?}")));
                }
            }
        }
        Ok(())
    }

    fn report(&self, elapsed: Duration) -> Value {
        let s = &self.counters;
        let total = s.completed.iter().map(|c| c.load(ORDER)).sum::<u64>();
        let mut operations = json!({});
        for (op, _) in OPS {
            let n = s.completed[op as usize].load(ORDER);
            operations[format!("{op:?}")] =
                json!({"ok":n,"total_us":s.micros[op as usize].load(ORDER)});
        }
        json!({"elapsed_ms":elapsed.as_millis(),"ok":total,"ops_per_second":total as f64/elapsed.as_secs_f64(),
            "operations":operations,"interrupt_requests":s.requests.load(ORDER),"interrupted":s.interrupted.load(ORDER),
            "cas_conflicts":s.conflicts.load(ORDER),"transaction_retries":s.retries.load(ORDER),
            "delete_targets":s.selected.load(ORDER),"deleted_quads":s.removed.load(ORDER),
            "maintenance_checks":s.checkpoints.load(ORDER),"db_lists":s.lists.load(ORDER),
            "destroyed":s.destroyed.load(ORDER),"cleaned":s.cleaned.load(ORDER),
            "objects_at_retirement":s.objects.load(ORDER),"bytes_at_retirement":s.bytes.load(ORDER),
            "db_gets":s.gets.load(ORDER),"db_puts":s.puts.load(ORDER),"db_deletes":s.deletes.load(ORDER),
            "db_read_bytes":s.read_bytes.load(ORDER),"db_put_bytes":s.put_bytes.load(ORDER),
            "unfinished":s.unfinished.load(ORDER),"failed":s.failed.load(ORDER),
            "peak_footprint_bytes":physical::footprint(),"peak_rss_bytes":memory::rss()})
    }

    fn clients(&self, start: Instant, end: Instant, interrupt: Duration) -> Result<()> {
        thread::scope(|scope| {
            let mut workers = Vec::new();
            for slot in &self.slots {
                let worker = thread::Builder::new().spawn_scoped(scope, move || {
                    let result = std::panic::catch_unwind(|| self.worker(slot, end));
                    result.unwrap_or_else(|_| {
                        self.stop.store(true, ORDER);
                        anyhow::bail!("client panicked")
                    })
                });
                if worker.is_err() {
                    self.stop.store(true, ORDER);
                }
                workers.push(worker?);
            }
            let mut rng = StdRng::seed_from_u64(self.args.seed);
            let period = Duration::from_secs(self.args.report_secs);
            let mut last = start;
            let mut last_report = start;
            while workers.iter().any(|w| !w.is_finished()) {
                thread::sleep(Duration::from_millis(10));
                if self.over_budget() || STOP_REQUESTED.load(ORDER) {
                    self.stop.store(true, ORDER);
                }
                if last_report.elapsed() >= period {
                    println!(
                        "{}",
                        json!({"progress":self.report(start.elapsed()), "live":self.live.lock().unwrap().len()})
                    );
                    last_report = Instant::now();
                }
                if !interrupt.is_zero() && last.elapsed() >= interrupt {
                    let active: Vec<_> = self
                        .slots
                        .iter()
                        .map(|s| (s, s.load(ORDER)))
                        .filter(|(_, id)| *id != 0)
                        .collect();
                    if !active.is_empty() {
                        let (slot, id) = active[rng.random_range(0..active.len())];
                        if slot.compare_exchange(id, 0, ORDER, ORDER).is_ok() {
                            self.counters.requests.fetch_add(1, ORDER);
                        }
                    }
                    last = Instant::now();
                }
            }
            for h in workers {
                h.join().map_err(|_| anyhow::anyhow!("client panicked"))??;
            }
            Ok(())
        })
    }
    fn over_budget(&self) -> bool {
        self.args.rss_mib > 0 && memory::rss() > self.args.rss_mib.saturating_mul(1 << 20)
    }
}

pub(crate) fn run(args: Args) -> Result<Value> {
    let (secs, trials, ms) = args.profile.limits();
    let duration = Duration::from_secs(args.seconds.unwrap_or(secs));
    let interrupt = Duration::from_millis(args.cancel_ms.unwrap_or(ms));
    let cap = args.trials.unwrap_or(trials);
    ensure!(!duration.is_zero() && args.clients > 0 && args.namespaces > 0 && args.report_secs > 0);
    if args.backend != "disk" {
        minio::require_backend(&args.backend)?;
    }
    let run = Run::new(&args, cap);
    println!(
        "{}",
        json!({"backend":args.backend,"seed":args.seed,"clients":args.clients,
        "min_namespaces":args.namespaces,"seconds":duration.as_secs(),"trials":cap,
        "interrupt_ms":interrupt.as_millis(),"rss_budget_mib":args.rss_mib,
        "report_secs":args.report_secs})
    );
    for id in 0..args.namespaces {
        ensure!(!STOP_REQUESTED.load(ORDER), "stopped before workload");
        run.live.lock().unwrap().push(Arc::new(Namespace::create(
            id as u64,
            args.backend != "disk",
        )?));
    }
    let start = Instant::now();
    let result = run.clients(
        start,
        start.checked_add(duration).context("duration overflow")?,
        interrupt,
    );
    let elapsed = start.elapsed();
    let namespaces = std::mem::take(&mut *run.live.lock().unwrap_or_else(|e| e.into_inner()));
    let n = namespaces.len();
    let mut outcome = result;
    let mut last_report = Instant::now();
    for (i, ns) in namespaces.into_iter().enumerate() {
        if last_report.elapsed().as_secs() >= args.report_secs {
            println!(
                "{}",
                json!({"finalizing":n - i, "cleaned":run.counters.cleaned.load(ORDER)})
            );
            last_report = Instant::now();
        }
        let Some(ns) = Arc::into_inner(ns) else {
            bail!("client outlived workload")
        };
        if let Err(e) = ns.finish(&run.counters) {
            eprintln!("namespace verification or cleanup failed: {e:#}");
            if outcome.is_ok() {
                outcome = Err(e);
            }
        }
    }
    let mut report = run.report(elapsed);
    let stopped = STOP_REQUESTED.load(ORDER);
    report["stopped_by_signal"] = json!(stopped);
    report["finalization_ms"] = json!(start.elapsed().saturating_sub(elapsed).as_millis());
    report["final_namespaces"] = json!(n);
    let completed = report["ok"].as_u64().unwrap();
    let accounted =
        completed + run.counters.interrupted.load(ORDER) + run.counters.unfinished.load(ORDER);
    let launched = (run.next.load(ORDER) - 1).min(run.limit);
    let all_clean = run.counters.cleaned.load(ORDER)
        == args.namespaces as u64 + run.counters.completed[Op::Create as usize].load(ORDER);
    report["launched"] = json!(launched);
    report["verified"] = json!(
        outcome.is_ok()
            && !stopped
            && !run.over_budget()
            && all_clean
            && completed > 0
            && accounted == launched
    );
    println!("{report}");
    outcome?;
    ensure!(!stopped, "stopped by signal");
    ensure!(
        all_clean && accounted == launched,
        "incomplete cleanup or missing operations"
    );
    ensure!(
        !run.over_budget(),
        "worker RSS exceeded {} MiB",
        args.rss_mib
    );
    ensure!(
        report["ok"].as_u64().unwrap() > 0,
        "no successful operations"
    );
    Ok(report)
}

#[allow(dead_code)]
fn main() -> Result<()> {
    // Cargo passes --bench to a harnessless target, even with no profile.
    let args: Vec<_> = env::args().filter(|s| s != "--bench").collect();
    if args.len() == 1 || args[1] == "--test" {
        return Ok(());
    }
    #[cfg(unix)]
    install_handlers()?;
    run(Args::parse_from(args))?;
    Ok(())
}

#[test]
fn namespace_floor_and_presets() -> Result<()> {
    assert_eq!(Profile::Day.limits(), (86_400, 1_048_576, 5_000));
    assert_eq!(OPS.iter().map(|(_, w)| w).sum::<u32>(), 672);
    let args = Args::try_parse_from(["concurrency", "smoke", "--namespaces", "1"])?;
    let run = Run::new(&args, 1);
    run.live
        .lock()
        .unwrap()
        .push(Arc::new(Namespace::create(0, false)?));
    let ticket = Ticket {
        id: 1,
        seed: 1,
        slot: &AtomicU64::new(1),
        counters: &run.counters,
        end: Instant::now() + Duration::from_secs(60),
        stop: &run.stop,
    };
    let mut rng = StdRng::seed_from_u64(42);
    for op in [
        Op::Destroy,
        Op::Create,
        Op::Describe,
        Op::Destroy,
        Op::Destroy,
    ] {
        run.perform(&ticket, op, &mut rng)?;
    }
    assert_eq!(run.live.lock().unwrap().len(), 1);
    assert_eq!(run.counters.destroyed.load(ORDER), 1);
    assert_eq!(run.counters.cleaned.load(ORDER), 1);
    Ok(())
}
