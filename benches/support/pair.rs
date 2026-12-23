use crate::{
    fixture,
    minio::{self, LocalS3},
};
use anyhow::{Result, ensure};
use s3graph::{
    query::Answer,
    reader::{Policy, Reader},
    store::{Local, Store},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

pub const REAL_QUERY: &str = include_str!("../fixtures/query.rq");
// Match the reference serializer's row separators and ASCII-only escapes.
fn digest(rows: &[Vec<Option<String>>]) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(b"[");
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            hash.update(b", ")
        }
        hash.update(b"[");
        for (j, v) in row.iter().enumerate() {
            if j > 0 {
                hash.update(b", ")
            }
            for c in serde_json::to_string(v)?.encode_utf16() {
                if c >= 127 {
                    hash.update(format!("\\u{c:04x}"))
                } else {
                    hash.update([c as u8])
                }
            }
        }
        hash.update(b"]");
    }
    hash.update(b"]");
    Ok(hex::encode(hash.finalize()))
}
#[derive(clap::Args)]
pub struct Pair {
    pub dir: PathBuf,
    #[arg(long, default_value_t = s3graph::reader::DEFAULT_CACHE_MIB)]
    pub cache_mib: usize,
    /// An external SELECT with a pinned, independently checked result.
    #[arg(long, requires = "answer_sha256", conflicts_with = "view")]
    pub query_file: Option<PathBuf>,
    #[arg(long, requires = "query_file")]
    pub answer_sha256: Option<String>,
    /// Digest of column names followed by all bindings in exact output order.
    #[arg(long, requires = "query_file", conflicts_with = "second_query")]
    pub ordered_sha256: Option<String>,
    /// Run a different pinned SELECT on the same handle for the second query.
    #[arg(long, requires_all = ["query_file","second_sha256"])]
    pub second_query: Option<PathBuf>,
    #[arg(long, requires = "second_query")]
    pub second_sha256: Option<String>,
    #[arg(long)]
    pub minio: bool,
    #[arg(long, conflicts_with = "minio")]
    pub rustfs: bool,
    #[arg(long)]
    pub copy: bool,
    #[arg(long)]
    pub single: bool,
    #[arg(long)]
    pub graph_index: bool,
    #[arg(long)]
    pub subject_cache: bool,
    #[arg(long)]
    pub prune_optional: bool,
    #[arg(long)]
    pub full: bool,
    #[arg(long,default_value="real",value_parser=["variable","fixed","default","union","real"])]
    pub view: String,
    #[arg(long,default_value="BOMSpread",value_parser=["BOMSpread","BOMSmall","BOMDense"])]
    pub case: String,
    #[arg(long, default_value_t = 1)]
    pub trial: usize,
}
pub fn run(a: Pair) -> Result<()> {
    std::thread::spawn(|| {
        loop {
            if crate::rss() > 256 << 20 {
                eprintln!("RSS over 256 MiB");
                std::process::exit(90)
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let backend = if a.minio {
        "minio"
    } else if a.rustfs {
        "rustfs"
    } else {
        "disk"
    };
    let src: Box<dyn Store> = if a.minio || a.rustfs {
        ensure!(minio::backend()? == backend, "wrong local S3 server");
        Box::new(LocalS3::open(&a.dir)?.s3)
    } else {
        Box::new(Local(a.dir.clone()))
    };
    let anchor = serde_json::from_slice(&fs::read(a.dir.join("pin.json"))?)?;
    let policy = Policy {
        graph_index: a.graph_index,
        single: a.single,
        subject_cache: a.subject_cache,
        prune_optional: a.prune_optional,
        copy: a.copy,
        full: a.full,
        union: a.view == "union",
        ..Default::default()
    };
    let text = if let Some(file) = &a.query_file {
        fs::read_to_string(file)?
    } else if a.view == "real" {
        REAL_QUERY.to_owned()
    } else {
        fixture::query(&a.view, &a.case)
    };
    let second = a
        .second_query
        .as_ref()
        .map(fs::read_to_string)
        .transpose()?;
    let mut runs = vec![];
    let start = Instant::now();
    let mut rd = Reader::open(src, &anchor, policy)?;
    rd.set_cache_mib(a.cache_mib)?;
    let open_ms = start.elapsed().as_secs_f64() * 1000.;
    let open_peak = crate::rss();
    let open_footprint = footprint();
    for phase in ["cold", "warm"] {
        if phase == "warm" {
            rd.replay();
        }
        let (query, expected) = if phase == "warm"
            && let Some(q) = &second
        {
            (q, &a.second_sha256)
        } else {
            (&text, &a.answer_sha256)
        };
        let query_start = Instant::now();
        let result = rd.query(query)?;
        let query_ms = query_start.elapsed().as_secs_f64() * 1000.;
        let ms = query_ms + if phase == "cold" { open_ms } else { 0.0 };
        let stats = rd.metrics();
        let Answer::Select { vars, mut rows } = result else {
            anyhow::bail!("SELECT required")
        };
        if let Some(expected) = &a.ordered_sha256 {
            rows.insert(0, vars.iter().cloned().map(Some).collect());
            ensure!(
                digest(&rows)? == *expected,
                "ordered bindings or projection mismatch"
            );
            rows.remove(0);
        }
        rows.sort();
        let sha = digest(&rows)?;
        if let Some(expected) = expected {
            ensure!(&sha == expected, "unexpected SELECT bindings: {sha}");
        } else if a.view == "real" {
            ensure!(
                vars == ["g", "s", "p", "o"]
                    && rows.len() == 162
                    && sha == "ab756eb4617d95d4ae41163e25eb972f5e8780f143a20feb496ce5178ebd299a",
                "real answer differs: {sha}"
            );
        } else {
            ensure!(
                rows == fixture::expected(&a.view, &a.case),
                "synthetic result mismatch"
            );
            if phase == "cold"
                && !a.single
                && a.case == "BOMSpread"
                && matches!(rd.catalog.segments.len(), 1000 | 10000)
            {
                let big = rd.catalog.segments.len() == 10000;
                let expected = match a.view.as_str() {
                    "default" => 0,
                    "fixed" if a.full || !big => rd.catalog.segments.len() / 10,
                    "fixed" => 204,
                    _ if a.full => rd.catalog.segments.len(),
                    _ if big => 2000,
                    _ => 978,
                };
                ensure!(
                    stats.segments_touched == expected,
                    "expected {expected} segments, got {}",
                    stats.segments_touched
                );
            }
        }
        ensure!(
            phase != "warm" || a.query_file.is_some() || stats.reads == 0,
            "unexpected warm reads: {}",
            stats.reads
        );
        runs.push(serde_json::json!({"phase":phase,"ms":ms,"query_ms":query_ms,"io":stats,"rows":rows.len(),"answer_sha256":sha}));
    }
    let peak = crate::rss();
    ensure!(peak <= 256 << 20);
    if let Some(file) = a.query_file {
        println!(
            "{}",
            serde_json::json!({"graph_index":a.graph_index,"open_peak_bytes":open_peak,"open_footprint_bytes":open_footprint,"ordered_sha256":a.ordered_sha256,"subject_cache":a.subject_cache,"prune_optional":a.prune_optional,"backend":backend,"dataset":a.dir.file_name().and_then(|n|n.to_str()),"minio":a.minio,"second_query":a.second_query.as_ref().and_then(|p|p.file_stem()?.to_str()),"query":file.file_stem().and_then(|s|s.to_str()),"trial":a.trial,"open_ms":open_ms,"peak_bytes":peak,"footprint_bytes":footprint(),"runs":runs,"verified":true})
        );
        return Ok(());
    }
    println!(
        "{}",
        serde_json::json!({"graph_index":a.graph_index,"open_peak_bytes":open_peak,"open_footprint_bytes":open_footprint,"ordered_sha256":a.ordered_sha256,"subject_cache":a.subject_cache,"prune_optional":a.prune_optional,"backend":backend,"dataset":a.dir.file_name().and_then(|n|n.to_str()),"objects":rd.catalog.object_sizes().count(),"segments":rd.catalog.segments.len(),"minio":a.minio,"copy":a.copy,"full":a.full,"single":a.single,"lateral":cfg!(feature="lateral"),"view":a.view,"case":a.case,"trial":a.trial,"runs":runs,"peak_bytes":peak,"verified":true})
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn footprint() -> Option<u64> {
    // SAFETY: the kernel fills a version-matched structure for this process.
    unsafe {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::uninit();
        let status = libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr().cast(),
        );
        (status == 0).then(|| info.assume_init().ri_lifetime_max_phys_footprint)
    }
}
#[cfg(not(target_os = "macos"))]
fn footprint() -> Option<u64> {
    None
}
