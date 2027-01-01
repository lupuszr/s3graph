#!/usr/bin/env bash
# Run in a fresh Linux staging directory containing the files in PATHS.md.
set -euo pipefail
umask 077
mkdir -p runs
run() {
  local f=$1 store=$2 width=$3 round=$4 batch=1024
  local stem="runs/$f-$store-path-$width-$round"
  if [[ -e $stem.ok ]]; then return; fi
  if [[ $width == 10000 ]]; then batch=1000; fi
  echo "$(date +%T) start $stem"
  if [[ $f == original ]]; then cp baseline s3graph; else cp optimized s3graph; fi
  if timeout -k 40 540 env S3GRAPH_BENCH_PATHS="$f" GRAPH_HTTP_COUNTERS=1 \
    GRAPH_HTTP_QUERY_TIMEOUT_MS=90000 bash graph-http.sh sg "$store" path "$width" "$batch" \
    > "$stem.jsonl" 2> "$stem.log"; then
    touch "$stem.ok"
    echo "$(date +%T) ok $stem"
  else
    tail -10 "$stem.log"
    echo "Failed $stem" >&2
    exit 1
  fi
}
if [[ $# -gt 0 ]]; then run "$@"; exit; fi
sha256sum baseline optimized
for store in rustfs disk; do
  run original "$store" 256 1
  run original "$store" 10000 1
done
for f in d abcd; do run "$f" rustfs 10000 1; done
for f in abcd d; do run "$f" disk 10000 1; done
for r in 1 2 3; do
  for store in rustfs disk; do
    case $r in
      1) order='a b c d abcd';;
      2) order='abcd d c b a original';;
      3) order='c original d b abcd a';;
    esac
    for f in $order; do run "$f" "$store" 256 "$r"; done
  done
done
for f in a b c; do run "$f" rustfs 10000 1; done
for f in abcd d; do run "$f" rustfs 10000 2; done
for f in d abcd; do run "$f" rustfs 10000 3; done
# Production combination with the original writer format.
for r in 1 2 3; do
  run acd rustfs 10000 "$r"
  run acd rustfs 256 "$r"
done
