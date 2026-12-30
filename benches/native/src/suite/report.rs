use super::*;
use std::fmt::Write as _;

#[derive(serde::Serialize, Default)]
pub(super) struct Point {
    pub phase: &'static str,
    pub wal_flush_us: Option<u64>,
    elapsed_us: u64,
    p50_us: u64,
    p95_us: u64,
    p99_us: u64,
    ttfb_p50_us: Option<u64>,
    ops_s: f64,
    request_bytes: u64,
    response_bytes: u64,
    pub disk: Value,
    resources: Value,
    io: BTreeMap<String, u64>,
    wire: BTreeMap<String, u64>,
    amplification: Value,
}
impl Point {
    fn servers(&self) -> &Value {
        self.resources
            .get("servers")
            .unwrap_or(&self.resources["s3graph"])
    }
    pub fn cli(us: u64, wire: BTreeMap<String, u64>) -> Self {
        Self {
            phase: "cli",
            wire,
            elapsed_us: us,
            p50_us: us,
            p95_us: us,
            p99_us: us,
            ops_s: 1e6 / us.max(1) as f64,
            ..Self::default()
        }
    }
    pub fn sample(
        phase: &'static str,
        us: u64,
        replies: &[Reply],
        stats: Value,
        io: BTreeMap<String, u64>,
        wire: BTreeMap<String, u64>,
    ) -> Result<Self> {
        let series = |key: &str| {
            replies
                .iter()
                .filter_map(|r| r.stats[key].as_u64())
                .collect::<Vec<_>>()
        };
        let mut times = series("us");
        ensure!(!times.is_empty() && times.len() == replies.len());
        times.sort_unstable();
        let p = |i: usize| times[(i * times.len()).div_ceil(100) - 1];
        let mut first = series("ttfb_us");
        first.sort_unstable();
        let request_bytes = series("request_bytes").iter().sum::<u64>();
        let response_bytes = series("bytes").iter().sum::<u64>();
        let ratio = |k: &str, n: u64| {
            (n > 0)
                .then(|| wire.get(k).map(|v| *v as f64 / n as f64))
                .flatten()
        };
        let amplification = json!({"s3_sent_per_request_byte":ratio("sent",request_bytes),
            "s3_received_per_result_byte":ratio("received",response_bytes)});
        Ok(Self {
            phase,
            wal_flush_us: None,
            elapsed_us: us,
            p50_us: p(50),
            p95_us: p(95),
            p99_us: p(99),
            ops_s: times.len() as f64 * 1e6 / us.max(1) as f64,
            ttfb_p50_us: first.get(first.len().saturating_sub(1) / 2).copied(),
            request_bytes,
            response_bytes,
            disk: Value::Null,
            resources: stats["resources"].clone(),
            io,
            wire,
            amplification,
        })
    }
}
fn median(mut x: Vec<f64>) -> f64 {
    x.sort_by(f64::total_cmp);
    x[x.len() / 2]
}
fn verdict(x: &[[f64; 2]], fraction: f64, floor: f64) -> ([f64; 2], bool) {
    let m = [0, 1].map(|i| median(x.iter().map(|p| p[i]).collect()));
    let over = |[a, b]: [f64; 2]| b - a > (a * fraction).max(floor);
    (
        m,
        over(m) && x.iter().copied().filter(|v| over(*v)).count() * 7 >= x.len() * 5,
    )
}

pub(super) struct Summary {
    body: String,
    failures: usize,
}
impl Summary {
    pub fn new(opts: &Options, lifetime: &str) -> Self {
        Self {
            body: format!(
                "## Engine benchmarks · {} / {} / {} · {} pairs · storage per {lifetime}\n\n`{}` · {} ms delay · {} clients · {} operations · {} MiB stream · {} layout\n\n|Case|Phase|Base ms|Candidate ms|RSS MiB|CPU ms|Disk MiB|GET / PUT|Result|\n|---|---|---:|---:|---:|---:|---:|---:|---|\n",
                opts.profile,
                opts.storage,
                opts.strategy,
                opts.rounds,
                opts.samples
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                opts.latency_ms,
                opts.clients,
                opts.operations,
                opts.stream_mib,
                opts.layout
            ),
            failures: 0,
        }
    }
    pub fn compare(&mut self, name: &str, phase: &str, pairs: &[Vec<Point>; 2]) -> Result<()> {
        ensure!(pairs[0].len() == pairs[1].len() && !pairs[0].is_empty());
        let mut failures = vec![];
        let mut compare = |label: &str,
                           f: fn(&Point) -> Option<f64>,
                           pct: f64,
                           floor: f64|
         -> Result<Option<[f64; 2]>> {
            let mut values = vec![];
            for (a, b) in pairs[0].iter().zip(&pairs[1]) {
                match (f(a), f(b)) {
                    (Some(a), Some(b)) => values.push([a, b]),
                    (None, None) => continue,
                    _ => bail!("missing {label} on one side"),
                }
            }
            if values.is_empty() {
                return Ok(None);
            }
            ensure!(values.len() == pairs[0].len());
            let (m, bad) = verdict(&values, pct, floor);
            if bad {
                failures.push(label.to_string())
            }
            Ok(Some(m))
        };
        let times = compare("time", |p| Some(p.elapsed_us as f64 / 1000.), 0.15, 5.)?.unwrap();
        let rss = compare(
            "rss",
            |p| p.servers()["rss"].as_f64().map(|v| v / 1048576.),
            0.10,
            8.,
        )?;
        let disk = compare(
            "disk",
            |p| p.disk["allocated"].as_f64().map(|v| v / 1048576.),
            0.10,
            0.25,
        )?;
        let gets = compare("GET", |p| p.wire.get("GET").map(|v| *v as f64), 0.10, 2.)?;
        let puts = compare("PUT", |p| p.wire.get("PUT").map(|v| *v as f64), 0.10, 2.)?;
        compare(
            "reads",
            |p| p.io.get("rdf_reads").map(|v| *v as f64),
            0.1,
            2.,
        )?;
        let cpu = pairs[1]
            .iter()
            .filter_map(|p| p.servers()["cpu_us"].as_f64().map(|v| v / 1000.))
            .collect::<Vec<_>>();
        let cpu = if cpu.is_empty() {
            "—".into()
        } else {
            format!("{:.2}", median(cpu))
        };
        let value = |v: Option<[f64; 2]>| v.map_or_else(|| "—".into(), |m| format!("{:.2}", m[1]));
        let requests = match (gets, puts) {
            (Some(g), Some(p)) => format!("{} / {}", g[1], p[1]),
            _ => "—".into(),
        };
        let result = if failures.is_empty() {
            "ok".to_owned()
        } else {
            self.failures += 1;
            failures.join(", ")
        };
        writeln!(
            self.body,
            "|{name}|{phase}|{:.2}|{:.2}|{}|{cpu}|{}|{requests}|{result}|",
            times[0],
            times[1],
            value(rss),
            value(disk)
        )?;
        Ok(())
    }
    pub fn finish(self, opts: &Options) -> Result<()> {
        println!("{}", self.body);
        if let Some(path) = env::var_os("GITHUB_STEP_SUMMARY") {
            writeln!(
                File::options().create(true).append(true).open(path)?,
                "{}\n{} cases outside tolerance. Performance gate enabled = {}.",
                self.body,
                self.failures,
                !opts.observe
            )?;
        }
        ensure!(
            opts.observe || self.failures == 0,
            "{} regressions",
            self.failures
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_noise_floor() {
        assert!(!verdict(&[[1., 2.]; 5], 0.15, 5.).1);
        let mut p = [[100., 119.]; 5];
        p[0] = [100., 95.];
        assert!(verdict(&p, 0.15, 5.).1);
        p[1] = [100., 100.];
        assert!(!verdict(&p, 0.15, 5.).1);
    }
}
