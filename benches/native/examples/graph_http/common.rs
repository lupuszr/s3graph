//! Common topology and process accounting for the Linux graph benchmarks.
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    env, fs,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
pub type Edge = (u64, u64);
pub fn vertex(depth: usize, i: u64) -> u64 {
    if depth == 0 {
        1
    } else {
        depth as u64 * 1_000_000 + i + 1
    }
}
pub fn layered(width: u64, depth: usize) -> Vec<Edge> {
    (0..width)
        .flat_map(|i| (1..=depth).map(move |h| (vertex(h - 1, i), vertex(h, i))))
        .collect()
}
pub fn stage(start: u64, n: u64) -> Vec<Edge> {
    (start..start + n).map(|i| (1, i + 2)).collect()
}
fn sample(pid: u32) -> Result<(u64, u64)> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields = raw
        .rsplit_once(')')
        .context("malformed stat")?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    let ticks = fields[11].parse::<u64>()? + fields[12].parse::<u64>()?;
    Ok((fields[21].parse()?, ticks))
}
pub fn observe<T>(name: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let pids = env::var("PIDS")?
        .split(',')
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>()?;
    let snap = || pids.iter().map(|&p| sample(p)).collect::<Result<Vec<_>>>();
    let done = AtomicBool::new(false);
    let before = snap()?;
    let (elapsed, out, mut peak, total) = thread::scope(|scope| -> Result<_> {
        let handle = scope.spawn(|| -> Result<_> {
            let mut peak = before.iter().map(|x| x.0).collect::<Vec<_>>();
            let mut total = 0;
            loop {
                let stats = snap()?;
                total = total.max(stats.iter().map(|s| s.0).sum::<u64>());
                for (old, s) in peak.iter_mut().zip(stats) {
                    *old = (*old).max(s.0);
                }
                if done.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok((peak, total))
        });
        let start = Instant::now();
        let out = f();
        let elapsed = start.elapsed().as_micros();
        done.store(true, Ordering::Release);
        let (peak, total) = handle.join().unwrap()?;
        Ok((elapsed, out?, peak, total))
    })?;
    let page: u64 = env::var("PAGE_SIZE")?.parse()?;
    for x in &mut peak {
        *x *= page;
    }
    let ticks = snap()?
        .iter()
        .zip(before)
        .map(|(a, b)| a.1 - b.1)
        .collect::<Vec<_>>();
    println!(
        "{}",
        json!({"phase":name,"wall_us":elapsed,"peak_bytes":peak,"combined_peak":total*page,"ticks":ticks,"hz":env::var("HZ")?.parse::<u64>()?})
    );
    Ok(out)
}
