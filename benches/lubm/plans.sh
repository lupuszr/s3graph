#!/bin/sh
set -eu
cargo build --release --locked --manifest-path "$HARNESS/Cargo.toml" --features s3graph --bin sg-lubm
cp "$CARGO_TARGET_DIR/release/sg-lubm" default-lubm
cargo build --release --locked --manifest-path "$HARNESS/Cargo.toml" --features s3graph --no-default-features --bin sg-lubm
cp "$CARGO_TARGET_DIR/release/sg-lubm" hash-lubm
cargo build --release --locked --manifest-path "$HARNESS/Cargo.toml" --features s3graph --bin sg-lubm
runner=${BENCH_RUN:-$CARGO_TARGET_DIR/release/bench-run}
if [ "${1:-}" = "--all" ]; then
    set -- runs.jsonl --arms s3graph,lateral,hash,oxigraph,blazegraph --series pair,session
else
    set -- plans.jsonl --arms lateral,hash --series session
fi
"$runner" embedded planner . "$@" --trials 5
"$runner" report "$1" --html "$1.html"
