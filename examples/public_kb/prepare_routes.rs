//! Build the shared exact directory once, outside the timed query loops.
use super::*;
use std::path::PathBuf;

pub fn run(out: PathBuf, filters_only: bool, no_predicate_index: bool) -> Result<()> {
    fs::create_dir_all(&out)?;
    let start = Instant::now();
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let rd = reader(&anchor, false)?;
    let (bank, report) = ready_ibf::cached(&rd, &anchor, &out)?;
    println!("{report}");
    if filters_only {
        return Ok(());
    }
    let hash = prepare_entities(&out, &anchor, &bank, report, start)?;
    if !no_predicate_index {
        prepare_inventory(&out.join("routes.bin"), &hash, &anchor)?;
    }
    Ok(())
}

fn prepare_entities(
    out: &Path,
    anchor: &Anchor,
    bank: &Arc<Interleaved>,
    report: serde_json::Value,
    start: Instant,
) -> Result<String> {
    let hash = digest(Path::new(INPUT))?;
    let manifest = out.join("manifest.json");
    if manifest.try_exists()? {
        let info: serde_json::Value = serde_json::from_reader(File::open(&manifest)?)?;
        ensure!(
            info["catalog"] == anchor.sha256
                && info["frontier"] == hash
                && info["seeds"] == digest(Path::new(OUTPUT))?,
            "different snapshot or endpoint inputs; use a new output directory"
        );
        let file = out.join("routes.bin");
        let pin = digest(&file)?;
        ensure!(info["digest"] == pin, "invalid saved routes");
        eprintln!(
            "reused verified routes in {:.3}s",
            start.elapsed().as_secs_f64()
        );
        return Ok(pin);
    }
    eprintln!(
        "role filters verified in {:.3}s",
        start.elapsed().as_secs_f64()
    );
    let (idx, mut info) = cost::build_routes(anchor, &hash, bank, None)?;
    let p = out.join("routes.bin");
    let mut file = File::create_new(&p)?;
    file.write_all(&idx.prepared_bytes()?)?;
    file.sync_all()?;
    info["ibf"] = report;
    info["catalog"] = json!(anchor.sha256);
    info["seeds"] = json!(digest(Path::new(OUTPUT))?);
    info["frontier"] = json!(hash);
    let pin = digest(&p)?;
    info["digest"] = json!(pin);
    info["seconds"] = json!(start.elapsed().as_secs_f64());
    info["bytes"] = json!(file.metadata()?.len());
    fs::write(out.join("manifest.json"), serde_json::to_vec_pretty(&info)?)?;
    eprintln!(
        "verified routes {} terms {} postings in {}s",
        info["terms"], info["postings"], info["seconds"]
    );
    Ok(pin)
}

fn inventory_dir(routes: &Path, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid route digest"
    );
    Ok(routes
        .parent()
        .context("missing routes directory")?
        .join(format!("predicates-{}", hash.to_ascii_lowercase())))
}

/// An absent directory is a legacy cache miss. Once published, both files
/// must be intact. EntityIndex::attach_predicates validates the bytes on load.
pub(super) fn cached_predicates(
    routes: &Path,
    hash: &str,
    anchor: &Anchor,
) -> Result<Option<(PathBuf, String)>> {
    let dir = inventory_dir(routes, hash)?;
    if !dir.try_exists()? {
        return Ok(None);
    }
    #[derive(Deserialize)]
    struct Receipt {
        catalog: String,
        routes: String,
        digest: String,
        bytes: u64,
    }
    let info: Receipt = serde_json::from_reader(File::open(dir.join("build.json"))?)?;
    let file = dir.join("pred.bin");
    ensure!(
        info.catalog == anchor.sha256 && info.routes.eq_ignore_ascii_case(hash),
        "predicate directory belongs to another catalog or route table"
    );
    ensure!(
        info.bytes == fs::metadata(&file)?.len(),
        "predicate file size mismatch"
    );
    Ok(Some((file, info.digest)))
}

fn prepare_inventory(routes: &Path, hash: &str, anchor: &Anchor) -> Result<()> {
    let reuse = || -> Result<bool> {
        if let Some((file, pin)) = cached_predicates(routes, hash, anchor)? {
            ensure!(digest(&file)? == pin, "invalid saved predicates");
            eprintln!("reused verified predicates {}", file.display());
            return Ok(true);
        }
        Ok(false)
    };
    if reuse()? {
        return Ok(());
    }
    let dir = inventory_dir(routes, hash)?;
    let parent = dir.parent().context("missing routes directory")?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join("predicates.lock"))?;
    lock.lock()?;
    if reuse()? {
        return Ok(());
    }
    // Publish one complete pair. Concurrent replays can use the ordinary
    // route path while a new inventory is still being built.
    let tmp = tempfile::tempdir_in(parent)?;
    let info = build_predicates(routes, &tmp.path().join("pred.bin"), hash, anchor)?;
    let mut receipt = File::create_new(tmp.path().join("build.json"))?;
    serde_json::to_writer(&mut receipt, &info)?;
    receipt.sync_all()?;
    #[cfg(unix)]
    File::open(tmp.path())?.sync_all()?;
    fs::rename(tmp.path(), &dir)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    eprintln!(
        "prepared predicates {} bytes in {}s",
        info["bytes"], info["seconds"]
    );
    Ok(())
}

pub fn predicates(routes: PathBuf, output: PathBuf, routes_sha256: String) -> Result<()> {
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    println!(
        "{}",
        build_predicates(&routes, &output, &routes_sha256, &anchor)?
    );
    Ok(())
}

fn build_predicates(
    routes: &Path,
    output: &Path,
    routes_sha256: &str,
    anchor: &Anchor,
) -> Result<serde_json::Value> {
    let now = Instant::now();
    let mut rd = reader(anchor, false)?;
    rd.set_read_limits(ReadLimits {
        reads: 8_000_000,
        bytes: 128 << 30,
        decoded: 512 << 30,
        seconds: 14400,
    });
    let budget = 512 << 20;
    ensure!(
        fs::metadata(routes)?.len() <= budget as u64,
        "oversized routes"
    );
    let pin = hex::decode(routes_sha256)?
        .try_into()
        .ok()
        .context("bad route digest")?;
    let idx = s3graph::reader::EntityIndex::from_prepared(&rd, &fs::read(routes)?, pin, budget)?;
    ensure!(!output.try_exists()?, "output already exists");
    let bytes = idx.prepare_predicates(&rd, budget, |n, total| {
        eprintln!("scanned {n}/{total} in {:.2}s", now.elapsed().as_secs_f64());
    })?;
    let mut tmp = tempfile::NamedTempFile::new_in(output.parent().context("missing directory")?)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(output)?;
    let hash = digest(output)?;
    Ok(
        json!({"catalog":anchor.sha256,"routes":routes_sha256,"digest":hash,"bytes":bytes.len(),"entities":idx.terms(),"postings":idx.postings(),"io":rd.metrics(),"seconds":now.elapsed().as_secs_f64()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_published_and_invalid_predicate_directories() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let routes = tmp.path().join("routes.bin");
        let hash = "ab".repeat(32);
        let anchor = Anchor {
            bytes: 12,
            sha256: "cd".repeat(32),
        };
        assert!(cached_predicates(&routes, &hash, &anchor)?.is_none());
        assert!(cached_predicates(&routes, "../invalid", &anchor).is_err());

        let dir = inventory_dir(&routes, &hash)?;
        fs::create_dir(&dir)?;
        let data = dir.join("pred.bin");
        fs::write(&data, b"bytes")?;
        assert!(cached_predicates(&routes, &hash, &anchor).is_err());
        let pin = digest(&data)?;
        let receipt = |catalog: &str, routes: &str| {
            fs::write(
                dir.join("build.json"),
                json!({
                    "catalog":catalog,"routes":routes,"digest":pin,"bytes":5
                })
                .to_string(),
            )
        };
        receipt("different catalog", &hash)?;
        assert!(cached_predicates(&routes, &hash, &anchor).is_err());
        receipt(&anchor.sha256, "different entities")?;
        assert!(cached_predicates(&routes, &hash, &anchor).is_err());
        receipt(&anchor.sha256, &hash)?;
        assert_eq!(
            cached_predicates(&routes, &hash.to_uppercase(), &anchor)?,
            Some((data.clone(), pin.clone()))
        );
        prepare_inventory(&routes, &hash, &anchor)?;
        assert!(!tmp.path().join("predicates.lock").exists());
        fs::write(&data, b"wrong")?;
        assert!(prepare_inventory(&routes, &hash, &anchor).is_err());
        fs::remove_file(&data)?;
        assert!(cached_predicates(&routes, &hash, &anchor).is_err());
        Ok(())
    }
}
