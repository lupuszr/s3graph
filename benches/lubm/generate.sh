#!/bin/sh
# Run in a fresh workspace. UBA and SPARQ_SUITE point to unmodified checkouts.
set -eu
export UNIVERSITIES=${UNIVERSITIES:-1}
case "$UNIVERSITIES" in
    1|10) ;;
    *) echo "Expected UNIVERSITIES=1 or 10" >&2; exit 2 ;;
esac
test "$(git -C "$UBA" rev-parse HEAD)" = 05c3f3a30b8d1872faad8a40e29b8e81daa15894
test "$(git -C "$SPARQ_SUITE" rev-parse HEAD)" = 672aa2790faf36c210160c90de8afb63de3f1b5b
test -z "$(git -C "$UBA" status --short -- src univ-bench.owl)"
test -z "$(git -C "$SPARQ_SUITE" status --short -- bench/lubm)"
mkdir generated queries
cp "$SPARQ_SUITE"/bench/lubm/queries-*/*.rq queries/
cp "$SPARQ_SUITE"/bench/lubm/expected-rows.tsv queries/
javac -nowarn -d generated "$UBA"/src/main/java/edu/lehigh/swat/bench/uba/*.java
(
  cd generated
  java -cp . edu.lehigh.swat.bench.uba.Generator -univ "$UNIVERSITIES" -seed 0 -index 0 \
    -onto http://swat.cse.lehigh.edu/onto/univ-bench.owl > generator.log
)
"${BENCH_RUN:-$CARGO_TARGET_DIR/release/bench-run}" fixture . --universities "$UNIVERSITIES" --materialize --oracle
