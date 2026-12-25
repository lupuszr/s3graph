# LUBM in Rust

The [Rust benchmark runner](../native/README.md) generates a fixed ground
graph, validates the query files and checks a separate SQL oracle. Native
s3graph and Oxigraph workers and the Java Blazegraph worker measure the
same queries in their own processes. Keep published results with the
[original harness](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/lubm).

## Prerequisites

Use the [UBA generator](https://github.com/nandana/LUBM-UBA/tree/05c3f3a30b8d1872faad8a40e29b8e81daa15894)
and [SPARQL files](https://github.com/sparq-org/sparq/tree/672aa2790faf36c210160c90de8afb63de3f1b5b/bench/lubm)
at the revisions below. Have Rust 1.93, OpenJDK 21, clang with libclang,
pkg-config and RocksDB 10.9.1 available. Set LIBCLANG_PATH if needed.
Run from the repository root on a quiet host. Use a fresh directory.
Install the sqlite3 command for the independent reference. Allow space for
the input, scratch database and all indexes at the selected scale.

```sh
set -eu
export HARNESS="$PWD/benches/lubm"
export CARGO_TARGET_DIR="$PWD/target"
export BENCH_RUN="$CARGO_TARGET_DIR/release/bench-run"
sh benches/native/build.sh --lubm --oxigraph
mkdir -p work
mkdir work/lubm-replay
cd work/lubm-replay
export UBA="$PWD/uba" SPARQ_SUITE="$PWD/sparq" BLAZE_JAR="$PWD/blazegraph.jar"
git clone https://github.com/nandana/LUBM-UBA.git "$UBA"
git -C "$UBA" checkout --detach 05c3f3a30b8d1872faad8a40e29b8e81daa15894
git clone --filter=blob:none --sparse https://github.com/sparq-org/sparq.git "$SPARQ_SUITE"
git -C "$SPARQ_SUITE" sparse-checkout set bench/lubm
git -C "$SPARQ_SUITE" checkout --detach 672aa2790faf36c210160c90de8afb63de3f1b5b
curl -fL https://github.com/blazegraph/database/releases/download/BLAZEGRAPH_2_1_6_RC/blazegraph.jar -o "$BLAZE_JAR"
sh "$HARNESS/generate.sh"
sh "$HARNESS/build.sh"
"$BENCH_RUN" embedded planner . results.jsonl --arms default,oxigraph,blazegraph --series session
"$BENCH_RUN" report results.jsonl --html report.html
```

### Ten universities

Reuse the absolute paths exported above in a fresh directory.

```sh
mkdir ten
cd ten
UNIVERSITIES=10 sh "$HARNESS/generate.sh"
sh "$HARNESS/build.sh"
"$BENCH_RUN" embedded planner . ten.jsonl --arms default,oxigraph,blazegraph --series session
```

### Inputs and validation

The Java generator uses seed and index zero. The Rust materializer is
specialized to the pinned UBA generator at scales 1 and 10. [schema.nt](schema.nt)
contains the 780 invariant ground schema triples from the pinned single
university closure computed with rdflib 7.6.0 and owlrl 7.1.4. They are the
lines of [this input](../../evidence/lubm/input.json) whose subjects do not
match `^<http://www\.(Department|University)`. The Rust code parses UBA
RDF/XML, applies the required class, property and restriction consequences
and verifies the entire sorted N-Triples output against the original hash
before accepting it. This specialization only supports those fixed inputs.

The reference path creates a separate SQLite database with unique triples
and translates the 14 pinned BGP files to SQL joins. It checks the projected
columns and sorted binding multisets, including duplicates, against the
[pinned oracle](../../evidence/lubm/answers.json) for the selected scale.
Materialization and SQL run outside all benchmark timers.
`fixture DIR --universities 10` checks existing files without overwriting them.

## Compare join plans

```sh
sh "$HARNESS/plans.sh" --all
"$BENCH_RUN" embedded planner . controls.jsonl --series pair,session,without9 \
  --arms s3graph,hg-base,hg-stats,hg-switch,hypergraph --trials 5
"$BENCH_RUN" fixture . --split ../split-eight --sections 8
"$BENCH_RUN" embedded planner ../split-eight remote.jsonl --series stream \
  --rustfs "$RUSTFS_BIN" --arms default,hypergraph
```

Use `--universities 10` on the split command for a ten-university source.
Add `--by-predicate` to partition by the predicate digest. Each split
retains the original graph and oracle. Use `--minio` instead of `--rustfs`
for the [private local MinIO configuration](../README.md#local-minio-matrix).
The runner stages a separate receipt-scoped prefix, checks the upload by
reading it back, and removes it on exit. `--simulate` applies the remote
cost model to disk reads without contacting a server.

`pair` executes each query twice in its own process. `stream` does the
same through s3graph's streaming interface and records time to first row.
The worker collects the rows for validation. `session` executes the full
order twice in one process. `without9` skips Q9. `--queries q02,q08`
restricts the selection. `--variant old=/absolute/sg-lubm` adds an alternate
hypergraph build. The `hash` arm uses the separate hash-lubm binary built
by plans.sh. For the manual Q9 shapes, build sg-lubm with the trace feature
and use `--queries q09 --arms linear,bushy,reverse --series pair`.

For the operator diagnostic, use the lib test executable printed by
`cargo test --locked --release --lib --no-run` in the repository root.
Run `"$BENCH_RUN" embedded choices . choices-run.jsonl --worker "$LIB_TEST" --timeout 600`.
This writes verified operator trials followed by warm medians.
The [runner guide](../native/README.md) describes process budgets and reports.

## Call tracing

Run separately, after timing. The tracing adapter wraps the reader at the
spareval dataset boundary and counts complete bound keys on the default
graph. It checks that the resulting multiset matches the normal reader.
The timers inside the wrapper include instrumentation overhead.

```sh
sh "$HARNESS/trace.sh"
```

Compare the `explain.plan` trees in `trace-default.jsonl` and
`trace-hash.jsonl`. A pattern count is a call to the reader, even
when that call yields no rows. A plan node can receive thousands
of calls or never execute if an earlier branch is empty.
