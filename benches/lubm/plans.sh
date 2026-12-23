#!/bin/sh
set -eu
cargo build --release --locked --manifest-path "$HARNESS/Cargo.toml" --features s3graph --bin sg-lubm
cp "$CARGO_TARGET_DIR/release/sg-lubm" default-lubm
cargo build --release --locked --manifest-path "$HARNESS/Cargo.toml" --features s3graph --no-default-features --bin sg-lubm
cp "$CARGO_TARGET_DIR/release/sg-lubm" hash-lubm
cargo build --release --locked --manifest-path "$HARNESS/Cargo.toml" --features s3graph --bin sg-lubm
if [ "${1:-}" = "--all" ]; then
    "$PYTHON" -B "$HARNESS/run.py" --plans > runs.jsonl
    "$PYTHON" -B "$HARNESS/report.py" --plans
else
    "$PYTHON" -B "$HARNESS/plans.py" > plans.jsonl
fi
