//! Offline build on a verified local mirror. Replays only read the resulting
//! filter files and never replace the measured storage with this mirror.
use super::*;
use rayon::prelude::*;
use s3graph::writer::Anchor;
use std::{io::Write, time::Instant};

pub fn build() -> Result<()> {
    let now = Instant::now();
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let rd = shortlist::index::open(&anchor)?;
    let n = rd.catalog.segment_count();
    let workers = rayon::current_num_threads().min(3);
    fs::create_dir("filters")?;
    let mut out = fs::File::create_new("filters/pins")?;
    writeln!(out, "{}", anchor.sha256)?;
    let mut rows = 0;
    let mut bytes = 0;
    let mut scratch = 0;
    for first in (0..n).step_by(workers * 8) {
        let end = (first + workers * 8).min(n);
        let parts = (0..workers)
            .into_par_iter()
            .map(|w| -> Result<_> {
                let mut rd = shortlist::index::open(&anchor)?;
                rd.set_cache_mib(16)?;
                let mut parts = vec![];
                for i in (first + w..end).step_by(workers) {
                    rd.replay();
                    for (j, s) in rd.catalog.sections(i).enumerate() {
                        let before = rd.stats.borrow().bytes;
                        let (data, pin) = rd
                            .section(i, s)
                            .section_filters()
                            .with_context(|| format!("filter {i}/{j}"))?
                            .scratch();
                        fs::write(format!("filters/{i}-{j}"), &data)?;
                        parts.push((
                            i,
                            j,
                            hex::encode(pin),
                            s.triples,
                            data.len(),
                            rd.stats.borrow().bytes - before,
                        ));
                    }
                }
                Ok(parts)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut parts = parts.into_iter().flatten().collect::<Vec<_>>();
        parts.sort_unstable();
        for (i, j, pin, count, len, read) in parts {
            writeln!(out, "{i} {j} {pin}")?;
            rows += count;
            bytes += read;
            scratch += len;
        }
        eprintln!(
            "filters {end}/{n} rows={rows} {:.2}s",
            now.elapsed().as_secs_f64()
        );
    }
    out.sync_all()?;
    fs::write(
        "filters/build.json",
        serde_json::to_vec_pretty(&serde_json::json!({
            "catalog":anchor.sha256,"rows":rows,"local_bytes":bytes,"scratch_bytes":scratch,
            "elapsed_s":now.elapsed().as_secs_f64(),"workers":workers
        }))?,
    )?;
    Ok(())
}
