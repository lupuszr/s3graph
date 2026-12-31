# Fixed-length path experiment

[Results](../../../evidence/graph-paths/README.md) · [Physical plan](../../../HYPERGRAPH.md#fixed-length-paths) · [Wire format](../../../FORMAT.md#join-statistics)

Run on a disposable Linux ARM64 machine with Bash, GNU coreutils, OpenSSL,
curl with AWS SigV4, Rust 1.93, and Node.js 22 or later. Use local loopback
and empty data directories. No credentials for a running service are needed.
This suite reuses the same generator, HTTP client, server restart, response
checks and process sampler as the [property graph comparison](README.md).
The shell scripts expect an empty staging directory and replace its local
`s3graph` executable on each run.

## Controls

| Mask | Only change enabled |
|---|---|
| original | Unmodified server from the commit below |
| a | Give existential nodes in a plain projected BGP fresh variables |
| b | Collect statistics in one-page sections and choose the narrowest supported table width |
| c | Charge unknown sections at full cardinality instead of declining after one page |
| d | Batch a broad anchored walk by depth, with exact counts per endpoint |
| abcd | Enable all four |
| acd | A+C+D, matching the normal build with the original writer format |

The Cargo feature `bench-paths` allows the process-wide environment
variable `S3GRAPH_BENCH_PATHS`. It accepts lower-case letters in any
combination. An absent variable enables all four in this build. The empty
string disables all four for debugging. The reference series uses a
separately built original binary. Set the same mask when loading and
reading a trial. An ordinary build ignores this variable. It uses A, C and
D with the default Hypergraph planner. To enable B outside this experiment
build with `--features compact-path-stats`. All builds read both widths.

## Reproduction

Run from the repository root. Put the Linux RustFS executable specified in
[the HTTP instructions](../GRAPH_HTTP.md) at the path in `RUSTFS_BIN`.
The example builds from source on the test machine. The archived series
cross-compiled the two release binaries from macOS with Rust 1.93.0,
cargo-zigbuild 0.25.1, Zig 0.14.1 and Ubuntu's OpenSSL for ARM64.

```sh
set -eu
STAGE=$(mktemp -d)
OLD=$(mktemp -d)
git archive 88f24c19c9a5dae68e176e9dc269468546c69a9c | tar xf - -C "$OLD"
export CARGO_TARGET_DIR="$STAGE/build"
cargo build --release --locked --manifest-path "$OLD/Cargo.toml" --bin s3graph
cp "$CARGO_TARGET_DIR/release/s3graph" "$STAGE/baseline"
cargo build --release --locked --features bench-paths --bin s3graph
cp "$CARGO_TARGET_DIR/release/s3graph" "$STAGE/optimized"
cargo build --release --locked --manifest-path benches/native/Cargo.toml --example graph_http
cp "$CARGO_TARGET_DIR/release/examples/graph_http" benches/native/graph-http.sh \
   benches/native/property/{paths.sh,paths.mjs,path-plans.sh,path-plans.mjs} "$STAGE/"
cp "$RUSTFS_BIN" "$STAGE/rustfs"
cd "$STAGE"
bash paths.sh
node paths.mjs runs report
bash path-plans.sh
node path-plans.mjs runs report
```

Each completed trial has an `.ok` marker. Re-running the script resumes
those that did not finish. Keep separate staging directories for different
builds. To run one case use, for example, `bash paths.sh abcd rustfs 10000 1`.
The numeric arguments are the width and the independent run number. A
width of 10,000 produces 200,000 edges, loaded in 200 batches of 1,000.
A width of 256 produces 5,120 edges in five batches of 1,024.

The CLI controls use fresh disk stores at width 256, then width 10,000 for the reference and combined builds. They test
five hops in both a slash sequence and an explicit chain of variables.
They also exercise A+B and A+C so that the two independent constraints
on the general planner are visible. Their CLI time is excluded from the
HTTP comparison.
