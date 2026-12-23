#!/bin/sh
set -eu
for mode in hash default; do
    set --
    if [ "$mode" = hash ]; then set -- --no-default-features; fi
    cargo build --locked --release --manifest-path "$HARNESS/Cargo.toml" --features trace --bin trace-lubm "$@"
    "$CARGO_TARGET_DIR/release/trace-lubm" queries/q*.rq > "trace-$mode.jsonl"
done
