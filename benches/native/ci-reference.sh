#!/usr/bin/env bash
# Weekly comparisons use public fixture generators and pinned worker dependencies.
set -euo pipefail
export HARNESS="$PWD/benches/lubm" BENCH_RUN="$CARGO_TARGET_DIR/release/bench-run"
export UBA="$RUNNER_TEMP/uba" SPARQ_SUITE="$RUNNER_TEMP/sparq" BLAZE_JAR="$RUNNER_TEMP/blazegraph.jar"
out=$GITHUB_WORKSPACE/evidence
mkdir -p "$out"
fetch_commit() {
  git init -q "$2"
  git -C "$2" fetch -q --depth=1 --filter=blob:none "https://github.com/$1.git" "$3"
  git -C "$2" checkout -q --detach FETCH_HEAD
  test "$(git -C "$2" rev-parse HEAD)" = "$3"
}
if ! pkg-config --atleast-version=10.9.1 rocksdb; then
  fetch_commit facebook/rocksdb "$RUNNER_TEMP/rocks" 5fbc1cd5bcf63782675168b98e114151490de6d9
  cmake -S "$RUNNER_TEMP/rocks" -B "$RUNNER_TEMP/rocks/build" \
    -DCMAKE_BUILD_TYPE=Release -DWITH_TESTS=OFF -DWITH_TOOLS=OFF -DWITH_BENCHMARK_TOOLS=OFF \
    -DWITH_GFLAGS=OFF -DUSE_RTTI=ON -DFAIL_ON_WARNINGS=OFF -DROCKSDB_BUILD_SHARED=ON
  cmake --build "$RUNNER_TEMP/rocks/build" --target rocksdb-shared --parallel 3
  export LD_LIBRARY_PATH="$RUNNER_TEMP/rocks/build:${LD_LIBRARY_PATH:-}"
  export PKG_CONFIG_PATH="$RUNNER_TEMP"
  cat > "$RUNNER_TEMP/rocksdb.pc" <<EOF
Name: rocksdb
Description: pinned local RocksDB
Version: 10.9.1
Libs: -L$RUNNER_TEMP/rocks/build -lrocksdb
Cflags: -I$RUNNER_TEMP/rocks/include
EOF
fi
fetch_commit nandana/LUBM-UBA "$UBA" 05c3f3a30b8d1872faad8a40e29b8e81daa15894
fetch_commit sparq-org/sparq "$SPARQ_SUITE" 672aa2790faf36c210160c90de8afb63de3f1b5b
curl --retry 3 --max-time 180 -fsSL https://github.com/blazegraph/database/releases/download/BLAZEGRAPH_2_1_6_RC/blazegraph.jar -o "$BLAZE_JAR"
echo "930c38b5bce7c0ae99701c1f6ef3057c52f3f385d938e1397a3e05561c7df5de  $BLAZE_JAR" | shasum -a 256 -c -
sh benches/native/build.sh --lubm --oxigraph
for n in 1 10; do
  mkdir "$RUNNER_TEMP/lubm-$n"
  (
    cd "$RUNNER_TEMP/lubm-$n"
    UNIVERSITIES=$n sh "$HARNESS/generate.sh"
    "$BENCH_RUN" run lubm "$out/lubm-$n.jsonl" --engines disk,oxigraph,blazegraph --lubm "$PWD" --rounds 3
    "$CARGO_TARGET_DIR/release/s3graph" build snapshot common.nt >sizes.json
    "$BENCH_RUN" embedded planner . "$out/planners-$n.jsonl" \
      --arms stock,adaptive,hypergraph --series session --rss-mib 2048 --trials 3
    "$BENCH_RUN" ibf snapshot queries "$out/ibf-$n.jsonl" --rustfs "$RUNNER_TEMP/rustfs" \
      --rounds 4 --oracle answers.json
  )
done
