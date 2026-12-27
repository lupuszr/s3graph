#!/usr/bin/env bash
# Reproduce the QA decisions without running the neural models.
set -euo pipefail
if [[ $# -lt 2 || $# -gt 3 || ( $# == 3 && $3 != --rustfs ) || -z $2 ]]; then
  echo "Usage: bash replay.sh PREPARED_DIRECTORY NEW_NAME [--rustfs]" >&2
  exit 2
fi
root=$(cd "$(dirname "$0")/../.." && pwd)
input=$(cd "$1" && pwd)
destination=$2
shift 2
bin=${PUBLIC_KB_BIN:-$root/target/release/examples/public_kb}
logs="$root/evidence/bekko"
weights="$root/evidence/policy/model.json"
mkdir "$input/$destination"
run() {
  local output="$destination/$1"
  shift
  "$bin" "$input" policy-replay "$weights" vec "$output" \
    --arm rank --max-probes 64 --predicates "$@"
  "$bin" "$input" grade-live qald-test.json "$output/rows.jsonl" "$output/graded"
  printf '%s\n' "$output"
  cat "$input/$output/graded/summary.json"
}
run rank "$@"
for mode in inspect narrow contextual plain context; do
  flags=(--choice-only --explore backtrack --on-defer inspect)
  case "$mode" in
    narrow|contextual) flags+=(--facts "$mode" --fact-limit 16 --fact-probes 1) ;;
    plain|context) flags+=(--tools "$mode") ;;
  esac
  run "tev-$mode" "${flags[@]}" --decisions "$root/evidence/zipper-tools/$mode.jsonl" "$@"
  for size in 17 68; do
    run "$size-$mode" "${flags[@]}" --decisions "$logs/$size-$mode.jsonl" "$@"
  done
done
