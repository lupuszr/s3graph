use crate::real;
// Compare bounded hash and ordered maps with the same inputs and scoring.
use anyhow::{Result, ensure};
use s3graph::{dict::*, prepare};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    time::Instant,
};
pub fn run(dir: &Path, map: &str) -> Result<()> {
    let tree = map == "tree";
    ensure!(tree || map == "hash");
    macro_rules! run {
        ($map:expr,$path:expr) => {{
            let mut counts = $map;
            let mut peak = 0;
            let mut bytes = 0;
            let mut peak_bytes = 0;
            let start = Instant::now();
            for (i, t) in prepare::terms($path)?.enumerate() {
                let t = t?;
                let p = namespace(t.as_bytes());
                if p.is_empty() || p.len() > MAX_PREFIX_BYTES {
                    continue;
                }
                if let Some((n, _)) = counts.get_mut(p) {
                    *n += 1;
                    continue;
                }
                counts.insert(p.to_vec(), (1, i));
                bytes += p.len();
                peak = peak.max(counts.len());
                peak_bytes = peak_bytes.max(bytes);
                if counts.len() > MAX_CANDIDATES {
                    counts.retain(|k, (n, _)| {
                        *n -= 1;
                        if *n == 0 {
                            bytes -= k.len()
                        }
                        *n > 0
                    })
                }
            }
            let mut scored: Vec<_> = counts
                .into_iter()
                .filter_map(|(p, (n, i))| {
                    let score = (n as i64 - 1) * p.len() as i64 - n as i64 - 2;
                    (score > 0).then_some((-score, i, p))
                })
                .collect();
            scored.sort_unstable();
            let table: Vec<_> = scored.into_iter().take(63).map(|x| x.2).collect();
            (
                start.elapsed().as_secs_f64() * 1000.,
                peak,
                peak_bytes,
                table,
            )
        }};
    }
    for (name, _, _) in real::REAL {
        let p = dir.join(name);
        let (ms, peak, key_bytes, t) = if tree {
            run!(BTreeMap::<Vec<u8>, (usize, usize)>::new(), &p)
        } else {
            run!(HashMap::<Vec<u8>, (usize, usize)>::new(), &p)
        };
        println!(
            "{}",
            serde_json::json!({"graph":name,"map":map,"ms":ms,"peak_keys":peak,"peak_key_bytes":key_bytes,"prefixes":t.len(),"prefix_bytes":t.iter().map(|s|s.len()+2).sum::<usize>(),"sha256":hex::encode(Sha256::digest(serde_json::to_vec(&t)?)),"rss":crate::rss()})
        )
    }
    Ok(())
}
