#!/usr/bin/env bash
# Keep diagnostic logging and test-only SPARQL casts out of the normal build.
set -euo pipefail
umask 077
if [[ $# != 2 ]]; then
  echo "Usage: bash run.sh FROZEN_EVALUATION_DIRECTORY NEW_OUTPUT_DIRECTORY" >&2
  exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
input=$(cd "$1" && pwd)
mkdir "$2"
out=$(cd "$2" && pwd)
temp=$(mktemp -d "$out/scratch.XXXXXXXX")
trap 'rm -rf "$temp"' EXIT
mkdir -p "$temp/code/benches" "$temp/bench"
for entry in data filters english.json frontier.jsonl.gz qald-test.json seeds.jsonl vec ontology.nt; do
  test -e "$input/$entry" || { echo "Missing $input/$entry" >&2; exit 1; }
  ln -s "$input/$entry" "$temp/bench/$entry"
done
cd "$root"
cp -R Cargo.toml Cargo.lock LICENSE README.md vendor src examples tests "$temp/code/"
cp benches/*.rs "$temp/code/benches/"
cp -R benches/{concurrency,support,fixtures} "$temp/code/benches/"
cd "$temp/code"
patch -s -p1 < "$here/trace.patch"
cp "$here/losses.rs" examples/public_kb/losses.rs
export CARGO_TARGET_DIR="$temp/target" CARGO_INCREMENTAL=0
export PUBLIC_KB_BIN="$CARGO_TARGET_DIR/release/examples/public_kb"
cargo fmt --all --check
cargo build --locked --release --example public_kb
cargo clippy --locked --release --example public_kb -- -D warnings
cargo test --locked --release --example public_kb
bash "$root/benches/bekko/fit/replay.sh" --rewards "$temp/bench" observed \
  >"$temp/replay.log" 2>"$temp/trace.log" || { tail -c 1400 "$temp/trace.log" >&2; exit 1; }
"$PUBLIC_KB_BIN" "$temp/bench" loss-audit "$temp/trace.log"
node "$here/analyze.mjs" "$temp/bench" "$temp/trace.log" \
  "$root/evidence/bekko-rewards/questions.csv.gz" "$out"
