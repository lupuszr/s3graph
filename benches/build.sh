#!/bin/sh
# Keep the two optimized benchmark executables separate.
set -eu
mkdir -p "$1"
out=$1
compile_benchmark() {
  name=$1
  shift
  cargo bench --locked --bench s3graph --no-run "$@" >"$out/$name.log" 2>&1 || { cat "$out/$name.log" >&2; exit 1; }
  path=$(sed -n 's/.*Executable benches\/s3graph.rs (\(.*\))$/\1/p' "$out/$name.log" | tail -1)
  test -x "$path"
  cp "$path" "$out/$name"
}
compile_benchmark lateral
compile_benchmark hash --no-default-features
