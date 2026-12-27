#!/usr/bin/env bash
# Replay the trained policies on the original frozen inputs. No model required.
set -euo pipefail
modes=(base choice noul both)
logs=bekko-fit
if [[ ${1:-} == --walks ]]; then
  shift
  logs=bekko-walks
  modes+=(sim matched joint)
elif [[ ${1:-} == --rewards ]]; then
  shift
  logs=bekko-rewards
  modes=(base matched best actual cost joint)
fi
if [[ $# -lt 2 || $# -gt 3 || ( $# == 3 && $3 != --rustfs ) || -z $2 ]]; then
  echo "Usage: bash replay.sh [--walks|--rewards] PREPARED_DIRECTORY NEW_NAME [--rustfs]" >&2
  exit 2
fi
root=$(cd "$(dirname "$0")/../../.." && pwd)
input=$(cd "$1" && pwd)
destination=$2
shift 2
bin=${PUBLIC_KB_BIN:-$root/target/release/examples/public_kb}
mkdir "$input/$destination"
for mode in "${modes[@]}"; do
  case "$logs/$mode" in
    */base) decisions="$root/evidence/bekko/17-plain.jsonl" ;;
    */sim) decisions="$root/evidence/bekko-fit/both.jsonl" ;;
    */matched|bekko-walks/joint) decisions="$root/evidence/bekko-walks/matched/$mode.jsonl" ;;
    *) decisions="$root/evidence/$logs/$mode.jsonl" ;;
  esac
  output="$destination/$mode"
  "$bin" "$input" policy-replay "$root/evidence/policy/model.json" vec "$output" \
    --arm rank --max-probes 64 --predicates --choice-only \
    --explore backtrack --on-defer inspect --tools plain --decisions "$decisions" "$@"
  "$bin" "$input" grade-live qald-test.json "$output/rows.jsonl" "$output/graded"
  printf '%s\n' "$output"
  cat "$input/$output/graded/summary.json"
done
