#!/bin/bash
# Replay the pinned full English 2016-10 snapshot on an isolated local RustFS.
# OUT must be new, on the same filesystem as SNAPSHOT, with room for staging.
set -euo pipefail
umask 077
: "${S3GRAPH:?path to s3graph}" "${BENCH_RUN:?path to bench-run}" "${RUSTFS_BIN:?path to RustFS}"
test "$#" = 3 || { echo "usage: $0 SNAPSHOT QUERIES OUT" >&2; exit 2; }
src=$1
queries=$2
out=$3
manifest=$(cd "$(dirname "$0")" && pwd)/qald9-sparql.sha256
checksum() {
    if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}
for exe in "$S3GRAPH" "$BENCH_RUN" "$RUSTFS_BIN"; do test -x "$exe"; done
(cd "$src" && echo '3e303c263a8e327c7996580ab6694609d4c056ea5056c2b790f3f0443fbbc111  catalog.z' | checksum -c -)
(cd "$queries" && set -- *.rq && test "$#" -eq 150 && checksum -c "$manifest" >/dev/null)
mkdir "$out"
out=$(cd "$out" && pwd)
mkdir "$out/tmp"
export TMPDIR="$out/tmp"
time "$S3GRAPH" reindex-ibf "$src" "$out/indexed" > "$out/build.json"
wc -c "$out/indexed/catalog.z" "$out/indexed/ibf.bin"
# A worker validates all successful answers, even when another run hits a budget.
"$BENCH_RUN" ibf "$out/indexed" "$queries" "$out/paired.jsonl" --rustfs "$RUSTFS_BIN" \
    --adaptive --union --record-errors --rounds "${ROUNDS:-2}" --progress
tail -n 1 "$out/paired.jsonl"
