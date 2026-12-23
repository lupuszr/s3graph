//! Small reproducible CI run through the same code as the long benchmark.
#[path = "../benches/concurrency.rs"]
mod stress;
use anyhow::Result;
use clap::Parser;

#[test]
fn concurrent_clients_account_for_every_request() -> Result<()> {
    let args = stress::Args::try_parse_from([
        "concurrency",
        "smoke",
        "--clients",
        "4",
        "--namespaces",
        "2",
        "--trials",
        "40",
        "--cancel-ms",
        "0",
        "--seconds",
        "60",
        "--rss-mib",
        "0",
    ])?;
    let report = stress::run(args)?;
    assert_eq!(report["verified"], true);
    assert_eq!(report["ok"], 40);
    assert_eq!(report["failed"], 0);
    assert_eq!(report["unfinished"], 0);
    assert!(report["final_namespaces"].as_u64().unwrap() >= 2);
    Ok(())
}
