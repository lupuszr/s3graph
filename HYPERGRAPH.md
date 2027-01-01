# Physical planning for SPARQL joins

**Hypergraph is the default** with the standard Cargo features. A new
reader tries it first for eligible SELECT queries. If planning declines,
the reader can use Adaptive or delegate to the general evaluator. The
HTTP server uses the same prepared RDF stream. Check `planner_requested`,
`planner_used` and `fallback_reason` in CLI or reader metrics.

After the change, all 14 LUBM(10) queries ran without a planner flag on
local HTTPS RustFS, both in one section and across eight. All 28 binding
multisets, plan IDs and GET counts matched the explicit Hypergraph run.
Q6 and Q14 used Stock. The other twelve used Hypergraph. Query GETs
totaled 591 and 3,106 respectively, excluding one catalog GET per open.
This check verifies selection and parity. Timings below come from the
original benchmark trials.

The [cycle benchmark](evidence/hypergraph/cycles/README.md) compares
the current and preceding Hypergraph builds, Oxigraph and Blazegraph.
On LUBM(10) with eight sections the two cyclic queries went from
883 to 80 GETs for Q2 and from 475 to 85 for Q9. The planner accounts
for correlations when closing a cycle and delays expensive unary
constraints when doing so lowers the estimated cost. The translated-ID
executor groups dense dictionary reads under a per-query allowance.
This preserves the existing hash and lateral join operators, dictionary
format and answer semantics. One-section queries saw no GET reduction.

The [previous five-arm benchmark](evidence/hypergraph/feedback/README.md)
measures bound-value statistics and runtime join decisions independently
and together. On ten universities in eight sections, Q4 now needs 94 GETs,
down from 858 in the [previous comparison](evidence/hypergraph/defaults/README.md).
Total query transfer across all 14 fell from 81.20 to 51.32 MB. The
order for Q9 in that study cost more requests than the prior Hypergraph
plan. Earlier results below describe
the versions used for their respective experiments.

The [binding memory study](evidence/hypergraph/bindings/README.md)
compares the single-dictionary executor with its original version. On
MinIO, the ten-university triangle fell from 108 to 40 MiB median peak
client RSS and from 505 to 96 ms for the first pass. Both used 29 GETs.
A single-section graph can keep dictionary IDs through joins and resolve
terms at projection. For [multiple sections](evidence/hypergraph/translation/README.md)
of the same graph, the executor translates local dictionary numbers on
demand. It uses XXH3-64 to find candidates and exact RDF bytes to establish
equality. Both paths use four-byte IDs in the join. No hashes are persisted.

The original planner comparison below predates this change. With ten
universities, the original hypergraph planner cut time for all 14 queries
on a warm reader by **58%** against adaptive. With one university it took
**15% longer**. The two comparisons use different baselines and protocols.

```sh
cargo build --release --locked
target/release/s3graph query snapshot queries/q09.rq
target/release/s3graph tx work/live query query.rq
# Override the default for a comparison.
target/release/s3graph query snapshot queries/q09.rq --planner adaptive
```

Call `reader.set_planner(s3graph::planner::Planner::Adaptive)?` or the
same setter on a prepared transaction snapshot to select the previous
planner. Selection applies to materialized answers, streamed strings and
streamed RDF terms. `Policy::adaptive_joins` controls the adaptive fallback.
Use `Planner::Stock` or `--planner stock` to bypass both planners.
Without the lateral feature the default is Stock and the API accepts the
legacy and stock modes only. No data migration is needed.

## Original comparison at two scales

We reused the pinned input and SQLite answers from [one university](evidence/lubm/answers.json)
and [ten universities](evidence/lubm/ten/answers.json). Each scale has one
freshly built default-graph snapshot, shared across all engines and backends.
The two scales contain 173,606 and 2,160,529 triples. For each answer, the
worker checked column names and order, row count and SHA-256 of the entire
sorted solution bag, including duplicate rows. All **9,060** executions
in completed LUBM matrices passed. The first, incomplete S3 attempt is
[retained separately](evidence/hypergraph/c331530/minio/1/aborted/error.txt).
A second poll of an empty adaptive stream could panic. The reader now fuses
streams and the worker measures the first row during a single pass through EOF.
Both S3 campaigns started over with fresh prefixes. Zero rows mean null TTFR.

### Disk, 20 paired rounds

Each mode used a new process per query pair and another per shared session.
A session executes a rotated order of all 14 queries twice. Each cell below
is the median of trial totals in ms. Speedups are medians of paired ratios
(default divided by hypergraph), so they can differ from ratios of the columns.
Intervals resample whole paired trials 10,000 times with seed 7301.

| Universities | Session | Default | Hypergraph | Speedup | 95% bootstrap | Wins |
|---:|---|---:|---:|---:|---:|---:|
| 1 | First | 108.93 | 125.54 | 0.87× | 0.86–0.87 | 0/20 |
| 1 | Repeat | 104.11 | 119.27 | 0.87× | 0.86–0.88 | 0/20 |
| 10 | First | 2,449.11 | 1,073.77 | 2.27× | 2.22–2.30 | 20/20 |
| 10 | Repeat | 2,369.07 | 991.55 | 2.36× | 2.29–2.38 | 20/20 |
| 10 | Repeat excluding Q9 | 724.52 | 604.01 | 1.21× | 1.18–1.22 | 20/20 |
| 10 | Repeat join queries only | 2,169.31 | 791.91 | 2.70× | 2.61–2.74 | 20/20 |

In separate five-round sessions that never ran Q9, ten universities took
783.75 → 637.55 ms on repeat. One took 68.63 → 80.23 ms.
A five-round check with the revised remote model and fused streams reproduced
both directions on disk, 2,408.66 → 1,007.44 ms and 104.24 → 117.91 ms.
The primary 20-round runs predate the stream fix, the small-section estimate
and the remote adjustment. Those runs used materialized answers and complete
multi-page statistics. Changes to diagnostic output are outside the timers.

| Query | One university, default → H (ms) | Ten universities, default → H (ms) | Ten universities, dataset calls |
|---|---:|---:|---:|
| Q1 | 0.083 → 0.146 | 0.151 → 0.172 | 5 → 5 |
| Q2 | 12.14 → 3.01 | 276.83 → 152.62 | 6,680 → 91 |
| Q3 | 0.101 → 0.170 | 0.169 → 0.202 | 7 → 7 |
| Q4 | 0.74 → 1.31 | 1.08 → 1.21 | 144 → 144 |
| Q5 | 7.05 → 8.01 | 10.72 → 11.53 | 720 → 720 |
| Q6 | 9.09 → 9.21 | 115.47 → 113.42 | 1 → 1 |
| Q7 | 0.51 → 1.36 | 1.25 → 1.35 | 76 → 76 |
| Q8 | 35.34 → 48.67 | 220.42 → 213.74 | 257 → 8,046 |
| Q9 | 30.08 → 31.34 | 1,625.12 → 395.60 | 117,118 → 7,623 |
| Q10 | 0.084 → 0.149 | 0.137 → 0.169 | 5 → 5 |
| Q11 | 0.52 → 4.25 | 3.81 → 4.20 | 240 → 240 |
| Q12 | 0.92 → 4.33 | 11.16 → 11.56 | 795 → 795 |
| Q13 | 0.026 → 0.071 | 0.617 → 0.649 | 34 → 34 |
| Q14 | 7.16 → 7.17 | 87.39 → 87.78 | 1 → 1 |

All twelve joins ran through H. Q6 and Q14 delegated with reason `single`.
The full [small](evidence/hypergraph/c331530/disk/1/paired/paired.json)
and [large](evidence/hypergraph/c331530/disk/10/paired/paired.json) reports
include isolated pairs, each pass, per-query plans, timing, bytes and RSS.
The peak process RSS in shared sessions was 25.25 → 27.36 MiB and
93.98 → 97.14 MiB. Session RSS applies to the entire worker.

On the smaller input Q8, Q11 and Q12 changed from 5, 2 and 4 calls to 243,
240 and 242. The model underprices repeated probes when a popular constant
selects more rows than the average. Q4 and Q7 also regressed by over 15%
and 0.2 ms on repeat. They have equal call counts but use different executors.
Search alone takes microseconds. No large-scale disk query crossed both
thresholds in the paired medians. Q8 still deserves attention because of
its many probes.

### Separating the search from execution

Five diagnostic rounds per scale, same release feature build, second
session pass. Times in ms. The last column is maximum process RSS in MiB.

| Mode | One | Ten | Ten Q2 | Ten Q9 | Ten RSS |
|---|---:|---:|---:|---:|---:|
| Default adaptive | 96.83 | 2,478.31 | 297.04 | 1,696.37 | 86.3 |
| Stock sparopt | 479.82 | 3,808.81 | 822.97 | 2,563.25 | 69.0 |
| Fixed stock leaf order, costed operators | 125.17 | 1,264.67 | 195.13 | 601.53 | 177.0 |
| Greedy | 115.09 | 1,324.98 | 245.86 | 610.82 | 173.8 |
| Linear DP | 108.05 | 1,094.11 | 170.64 | 446.70 | 98.2 |
| Connected DP including bushy plans | 108.48 | 1,060.35 | 175.00 | 422.26 | 96.6 |
| Linear DP order with adaptive batches | 85.61 | 1,522.80 | 247.35 | 809.98 | 66.7 |

Much of the benefit comes from physical operator selection and leaf order.
Linear DP chose the same Q9 tree as full DP. These five samples cannot
establish an advantage for bushy enumeration. The adaptive executor with
reordered leaves is promising on the smaller input.

The earlier manual Q9 proof separated the change to spareval from automatic
planning. On ten universities the unpatched default, patched default, static
lateral and no-default hash control took 1,609.81, 1,538.22, 2,466.47 and
494.86 ms on repeat. Forced linear hash took 501.91 ms, reversed build side
640.50 ms and bushy hash 515.76 ms. The three forced plans made six calls
each, versus 117,118 for adaptive. Reversing the build raised peak RSS from
122.0 to 245.1 MiB. All returned 2,540 rows. On one university the default
took 28.04 ms versus linear hash at 32.31 ms, with 208 rows.
See [manual EXPLAIN](evidence/hypergraph/c331530/disk/10/proof/manual-linear.json)
for the composite student and course key and the [physical plans](evidence/hypergraph/c331530/disk/10/controls/trace.jsonl)
for actual pattern calls. The manual plans live only in the benchmark runner.

### HTTPS S3, isolated streaming pairs

Seven queries run individually in new processes, each twice on the same
reader. The totals below sum time to EOF within each trial and report the
median across five trials. Each pass includes query parsing and full result
consumption. The streaming worker retains rows to verify the bag after EOF.
RSS includes these retained answers. Seven separate opens each fetch one
catalog, excluded from the table. The 1,236-byte catalog at scale ten adds
seven GETs and 8,652 bytes per mode in the first pass. All repeated reads
used zero additional GETs. Both servers ran on the same machine over TLS.
These are client range counters with no server log cross-check. This test
does not model a distributed deployment or WAN latency.

| Backend | Scale | Default → H first (ms) | Default → H repeat (ms) | GETs | MB read | Peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| MinIO | 1 | 182.5 → 216.7 | 74.7 → 105.9 | 108 → 96 | 0.91 → 1.03 | 26.0 → 27.9 |
| RustFS | 1 | 122.9 → 157.4 | 76.0 → 112.3 | 108 → 96 | 0.91 → 1.03 | 24.2 → 26.0 |
| MinIO | 10 | 3,112.7 → 1,274.7 | 2,633.2 → 919.8 | 660 → 554 | 8.29 → 8.24 | 65.4 → 112.5 |
| RustFS | 10 | 2,885.4 → 1,178.9 | 2,552.6 → 887.8 | 660 → 554 | 8.29 → 8.24 | 61.3 → 113.8 |

Ten universities, medians for first execution. Each timing column compares
the default to H. TTFR starts immediately before calling the streaming API.
The GET counts and payload sizes agreed across both servers.

| Query | MinIO first row (ms) | MinIO EOF (ms) | RustFS first row (ms) | RustFS EOF (ms) | GETs | kB |
|---|---:|---:|---:|---:|---:|---:|
| Q1 | 5.9 → 5.8 | 6.5 → 6.4 | 4.7 → 4.6 | 5.1 → 5.0 | 12 → 12 | 127 → 127 |
| Q2 | 387 → 235 | 391 → 235 | 335 → 226 | 339 → 227 | 173 → 79 | 1,773 → 1,359 |
| Q4 | 19.6 → 13.6 | 19.8 → 36.5 | 10.9 → 7.4 | 11.0 → 24.2 | 26 → 30 | 170 → 875 |
| Q8 | 200 → 247 | 382 → 427 | 161 → 197 | 325 → 370 | 187 → 283 | 2,113 → 1,988 |
| Q9 | 2,170 → 489 | 2,188 → 499 | 2,090 → 485 | 2,107 → 495 | 97 → 29 | 2,513 → 1,846 |
| Q11 | 17.0 → 20.2 | 40.8 → 25.7 | 9.3 → 14.1 | 26.0 → 19.1 | 60 → 41 | 581 → 781 |
| Q12 | 44.5 → 33.6 | 64.3 → 37.8 | 32.9 → 26.9 | 49.1 → 30.2 | 105 → 80 | 1,009 → 1,262 |

**Why Q9 changed twice.** The first remote model capped probe misses at
the size of the predicate run. Binding a subject actually searches the SPO
index across the section. The [per-pattern replay](evidence/hypergraph/c331530/disk/10/controls/simulated-remote.jsonl)
attributed 492, 190 and 93 of 797 reads to the student, course and faculty
checks. The revised model accounts for all SPO pages and stresses the
probe count after a cycle toward the largest input using the geometric mean.
A connected set of binary variable edges contains a cycle when the number
of such edges reaches the variable count. Unary constraints add no edges.
This is a cost heuristic. It does not change cardinalities or eliminate data.

The first series is archived under `stream`. The second series under
`ranges` rotated all three modes, including a replay of the original
estimate (`pos-estimate`). On MinIO Q9 the three medians to EOF were
2,188 → 901 → 499 ms and the GET counts were 97 → 797 → 29. The first
row took 2,170 → 89 → 489 ms. Building hash tables trades first-row
latency for fewer requests. The new plan makes six dataset calls.
The [revised replay](evidence/hypergraph/c331530/disk/10/controls/range-aware.jsonl)
uses local files with the remote policy to attribute reads. Actual GETs
come from the [MinIO](evidence/hypergraph/c331530/minio/10/ranges/paired.json)
and [RustFS](evidence/hypergraph/c331530/rustfs/10/ranges/paired.json) runs.
The change was motivated by the first series and retested on those same
queries. These are exploratory data, with no held-out S3 claim.

**Original decision.** Keep H opt-in. It passes the large disk throughput target
and still helps without Q9. The smaller scale regresses, Q4 reads much
more data, Q8 issues more requests and the large S3 workers exceed 1.25×
the default peak RSS. Improving early estimates of popular values and
limiting the hash build at runtime are higher priorities than expanding
the number of trees searched.

## Implementation and boundaries

- The [local spareval change](vendor/spareval-planner/PLANNER.md) adds
  SELECT execution and EXPLAIN callbacks. Returning None invokes normal
  optimization. Disabled optimization skips the callback. Updates do not
  invoke it. S3graph plans before the adaptive early return, then supplies
  the complete physical projection to the evaluator. Delegation happens
  before execution. Errors during iteration do not restart a query.
- [Extraction](src/planner/graph.rs) supports a projection over 2–32
  connected, fixed-predicate triple patterns in the default graph or one
  fixed named graph. Every occurrence has a bit, including duplicates.
  Variable IDs are scoped to the query. The planner rejects repeated
  variables within a leaf, ground-only leaves, variable predicates, GRAPH
  variables, FROM, union default, unlowered property paths, modifiers,
  OPTIONAL, filters, nested queries and disconnected components.
  Eligibility is checked before optional pruning. Normal graph selection,
  masks, reader limits, RDF identity and stream conversion still apply.
- The estimates combine section frequencies, bound-position NDVs, POS
  bytes and the small-section cache. For bound subjects or objects, a
  [value hint](FORMAT.md#bound-value-statistics) replaces the predicate
  average on a hit. A single variable has one distinct term per estimated
  match. A column unique within each section is estimated disjoint across
  sections. Other section NDVs use the geometric midpoint of the maximum
  and the sum. These assumptions affect costs only. With `compact-path-stats` single-page sections can carry
  [compact frequency records](FORMAT.md#join-statistics). Each unknown
  section contributes its full triple count with NDV one, even when the
  unknown contribution spans several pages. Only the adaptive reordering control
  delegates on an estimated cross-section count above 250,000. Translated
  scans deduplicate exact subject and object ID pairs, spilling to temporary
  disk when needed. Estimates never establish absence.
  Masks, skew and correlations can make estimates inaccurate, particularly on cyclic queries.
- [Search](src/planner/search.rs) chooses the best of a greedy chain and
  a bounded dynamic program over connected subsets with up to ten leaves.
  It considers either hash build side and a single right scan for lateral.
  It retains up to three nondominated plans, considers up to 20,000
  alternatives and falls back to the complete greedy plan at the cap.
  For 11–32 leaves it directly uses greedy. The search arena and memo table
  fit 4 MiB under the tested layout. The logical 128 MiB admission estimate
  does not cap spareval allocations. CPU weights, 1 ms per dependent remote
  wave and 250 bytes per microsecond are assumptions. They have not been
  separately calibrated by backend. The model approximates coalescing
  using range sizes and does not know actual gaps or full page residency.
- [Runtime join selection](vendor/spareval-planner/src/eval/packed.rs)
  applies to compact inner joins whose right child is a single quad. The
  tree, graph, keys and projection stay fixed. A probe binds a left row
  into the right scan. A hash join builds on the left and scans the right
  once. The crossover in left rows is the estimated right size divided
  by 12 times the square root of its section count, floored and clamped
  to 1 through 1,024. This heuristic approximates repeated lookup work
  with partially shared caches. Once a connected left subtree closes a
  cycle, scattered subjects can touch many remote SPO pages. A planned
  remote hash join on such subjects keeps its scan.
- Before reading the right side, a planned hash join looks ahead up to
  the crossover plus one row. At or below the crossover it can probe
  instead. A planned lateral join may switch to a hash build only if the
  whole left side fits within 1,024 rows and exceeds the crossover.
  The lookahead moves up to 1,025 compact tuples per eligible join into
  a temporary vector and chains them back exactly once. It does not
  copy the underlying RDF pages or replay an input. An empty sample or
  sampled error keeps the original operator. This buffering can delay
  the first result. Existing planned hash builds retain their usual
  memory behavior. The bound only applies to newly chosen hash builds.
- The reported plan ID describes the initial plan. `value_hits` counts
  section/constant matches. `join_checks`, `hash_to_probe` and
  `probe_to_hash` report the runtime decisions. The benchmark controls
  `hg-base`, `hg-stats`, `hg-switch` and `hypergraph` enable neither,
  estimates alone, runtime decisions alone, and both respectively.
- [Lowering](src/planner/lower.rs) checks coverage and connectivity. Each
  hash key contains every shared variable in stable order. A plan ID
  encodes scan ordinals, hash build then probe as H, hexadecimal key masks
  in brackets and lateral pairs as L. Reader metrics give requested and
  used planner, executor, fallback, estimates, search and plan construction
  times. Search measures enumeration, including stock ordering in fixed mode.
  Plan time includes extraction, lowering and the conversion at callback
  entry. Adaptive time covers iterator construction, with later batch
  decisions recorded in joins. Replay resets counters and keeps caches.
  Per-node estimates are only captured by the diagnostic API.

## Tests outside the primary benchmark

- In 100 independent planning calls per join query per scale on an open
  reader, no RDF read, GET, scan or cache allocation occurred. The largest
  per-query p95 for search was 36.75 µs on one university and 31.33 µs
  on ten. [Search samples](evidence/hypergraph/c331530/disk/10/controls/planning.jsonl.gz)
  use parsed inputs and a reused reader. These are search timings, not
  end-to-end query percentiles.
- The exhaustive test checks costs against ordered binary trees for chains
  of two through six edges. Other tests check all legal physical star trees
  through four edges, six permutations of a seeded cycle against a direct
  enumerator, multiple keys, duplicate projections, repeated patterns,
  width limits, missing statistics, query cancellation and repeated EOF.
  The two example documents in separate segments produce the same
  property and range with a fixed graph and a variable graph. The latter
  delegates. The W3C suite at `03a6561af4a7e4ef782b00a37716ec1f8d3b76b3`
  passed 68 reads per policy and 61 updates. All 68 reads delegated in
  hypergraph mode. They exercise compatibility, with no custom-plan coverage.
- [Generated cases](evidence/hypergraph/c331530/diagnostics/generated_scope_and_latency.jsonl.gz)
  compare complete sorted answers for chains, cycles, stars, two selective
  branches and GRAPH variables with 2,560 facts. The generator uses seed 7302
  with skew, longer literals and 1, 8 or 64 sections, packed and separate.
  Four alternating rounds include the first and repeated execution of each
  query. A local Store advertises remote costs and delays each call without
  serializing concurrent requests. In the unpacked eight-section cycle,
  simulated delays of 0, 5 and 20 ms yielded median times of 22.69 → 3.00,
  28.68 → 9.28 and 45.04 → 27.42 ms. Default delegated to stock for these
  tiny sections without stored frequencies.
- [Transaction tests](evidence/hypergraph/c331530/diagnostics/transaction_versions.jsonl.gz)
  check 1, 2, 1 and 1 solutions before insert, after insert, after a masked
  deletion and after compaction. Fresh prepared snapshots with cold and
  warm metadata are separate. Preparation covers HEAD, version selection,
  pin acquisition and catalog routing together. Release is timed separately.
  Database counters include RDF reads and overlap reader counters.
- On a private local copy of a DKG snapshot at version 251, the fixed-graph
  five-pattern portion of an audit query returned 48 rows. Warm metadata,
  four rounds, median execution fell from 26.85 to 2.10 ms, 193 → 5 calls.
  First row latency rose from 0.64 to 1.72 ms. The complete CONSTRUCT with
  aggregation, OPTIONAL and variable graphs delegated in both modes and
  returned the same 27 triples with 312 calls. There is no demonstrated
  CONSTRUCT improvement. Only [measurement records](evidence/hypergraph/c331530/diagnostics/dkg_queries.jsonl.gz)
  are included. The snapshot and original query are required to replay this
  private control. These transaction cases ran on disk.

## Reproduction

The [environment](evidence/hypergraph/c331530/environment.json) identifies
the working changes on top of c331530, binary inputs and source hashes.
Each matrix has its own manifest with the worker hash, platform, query and
input hashes, oracle and snapshot pins. The original local and S3 builds
are distinguished by hash. EXPLAIN and optional diagnostics were collected
separately. The comparison does not use historical timings from other engines.

Use the [LUBM guide](benches/lubm/README.md) to generate the graph and
answers at each scale. Set RUN to the absolute path of a generated workspace.
The [archive](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/HYPERGRAPH.md#reproduction)
pins the exact old report and worker configurations.

```sh
set -eu
export CARGO_TARGET_DIR="$PWD/target"
H="$PWD/benches/lubm"
sh benches/native/build.sh --lubm
cargo build --locked --release --manifest-path "$H/Cargo.toml" \
  --no-default-features --features s3graph --bin sg-lubm
cp target/release/sg-lubm "$RUN/hash-lubm"
cargo build --locked --release --manifest-path "$H/Cargo.toml" \
  --features trace --bin sg-lubm --bin trace-lubm
cd "$RUN"
B="$CARGO_TARGET_DIR/release"
test -d snapshot || "$B/s3graph" build snapshot common.nt
"$B/bench-run" embedded planner . proof.jsonl --arms s3graph,lateral,hash,linear,reverse,bushy --queries q09 --series pair
"$B/bench-run" embedded planner . controls.jsonl --series session \
  --arms s3graph,stock,fixed,greedy,left-dp,hypergraph,adaptive-reordered
"$B/bench-run" embedded planner . paired.jsonl --trials 20 --series session,pair --arms s3graph,hypergraph
"$B/bench-run" embedded planner . exclude.jsonl --series without9 --arms s3graph,hypergraph
"$B/bench-run" report paired.jsonl --html paired.html
"$B/sg-lubm" --manual-q9 linear --explain queries/q09.rq > answers-q9.jsonl 2> manual-linear.json
"$B/trace-lubm" --hypergraph queries/q09.rq > disk.jsonl
"$B/trace-lubm" --hypergraph --s3-cost queries/q09.rq > ranges.jsonl
```

The worker times execution through materialization. Serialization, verification
and process startup stay outside that timer. The reader leaves OS caches intact.
The native matrix rotates queries and workers. Use the [local S3 setup](benches/lubm/README.md#compare-join-plans)
for isolated HTTPS RustFS or the explicit MinIO control.

```sh
"$B/bench-run" embedded planner . remote.jsonl --rustfs "$RUSTFS_BIN" --series stream \
  --arms s3graph,pos-estimate,hypergraph --trials 5 --queries q01,q02,q04,q08,q09,q11,q12
"$B/bench-run" report remote.jsonl --html remote.html
```

For regressions run from the repository root.

```sh
cargo test --release --locked
cargo test --release --locked --no-default-features
cargo test --release --locked --test planner_cost generated_scope_and_latency -- --ignored --nocapture
cargo test --release --locked --test planner_cost transaction_versions -- --ignored --nocapture
HG_LUBM="$RUN" cargo test --release --locked --test planner_cost planning_only -- --ignored --nocapture
```

For the official regressions set W3C_SUITE to the pinned checkout and run
`cargo test --release --locked --test w3c -- --ignored --nocapture` with
and without default features. The optional DKG check takes HG_DKG_COPY
and HG_CONSTRUCT. Point HG_DKG_COPY at an isolated database copy so that
taking and releasing pins does not affect a live application.

## Fixed-length paths

[Implementation](src/query/traversal.rs) · [Measurements](evidence/graph-paths/README.md)

The parser lowers simple SPARQL sequences such as `<p>/<p>/<q>` to
triple patterns with anonymous intermediate nodes. In a plain projected
BGP the ordinary join planner gives each such node a fresh variable.
Repeated labels share a variable. Projection stays unchanged, including
for `SELECT *`. The mapping never crosses a BGP boundary.

The default Hypergraph mode also considers a physical plan for a single
chain with one IRI anchor and only its far endpoint projected. It
recognizes both anonymous and explicit intermediates in either direction,
in one fixed graph or the default graph. Two different predicates with
just one join stay on the costed path. So do filters, distinct projections,
branches, repeated variables, explicit datasets and variable-length paths.

1. Count physical rows in the selected graph. Reserve 64 bytes per row
   plus 4 KiB for edge arrays and two count vectors, subject to the
   32 MiB join budget and any shared workspace limit. Translation,
   deduplication, page caches and result delivery have separate costs.
2. Probe the bound endpoint. Require at least the larger of 64 neighbors
   and the graph row count divided by 4,096, rounded down. If the probe
   comes up short, delegate to the ordinary planner. A selective query
   can therefore pay an extra bounded probe.
3. Use the snapshot's ID iterator once per distinct predicate. It applies
   deletion masks and removes duplicate triples across sections. The
   query-local dictionary equates terms from different sections by their
   exact RDF spelling. Each edge occupies two u32 IDs.
4. Seed the starting ID with count one. For each step, scan that predicate's
   edges and add the incoming count to the other endpoint. Swap the count
   vectors. Emit one solution per surviving walk, including repeated
   endpoints. Overflow delegates before emitting any answer.

The plan builds its working set before the first result and never
persists adjacency data. Its execution is identified by `batch-path`
in runtime metrics. Metadata-only plan inspection cannot know the result
of the fan-out probe. The ordinary join planner still handles the
metadata-only inspection.
