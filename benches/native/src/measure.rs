//! Sampling is in a different process from the database. The sum uses a common timestamp.
use crate::*;
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::sync::mpsc;

#[derive(Default, Clone, Copy)]
struct Sample {
    rss: u64,
    footprint: u64,
    read: u64,
    written: u64,
    cpu: u64,
}
impl Sample {
    fn add(&mut self, s: Self) {
        self.rss += s.rss;
        self.footprint += s.footprint;
        self.read += s.read;
        self.written += s.written;
        self.cpu += s.cpu;
    }
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc still exposes the platform timebase ABI on macOS.
fn sample(pid: u32) -> Result<Sample> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::uninit();
    let mut clock = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: the kernel initializes both ABI-matched output structures on success.
    let x = unsafe {
        ensure!(libc::mach_timebase_info(&mut clock) == 0 && clock.denom != 0);
        ensure!(
            libc::proc_pid_rusage(pid as _, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) == 0,
            "could not sample pid {pid}"
        );
        info.assume_init()
    };
    Ok(Sample {
        rss: x.ri_resident_size,
        footprint: x.ri_phys_footprint,
        read: x.ri_diskio_bytesread,
        written: x.ri_diskio_byteswritten,
        cpu: (x.ri_user_time + x.ri_system_time) * clock.numer as u64 / clock.denom as u64 / 1000,
    })
}
#[cfg(not(target_os = "macos"))]
fn sample(pid: u32) -> Result<Sample> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let mut system = System::new();
    let pid = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_cpu()
            .with_disk_usage(),
    );
    let p = system.process(pid).context("benchmark worker exited")?;
    let disk = p.disk_usage();
    Ok(Sample {
        rss: p.memory(),
        footprint: 0,
        read: disk.total_read_bytes,
        written: disk.total_written_bytes,
        cpu: p.accumulated_cpu_time() * 1000,
    })
}
pub fn rss(pid: u32) -> Result<u64> {
    Ok(sample(pid)?.rss)
}
fn snap(pids: &[(&str, u32)]) -> Result<Vec<Sample>> {
    let mut total = Sample::default();
    let mut result = Vec::new();
    let mut servers = Sample::default();
    for (name, pid) in pids {
        let s = sample(*pid)?;
        if *name == "s3graph" || name.starts_with("server") {
            servers.add(s);
        }
        total.add(s);
        result.push(s);
    }
    result.push(total);
    if pids.iter().any(|p| p.0 == "server2") {
        result.push(servers);
    }
    Ok(result)
}
pub fn measure<T>(
    pids: &[(&str, u32)],
    settle: bool,
    action: impl FnOnce() -> Result<T>,
) -> Result<(T, Value)> {
    let before = snap(pids)?;
    let (stop, rx) = mpsc::channel::<()>();
    let (value, us, (mut peak, samples)) = thread::scope(|scope| -> Result<_> {
        let mut max = before.clone();
        let worker = scope.spawn(move || -> Result<_> {
            let mut n = 2;
            while rx.recv_timeout(Duration::from_millis(10)) == Err(mpsc::RecvTimeoutError::Timeout)
            {
                for (m, s) in max.iter_mut().zip(snap(pids)?) {
                    m.rss = m.rss.max(s.rss);
                    m.footprint = m.footprint.max(s.footprint);
                }
                n += 1;
            }
            Ok((max, n))
        });
        let start = Instant::now();
        let result = action();
        let us = start.elapsed().as_micros();
        drop(stop);
        let peak = worker.join().map_err(|_| anyhow!("sampling failed"))??;
        Ok((result?, us, peak))
    })?;
    let end = snap(pids)?;
    let idle = if settle {
        thread::sleep(Duration::from_millis(250));
        Some(snap(pids)?)
    } else {
        None
    };
    let mut stats = json!({});
    for (i, (a, b)) in before.iter().zip(end).enumerate() {
        let k = pids.get(i).map_or(
            if i == pids.len() {
                "combined"
            } else {
                "servers"
            },
            |p| p.0,
        );
        let p = &mut peak[i];
        stats[k] = json!({"before":a.rss,"rss":p.rss.max(b.rss),"end":b.rss,"idle":idle.as_ref().map(|x|x[i].rss),
            "footprint":cfg!(target_os="macos").then(||p.footprint.max(b.footprint)),
            "read":b.read.saturating_sub(a.read),"written":b.written.saturating_sub(a.written),"cpu_us":b.cpu.saturating_sub(a.cpu)});
    }
    Ok((value, json!({"us":us,"resources":stats,"samples":samples})))
}

pub fn disk(dir: &Path) -> Result<Value> {
    fn count(path: &Path, seen: &mut HashSet<(u64, u64)>, totals: &mut [u64; 2]) -> Result<()> {
        let m = path.symlink_metadata()?;
        if m.is_dir() {
            for file in fs::read_dir(path)? {
                count(&file?.path(), seen, totals)?;
            }
        } else if m.is_file() && seen.insert((m.dev(), m.ino())) {
            totals[0] += m.len();
            totals[1] += m.blocks() * 512;
        }
        Ok(())
    }
    let mut seen = HashSet::new();
    let mut totals = [0, 0];
    count(dir, &mut seen, &mut totals)?;
    Ok(json!({"logical":totals[0],"allocated":totals[1],"files":seen.len()}))
}

// Align the embedded preloaded update with the object's server, excluding staging
// and the verification reads. The worker reports the wall-clock interval in ns.
#[derive(Default)]
pub struct Pairs(Vec<(u64, u64, Sample, Sample)>);
impl Pairs {
    pub fn push(&mut self, client: u32, server: u32) {
        fn now() -> u64 {
            std::time::UNIX_EPOCH
                .elapsed()
                .unwrap_or_default()
                .as_nanos() as u64
        }
        let start = now();
        if let (Ok(c), Ok(s)) = (sample(client), sample(server)) {
            self.0.push((start, now(), c, s));
        }
    }
    pub fn window(&self, measurement: &Value) -> Result<Value> {
        let [lo, hi]: [u64; 2] = serde_json::from_value(measurement["window_ns"].clone())?;
        ensure!(
            hi >= lo
                && ((hi - lo) / 1000).abs_diff(measurement["us"].as_u64().context("elapsed")?)
                    <= 1000,
            "inconsistent wall clock"
        );
        let before = self
            .0
            .iter()
            .rfind(|p| p.1 <= lo)
            .context("missing opening sample")?;
        let active: Vec<_> = self.0.iter().filter(|p| p.0 >= lo && p.1 <= hi).collect();
        ensure!(active.len() >= 2, "insufficient simultaneous samples");
        let summary = |field: fn(&Sample) -> u64| {
            let peak = active
                .iter()
                .max_by_key(|p| field(&p.2) + field(&p.3))
                .unwrap();
            json!({"client_peak":active.iter().map(|p|field(&p.2)).max(),
                "server_peak":active.iter().map(|p|field(&p.3)).max(),
                "server_before_update":field(&before.3),
                "client_at_peak":field(&peak.2),"server_at_peak":field(&peak.3),
                "simultaneous_peak":field(&peak.2)+field(&peak.3)})
        };
        let first = active.first().unwrap();
        let last = active.last().unwrap();
        Ok(json!({"samples":active.len(),"rss":summary(|s|s.rss),
            "footprint":cfg!(target_os="macos").then(||summary(|s|s.footprint)),
            "observed_ns":last.1-first.0,"client_cpu_us":last.2.cpu.saturating_sub(first.2.cpu),
            "server_cpu_us":last.3.cpu.saturating_sub(first.3.cpu)}))
    }
}
