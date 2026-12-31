# Rust benchmark runner

Use Criterion for repeated operations inside one Rust process. Use `bench-run`
for experiments where the lifetime of a process, HTTP connection, object store,
or snapshot is part of the experiment. Both paths run without Python.

[Continuous engine benchmarks](SUITE.md) run paired disk and isolated S3
workloads. See the workload matrix, regression thresholds and local commands.

[Jurij bench](JURIJ.md) compares large named-graph SELECT requests on two
release binaries. It runs on pull requests to main.

[HydraDB, s3graph and Fluree](GRAPH_HTTP.md) compare HTTP writes and exact-depth
traversals on a generated graph. The [results](../../evidence/graph-http/README.md)
separate local files and a disposable RustFS, including server and storage RSS.

[Neo4j, Kùzu and Memgraph](property/README.md) run the same edge trace and
chain traversals through Bolt or the embedded API. The [comparison](../../evidence/graph-property/README.md)
includes s3graph on disk and RustFS, plus Fluree and HydraDB controls.

## Build and check

Run from a source checkout on macOS or Linux. The runner reads the pinned
fixtures and Java sources relative to its build checkout. All dependencies
specific to the runner live in unpublished Cargo workspaces. Building the
database or installing its crate does not pull in Oxigraph, RocksDB or this runner.

```sh
export CARGO_TARGET_DIR="$PWD/target"
export BENCH_RUN="$CARGO_TARGET_DIR/release/bench-run"
mkdir -p work
sh benches/native/build.sh
cargo bench --locked --bench engine -- --test
"$BENCH_RUN" run smoke work/smoke.jsonl
"$BENCH_RUN" report work/smoke.jsonl --html work/smoke.html
```

Remove `-- --test` for Criterion statistics. The generated R226DIC1 page is
ready before the lookup timer starts. The planner benchmark uses a parsed BGP
with the default lateral feature. The warm three-pattern SELECT includes
parsing and collection of 32 rows. Each local INSERT, DELETE and DELETE/INSERT
WHERE starts with a fresh, seeded database and times a single durable update.
Setup and directory removal are outside the timed closure. The existing
[codec and warm copy/borrow tests](../README.md#build-and-input-verification)
remain separate.

```sh
# Optional workers. Use PROFILE=dev and target/debug for correctness smoke runs.
sh benches/native/build.sh --lubm --oxigraph --dkg
# Export DKG_BIN as the absolute executable path Cargo prints for dkg_get.
cargo test --locked --manifest-path benches/native/Cargo.toml
cargo test --locked --manifest-path benches/native/oxigraph/Cargo.toml
"$BENCH_RUN" run --help
"$BENCH_RUN" embedded --help
```

Oxigraph 0.5.14 needs RocksDB available through pkg-config, clang and
libclang. Set LIBCLANG_PATH when needed. Compile the database and Oxigraph
workers in separate Cargo invocations to keep their SPARQL feature sets
independent. See the [HTTP guide](../full/README.md) for Blazegraph and
RustFS and the [LUBM guide](../lubm/README.md) for input generation.

## Migration

| Previous entry points | Native entry point |
|---|---|
| full/run, suites, resource_run, rocks_check, trace_counter | `run writes`, `counter`, `agents`, `lubm`, `scale` with optional `--optimize` and `--trace` |
| full/oxi_http | [oxi-http](oxigraph/src/main.rs) via `--engines oxigraph,oxigraph-serial` |
| full/read_ablation, memory_reads, memory_sweep, memory_spill, lifecycle_cache | `run agents`, `lubm`, `fanout`, `spill` with explicit profiles |
| full/lifecycle | `run lifecycle`, `updates`, `uploads` |
| full/range_trace | `run --trace` and `ranges` |
| full/report, read_report, memory_report, lifecycle_report, upload_report, membership_report | `report` on new JSONL files, optional `--html` |
| overlap_concurrency, group_race, summarize_concurrency | `run writes`, `run race`, `report` |
| run_overlap, overlap_rustfs, summarize_overlap | `embedded overlap` and `report` |
| dkg_compare, dkg_insert, dkg_scale, dkg_memory, dkg_paired, dkg_read | `embedded dkg`, `insert`, `scale`, `chunks`, `read`, `--variant` |
| lubm/materialize, reference, sections | `fixture` with `--materialize`, `--oracle`, `--split` |
| lubm/run, plans, planner_matrix, remote_planner, choices | `embedded planner`, `embedded choices` |
| lubm/report, compare_lubm, cycle_report, default_report, feedback_report | `compare` for paired matrices, `report` for medians, JSONL for plan-specific counters |

The [original harness at a2afee0](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches)
preserves the exact old report formats, one-off assertions, charts and
PyOxigraph environment for archived experiments. Use that revision to audit
historical results. The new driver changes the HTTP client, Oxigraph adapter,
and sampling code. Keep the two series separate. The common report summarizes
new samples. It does not reconstruct old charts or infer missing arms.

## Embedded experiments

Use a new output path every time. For `dkg`, `insert`, `scale`, and `chunks`,
first prepare the [DKG copies](../../DKG_PACK.md#reproduction). For `read`,
the runner builds temporary stores from the checked requests. The Blazegraph
class must be compiled in the worker directory. `--dkg` points to the private
source directory containing `nt/` and the two query files.
The default worker RSS budget is 256 MiB, checked every 2 ms and against
wait4 after exit. Set `--rss-mib 1024` for a separate large control or 0
to disable this check. The default timeout is 120 seconds. These checks cover
the entire child including verification, excluding server and supervisor.
Embedded timers come from the worker. Query pairs include two executions
on one open snapshot. A failed worker stops the invocation with a nonzero
status. Keep stderr along with any completed records.

```sh
"$BENCH_RUN" embedded dkg "$COPIES" work/pairs.jsonl --worker "$DKG_BIN" \
  --dkg "$DKG_INPUT" --arms loose-text,packed-text,packed-prepared,packed-split,oxigraph,blazegraph
"$BENCH_RUN" embedded read "$COPIES" work/reuse.jsonl --worker "$DKG_BIN" \
  --dkg "$DKG_INPUT" --arms disk --cases base,single --reuse baseline,dedup,terms,both
"$BENCH_RUN" embedded scale "$COPIES" work/paired.jsonl --worker "$DKG_BIN" \
  --variant prior="$OLD" --dkg "$DKG_INPUT" --cases split,base,replicas,single \
  --arms rustfs --rustfs "$RUSTFS_BIN" --trials 8
"$BENCH_RUN" embedded chunks "$COPIES" work/chunks.jsonl --worker "$DKG_BIN" \
  --arms rustfs --rustfs "$RUSTFS_BIN" --dkg "$DKG_INPUT"
```

The current and extra workers rotate by trial and share a fresh loopback
RustFS instance per case. Use a multiple of the worker count for balanced
positions. The `chunks` worker compares whole input, 2/8/24 MiB staging
and one preloaded request, verifying all 80,400 triples after reopening.
For the last arm the runner samples client and storage together over the
reported write interval. RustFS supplies its child PID automatically.
Only the explicit `--arms minio` path accepts `--server-pid` with local
MinIO. Use only an isolated, unversioned benchmark bucket and the
[loopback configuration](../README.md#local-minio-matrix).

For overlap, supply a private workspace with `orig/` and `inputs/`.
The runner works on copies. Local replay verifies the prior version after
compaction, retains one version on the copy and checks five overlap probes.
The paired mode alternates methods within each request. RustFS replay
uses a fresh process per method and verifies the final graph.

```sh
"$BENCH_RUN" embedded overlap "$PRIVATE" work/overlap.jsonl --trials 4
"$BENCH_RUN" embedded overlap "$PRIVATE" work/paired-overlap.jsonl --trials 4 --paired
"$BENCH_RUN" embedded overlap "$PRIVATE" work/remote.jsonl --rustfs "$RUSTFS_BIN"
"$BENCH_RUN" report work/overlap.jsonl work/paired-overlap.jsonl work/remote.jsonl
```

## Plain SPARQL with interleaved Bloom filters

The [default reader comparison](READ_DEFAULTS.md) uses `--compare-defaults`
to run the previous configuration and a fresh reader on the same catalog.
The [five-arm RustFS comparison](P0.md) covers finer IBF partitions,
index aggregates, join planning and their combined effect.
The [paired physical join comparison](IO_JOINS.md) measures the incremental
cost of choosing between bound lookups and an exact membership test.
The [RDF verification replay](PROBE_COST.md) compares two versions of
that planner, with per-query GET counts, timing, CPU, and memory.

See the [paged IBF results and full-index recipe](PERSISTENT_IBF.md)
and [earlier RustFS results and fixture layouts](IBF.md).

Use a snapshot from `s3graph build` or `s3graph compact` and a directory of
SELECT or ASK files ending in `.rq`. No embeddings, vector service, question
planner, or network service outside the temporary loopback RustFS is involved.

```sh
cargo build --release --locked --manifest-path benches/native/Cargo.toml
"$BENCH_RUN" ibf work/lubm10-snapshot work/lubm/ten/queries work/ibf.jsonl \
  --rustfs "$RUSTFS_BIN" --rounds 6 --oracle work/lubm/ten/answers.json
```

The optional oracle is a JSON map from query stem to columns, row count and
SHA-256 of the sorted binding multiset. Without an oracle the first successful
answer establishes the reference. This checks consistency across workers.
ASK compares the boolean. Use deterministic
queries, especially with LIMIT. Use `--union` for a union default graph.
The default is to fail on any query error. For a compatibility audit,
`--record-errors` records errors separately and checks each successful
answer against the first success. Compare only queries that completed in
both arms across all passes and report failures separately for each arm.

The first JSONL record pins the catalog, server binary and query files.
Add `--adaptive` to compare the reader default against disabled routing.
This mode needs no setup scan. It uses a persisted directory when available,
and includes learning on older snapshots in query latency and I/O.
The `ibf_reads` and `ibf_bytes` counters are part of total range reads and
bytes. `ibf_hits` counts page cache hits. The `builds`, `built_bytes` and
`build_decoded` counters track in-memory construction. Add `--progress`
to log the current query to stderr outside each query timer.

Without `--adaptive`, the second record measures one scan over S3 and
local scratch creation for an explicitly attached filter. The trial
records alternate off/on and on/off, with a new worker and reader per arm.
Attachment verifies scratch files, builds the bit planes and checks their
snapshot. Each worker runs the full set twice in filename order, resetting
counters between queries. The RustFS process and OS cache persist. Each
query timer includes parsing, planning, evaluation and collecting all rows.
Hashing, catalog open and attachment are outside that timer. Memory samples
include resident result buffers and any retained allocator pages. The last
record confirms cleanup. For a complete run check both the number of
finished pairs and zero remaining objects.

## Reading results

`report FILE...` accepts JSONL or gzip JSONL. It checks repeated fingerprints,
rejects invalid counters and missing HTTP RustFS cleanup, and prints one JSON
object of medians per group. Group fields are case, engine, profile, group
size, server flags, read variant, worker label and executable digest. Case fields are suite,
fixture, operation, pass, case ID and configured clients. Check the sample
counts against the requested matrix. Use raw JSONL for individual requests,
first row, retries, detailed plan counters, per-process samples, compaction,
post-optimization results, and stage timings. The choices command emits its
own medians. No raw query answers or credentials belong in tracked evidence.

## Planner audits

`embedded planner` writes a sibling `.manifest.json` with input, worker,
oracle and object hashes, query sequence, trial count and memory budget.
`compare` checks both complete matrices before computing median paired
speedups, deltas, win counts, worker peaks, plan selections and I/O. Set
`--bootstrap 10000` for a deterministic paired resampling interval. The
random number generator differs from the historical one.

```sh
"$BENCH_RUN" compare evidence/hypergraph/c331530/disk/10/paired/runs.jsonl.gz \
  evidence/lubm/ten/answers.json --require-custom
"$BENCH_RUN" compare work/new.jsonl work/lubm/answers.json \
  --baseline s3graph --candidate hypergraph
```

For the second command generate work/new.jsonl with the planner worker,
`--arms s3graph,hypergraph` and that same LUBM workspace. The first command
uses committed data only. A regression test verifies 2,240 archived answers
and compares 290 reported values with [the published summary](../../evidence/hypergraph/c331530/disk/10/paired/paired.json).

## Migration checks

The port was exercised on macOS arm64 in a development build. These are
correctness checks. They do not update the published performance tables.

- All eight engine Criterion cases passed in test mode. The database test
  targets, native driver and Oxigraph adapter passed locally. Ignored tests
  were not part of this run.
- Both UBA scales produced the pinned N-Triples hashes. All 28 independently
  recomputed SQLite answers matched their references. LUBM(1) ran
  all 14 queries twice in each of the three embedded engines, then once via
  HTTP per engine. Every result matched. Additional checks covered the three
  manual Q9 shapes and a two-section predicate partition with simulated S3 costs.
- The 804-triple DKG request and its three projections ran on disk, an isolated
  TLS RustFS instance, Oxigraph and Blazegraph. Each projection passed twice.
  The 50,577,085-byte request passed the separate 80,400-row parser audit.
- The two-publisher RustFS race completed all 32 changes and checked receipts
  after restart. The disposable object inventories were empty after cleanup.
  Disk and Oxigraph passed update cases 36–50. The disk spill controls returned
  250,001 matches with 10,001 duplicates across the sections.
- The full private capture, a fresh MinIO run, Linux sampling and release
  performance matrices were outside this verification run. The old reports
  retain their original timing boundaries and engine versions.
