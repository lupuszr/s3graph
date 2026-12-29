//! Paired, process-isolated regression test for very large explicit datasets.
use crate::{
    http::{Job, Server},
    store::Store,
    *,
};
use gate::{Metric, PAIRS};
use std::fmt::Write as _;

mod fixture;
mod gate;
mod reuse;

#[derive(Args)]
pub struct Options {
    /// Baseline s3graph executable.
    #[arg(long)]
    base: PathBuf,
    /// Candidate s3graph executable.
    #[arg(long)]
    candidate: PathBuf,
    /// Replay a local unpacked fixture instead of generating synthetic data.
    #[arg(long)]
    private_input: Option<PathBuf>,
    /// New JSONL file containing only measurements and case identifiers.
    #[arg(long)]
    samples: Option<PathBuf>,
    /// Compare four independent read options and their combination. No CI gate.
    #[arg(long, requires = "samples")]
    reuse_matrix: bool,
}

const MIB: f64 = 1_048_576.0;

fn field(record: &Value, key: &str) -> Result<u64> {
    record[key]
        .as_u64()
        .with_context(|| format!("missing counter {key}"))
}

fn load(store: &Store, exe: &Path, stage: &Path) -> Result<f64> {
    let server = Server::local(store, exe)?;
    for i in 0..fixture::TOTAL.div_ceil(fixture::BATCH) {
        let batch = fs::read(stage.join(i.to_string()))?;
        server.one(&Job::nq(batch).key(format!("load-{i}")))?;
    }
    // Verify the distribution before timing. Every timed pair starts a
    // fresh process, so this cannot populate the measured reader caches.
    let counts = server.one(&Job::select(
        "SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g",
    ))?;
    let inventory: Value = serde_json::from_slice(&counts)?;
    let mut sizes = BTreeMap::new();
    for row in inventory["results"]["bindings"]
        .as_array()
        .context("missing inventory")?
    {
        let n: usize = row["n"]["value"]
            .as_str()
            .context("missing count")?
            .parse()?;
        *sizes.entry(n).or_insert(0usize) += 1;
    }
    ensure!(
        sizes
            == BTreeMap::from([
                (1, 166),
                (4, 104),
                (5, 10176),
                (7, 2409),
                (8, 3),
                (17, 1),
                (18, 2),
                (21, 3532),
                (23, 1),
                (39, 1),
                (41, 1),
                (77, 1),
                (86, 1),
                (885, 1),
                (2092, 1),
                (2138, 1),
                (2154, 1),
                (54482, 1),
                (527656, 1)
            ]),
        "wrong graph size distribution"
    );
    let (_, defaults) = answer::parse(&server.one(&Job::select("SELECT * WHERE { ?s ?p ?o }"))?)?;
    ensure!(defaults.len() == 6, "wrong default graph size");
    server.close()?;
    Ok(field(&measure::disk(store.dir.path())?, "allocated")? as f64 / MIB)
}

fn bindings(response: &[u8], rows: usize) -> Result<Value> {
    let (columns, values) = answer::parse(response)?;
    ensure!(
        values.len() == rows,
        "expected {rows} rows, got {}",
        values.len()
    );
    answer::bindings(&columns, values)
}

#[derive(Default, Clone, Copy, serde::Serialize)]
struct Sample {
    ms: f64,
    rss_mib: f64,
    reads: f64,
    storage_bytes: f64,
}

fn pair(
    store: &Store,
    exe: &Path,
    case: &fixture::Case,
    expected: &mut Option<Value>,
    args: &[&str],
) -> Result<[Sample; 2]> {
    let server = Server::local_with_args(store, exe, args)?;
    let conn = &server.conns[0];
    let job = Job::select(case.query.clone());
    let mut pair = [Sample::default(); 2];
    for sample in &mut pair {
        let before = conn.counters()?;
        let (reply, stats) = measure::measure(&server.pids, false, || conn.send(&job))?;
        let io = conn.delta(&before)?;
        let actual = bindings(&reply.data, case.rows)?;
        // Synthetic answers come from the generator. For a private replay
        // the first base response is the multiset oracle for both builds.
        ensure!(
            expected.get_or_insert_with(|| actual.clone()) == &actual,
            "binding mismatch"
        );
        *sample = Sample {
            ms: field(&reply.stats, "us")? as f64 / 1000.0,
            rss_mib: field(&stats["resources"]["s3graph"], "rss")? as f64 / MIB,
            reads: field(&io, "rdf_reads")? as f64,
            storage_bytes: field(&io, "storage_read_bytes")? as f64,
        };
    }
    server.close()?;
    Ok(pair)
}

pub fn run(opts: Options) -> Result<()> {
    let mut output = opts.samples.as_deref().map(create).transpose()?;
    let stage = TempDir::new()?;
    let cases = fixture::prepare(stage.path(), opts.private_input.as_deref())?;
    if opts.reuse_matrix {
        return reuse::run(
            &opts,
            stage.path(),
            &cases,
            output.as_mut().context("missing --samples")?,
        );
    }
    let executables = [&opts.base, &opts.candidate];
    let stores = [
        Store::new(Engine::Disk, None)?,
        Store::new(Engine::Disk, None)?,
    ];
    let mut disk = [0.; 2];
    for i in 0..2 {
        disk[i] = load(&stores[i], executables[i], stage.path())?;
    }
    let mut report = format!(
        "## Jurij bench\n\n{} quads, 16,404 named graphs. {PAIRS} pairs per query, local HTTP and disk. Lower is better.\n\n| Metric | Base | Candidate | Change | Gate |\n|---|---:|---:|---:|---|\n",
        fixture::TOTAL
    );
    let mut failed = gate::compare(&mut report, "Allocated MiB", Metric::Bytes, [disk; PAIRS])?;
    if let Some(out) = &mut output {
        emit(out, &json!({"disk_mib":disk}))?;
    }
    for case in cases {
        let mut expected = case
            .expected
            .as_ref()
            .map(|v| bindings(&serde_json::to_vec(v)?, case.rows))
            .transpose()?;
        let mut results = [[[Sample::default(); 2]; 2]; PAIRS];
        for (round, both) in results.iter_mut().enumerate() {
            for engine in [round % 2, 1 - round % 2] {
                both[engine] = pair(
                    &stores[engine],
                    executables[engine],
                    &case,
                    &mut expected,
                    &[],
                )
                .with_context(|| format!("{} pair {}, engine {engine}", case.name, round + 1))?;
            }
            if let Some(out) = &mut output {
                emit(
                    out,
                    &json!({"case":case.name,"round":round+1,"base":both[0],"candidate":both[1]}),
                )?;
            }
        }
        for (phase, label) in ["first", "repeat"].iter().enumerate() {
            let samples = results.map(|both| both.map(|one| one[phase]));
            for (name, metric, values) in [
                ("ms", Metric::Time, samples.map(|p| p.map(|v| v.ms))),
                (
                    "RSS MiB",
                    Metric::Memory,
                    samples.map(|p| p.map(|v| v.rss_mib)),
                ),
                (
                    "RDF reads",
                    Metric::Reads,
                    samples.map(|p| p.map(|v| v.reads)),
                ),
                (
                    "read bytes",
                    Metric::Bytes,
                    samples.map(|p| p.map(|v| v.storage_bytes)),
                ),
            ] {
                failed |= gate::compare(
                    &mut report,
                    &format!("{} {label} {name}", case.name),
                    metric,
                    values,
                )?;
            }
        }
    }
    writeln!(
        report,
        "\nAll {} query responses matched. Time and RSS require both a median regression and at least five slower pairs above tolerance. I/O is checked on every pair.",
        PAIRS * 3 * 4
    )?;
    print!("{report}");
    if let Some(file) = env::var_os("GITHUB_STEP_SUMMARY") {
        fs::OpenOptions::new()
            .append(true)
            .open(file)?
            .write_all(report.as_bytes())?;
    }
    ensure!(!failed, "Jurij benchmark regression, see the job summary");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindings_preserve_multiplicity_and_ignore_row_order() -> Result<()> {
        let a = json!({"s":{"type":"uri","value":"urn:a"}});
        let b = json!({"s":{"type":"uri","value":"urn:b"}});
        let digest = |rows: Value| -> Result<Value> {
            bindings(
                &serde_json::to_vec(&json!({"head":{"vars":["s"]},"results":{"bindings":rows}}))?,
                3,
            )
        };
        assert_eq!(digest(json!([a, b, a]))?, digest(json!([b, a, a]))?);
        assert_ne!(digest(json!([a, b, a]))?, digest(json!([a, b, b]))?);
        assert!(digest(json!([a, b])).is_err());
        Ok(())
    }
}
