# Cyclic joins on LUBM

> Historical reproduction commands below use the [archived benchmark checkout](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028). For new runs use the [Rust runner](../../../benches/native/README.md).

This study compares the previous Hypergraph build including bound-value
statistics and runtime feedback with the new cycle-aware build. Both are
opt-in. The control executable matches the SHA-256 in the
[previous study](../feedback/README.md). We ran it again alongside the
candidate. Both builds consumed byte-identical catalogs and RDF objects.

## Findings

- Ten universities, eight sections. Query GETs for the two triangles
  fell from **1,358 to 165**. All 1,193 saved GETs in the suite come
  from Q2 and Q9. With three paired trials, first-pass totals fell in
  all three on both servers. Median time dropped **18.6% on MinIO** and
  **9.9% on RustFS**. Transfer fell from 51.32 to 50.56 MB. The two
  builds decoded exactly 103,403,414 bytes each across all 14 queries.
- An immediate repeat issued zero query GETs on both servers in all layouts.
  With eight sections at scale ten the repeated suite changed by −0.6% on
  MinIO and +3.4% on RustFS. The largest remaining first-pass GET counts
  are Q8 (778), Q12 (576), Q13 (523) and Q11 (444).
- One section already avoids dictionary translation. GET counts did
  not change. On ten universities the first RustFS suite actually grew
  from 561 to 569 ms, and the MinIO Q9 median rose from 104 to 110 ms.
  On one university with eight sections, MinIO Q9 rose from 58 to 77 ms
  despite saving 34 GETs. The small eight- and 32-section layouts transferred
  0.4% and 0.5% more bytes, respectively.
- The embedded comparison depends on layout and process lifetime. With
  eight sections Oxigraph beat both S3 clients on the first isolated
  suite at scale ten. With one section both S3 clients were faster than
  either embedded store on the total. Oxigraph still won 8 of the 14
  individual first-query medians against single-section s3graph on disk.
  In a persistent JVM Blazegraph was much faster than in isolated processes.
  The session comparison below captures that difference.

## What changed

The planner finds binary patterns whose two variables remain connected
after removing that pattern. Unary constraints, tails and bridges are
excluded. It adds a cost of the smaller estimated input when applying
a one-variable restriction to only part of its incident cycle. A selective
restriction can still win. After closing a cycle, the uniform estimate
can be too low for correlated endpoints. When it falls below the smallest
estimated distinct role count, tempered by unary constraints, the planner
uses their geometric mean, flooring the uniform input at one. This is a
cost heuristic. It never filters bindings or decides whether the answer
is empty. Q9 on eight sections moved from 1 to 83 estimated rows for 2,540
actual rows. Q2 moved from 9 to 52 for 28 actual rows. On one section Q2
moved from 47 to 94, further away from 28.

The translated-ID executor can gather a small framed dictionary on remote
cyclic scans. A leaf must touch at least eight dictionary pages and at
least one eighth of the dictionary. The stored extent must fit the range
policy (1 MiB by default) and the remaining query allowance, initially
one quarter of the reader cache (16 MiB by default). A cached first page,
a whole-section buffer, unframed storage, disabling grouping or a zero
gap policy suppress expansion. Each expansion debits the full extent.
The allowance bounds speculative reads, without allocating a separate
cache. Normal verified range merging still applies. The cache shares
compressed Bytes slices unless the caller requested copying. Only needed
frames are decompressed. No new on-disk fields, padding or RDF hashes.
The metrics `cycle_edges` and `cycle_prefetches` count pattern membership
and dictionary expansion decisions respectively. One decision may involve
multiple ranges. No predicate or query names participate in planning.

A [local diagnostic](diagnostic.json) used the compact executor with
`--s3-cost` and real files. These are local range counts. There are no
network timings in this diagnostic. For Q9 the ordering change alone
reduced reads to 125. Expanding dictionaries traded 554,436 more bytes
against that intermediate result for 40 fewer reads. The following
server comparison uses measured loopback S3 GETs.

| Query | Control reads | Order only | Full | Control bytes | Order only | Full |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Q2 | 883 | 883 | 80 | 8,023,465 | 8,023,465 | 7,302,597 |
| Q9 | 475 | 125 | 85 | 7,814,185 | 7,220,296 | 7,774,732 |

## Prior and current Hypergraph

Times are milliseconds for the first / repeated pass. Each link contains
a manifest and compressed worker records. Layout names give university count
then section count, omitted for a single section. GETs and MB exclude
catalog open. RSS is the largest client high-water mark in MiB over all
workers for that arm, including both passes.

| Layout | Trials | Prior ms | Current ms | GETs before → after | MB before → after | Peak RSS before → after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [disk 1-32-stream](disk/1-32-stream/) | 5 | 260.4 / 124.6 | 262.2 / 126.5 | — | 19.28 → 19.28 | 25.7 → 26.0 |
| [disk 1-8-stream](disk/1-8-stream/) | 5 | 143.3 / 84.7 | 143.6 / 84.5 | — | 8.36 → 8.36 | 22.9 → 30.5 |
| [disk 1-session](disk/1-session/) | 5 | 49.8 / 45.3 | 48.4 / 43.4 | — | 0.89 → 0.89 | 19.2 → 20.0 |
| [disk 1-stream](disk/1-stream/) | 3 | 54.7 / 43.2 | 53.9 / 43.0 | — | 1.88 → 1.88 | 11.1 → 11.0 |
| [disk 10-8-stream](disk/10-8-stream/) | 3 | 1,662.6 / 1,277.4 | 1,525.1 / 1,097.4 | — | 63.91 → 63.96 | 135.0 → 133.3 |
| [disk 10-session](disk/10-session/) | 5 | 421.6 / 358.4 | 420.0 / 351.6 | — | 13.16 → 13.16 | 78.9 → 82.0 |
| [disk 10-stream](disk/10-stream/) | 3 | 457.2 / 367.4 | 455.8 / 349.1 | — | 20.79 → 20.79 | 49.0 → 48.7 |
| [disk 10-without9](disk/10-without9/) | 5 | 285.9 / 261.1 | 291.6 / 261.5 | — | 4.01 → 4.01 | 52.0 → 51.0 |
| [minio 1-32-stream](minio/1-32-stream/) | 5 | 1,143.6 / 129.4 | 1,074.6 / 129.9 | 3,749 → 3,563 | 19.35 → 19.45 | 36.8 → 36.6 |
| [minio 1-8-stream](minio/1-8-stream/) | 5 | 537.7 / 76.7 | 537.2 / 78.1 | 1,249 → 1,158 | 7.74 → 7.78 | 30.2 → 32.2 |
| [minio 1-stream](minio/1-stream/) | 5 | 217.9 / 42.6 | 211.7 / 42.4 | 161 → 161 | 1.37 → 1.37 | 17.0 → 16.9 |
| [minio 10-8-stream](minio/10-8-stream/) | 3 | 3,522.3 / 946.3 | 2,868.8 / 940.7 | 4,299 → 3,106 | 51.32 → 50.56 | 138.2 → 138.7 |
| [minio 10-stream](minio/10-stream/) | 5 | 787.4 / 327.5 | 765.6 / 325.2 | 591 → 591 | 10.14 → 10.14 | 40.8 → 40.0 |
| [rustfs 1-32-stream](rustfs/1-32-stream/) | 5 | 647.1 / 129.4 | 629.9 / 130.7 | 3,749 → 3,563 | 19.35 → 19.45 | 35.6 → 36.5 |
| [rustfs 1-8-stream](rustfs/1-8-stream/) | 5 | 357.7 / 76.7 | 336.0 / 76.5 | 1,249 → 1,158 | 7.74 → 7.78 | 29.6 → 31.5 |
| [rustfs 1-stream](rustfs/1-stream/) | 5 | 123.1 / 45.5 | 115.9 / 45.1 | 161 → 161 | 1.37 → 1.37 | 17.5 → 17.6 |
| [rustfs 10-8-stream](rustfs/10-8-stream/) | 3 | 2,556.8 / 901.0 | 2,302.8 / 931.6 | 4,299 → 3,106 | 51.32 → 50.56 | 140.9 → 138.5 |
| [rustfs 10-stream](rustfs/10-stream/) | 5 | 560.9 / 310.8 | 569.2 / 315.4 | 591 → 591 | 10.14 → 10.14 | 39.8 → 41.0 |

## Embedded comparison

For isolated pairs each query gets a fresh worker, including a fresh JVM
for Blazegraph. Each worker executes its query twice. Sessions keep an open
reader for all 14 queries, then repeat them in the same order. The
without-Q9 session omits Q9 on both passes. Totals are medians of sums
per trial. Per-query medians need not add to the suite median. Each cell
is first / repeat in ms. The embedded engines use their own native indexes
on the same materialized RDF graph, independent of s3graph section count.

| Disk fixture | s3graph | Oxigraph | Blazegraph | s3graph MiB | Oxigraph MiB | Blazegraph MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [disk 1-stream](disk/1-stream/) | 53.9 / 43.0 | 209.5 / 179.4 | 1,908.0 / 477.5 | 11.0 | 25.9 | 169.9 |
| [disk 1-session](disk/1-session/) | 48.4 / 43.4 | 191.5 / 182.0 | 622.6 / 301.7 | 20.0 | 29.5 | 177.0 |
| [disk 10-stream](disk/10-stream/) | 455.8 / 349.1 | 1,532.7 / 1,480.3 | 4,100.9 / 1,920.5 | 48.7 | 103.5 | 215.6 |
| [disk 10-session](disk/10-session/) | 420.0 / 351.6 | 1,629.2 / 1,515.4 | 2,116.8 / 1,257.3 | 82.0 | 149.1 | 233.5 |

### LUBM(10) isolated pairs

Each cell is first / repeat in ms. The first three columns use eight
sections, the next three one section. The final columns are embedded.

| Query | Rows | MinIO 8 | RustFS 8 | Disk 8 | MinIO 1 | RustFS 1 | Disk 1 | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ALL | — | 2,868.8 / 940.7 | 2,302.8 / 931.6 | 1,525.1 / 1,097.4 | 765.6 / 325.2 | 569.2 / 315.4 | 455.8 / 349.1 | 1,532.7 / 1,480.3 | 4,100.9 / 1,920.5 |
| Q01 | 4 | 37.6 / 0.367 | 25.4 / 0.349 | 3.1 / 0.306 | 13.9 / 0.098 | 4.7 / 0.080 | 0.681 / 0.070 | 0.213 / 0.054 | 87.4 / 14.9 |
| Q02 | 28 | 211.6 / 81.5 | 193.6 / 77.6 | 162.4 / 85.0 | 48.9 / 18.7 | 32.9 / 18.1 | 26.7 / 18.8 | 282.6 / 281.6 | 144.4 / 47.7 |
| Q03 | 6 | 33.9 / 0.419 | 24.4 / 0.378 | 3.0 / 0.341 | 12.4 / 0.097 | 4.1 / 0.092 | 0.652 / 0.085 | 0.222 / 0.062 | 84.1 / 16.6 |
| Q04 | 34 | 60.9 / 6.6 | 39.6 / 6.0 | 9.6 / 6.0 | 22.5 / 0.914 | 10.2 / 0.868 | 1.8 / 0.808 | 1.0 / 0.590 | 100.8 / 19.9 |
| Q05 | 719 | 77.5 / 34.1 | 60.8 / 33.1 | 36.7 / 33.5 | 12.2 / 3.7 | 9.8 / 3.7 | 4.6 / 3.8 | 5.9 / 3.2 | 108.3 / 13.1 |
| Q06 | 99566 | 316.0 / 189.5 | 263.7 / 186.8 | 235.9 / 188.1 | 166.1 / 115.6 | 131.7 / 111.4 | 125.8 / 113.0 | 153.0 / 129.4 | 708.5 / 356.8 |
| Q07 | 67 | 52.4 / 3.9 | 36.9 / 3.7 | 6.9 / 3.6 | 14.8 / 0.532 | 6.2 / 0.504 | 1.3 / 0.483 | 1.3 / 0.433 | 95.7 / 8.7 |
| Q08 | 7790 | 581.1 / 148.4 | 450.1 / 138.8 | 222.8 / 140.5 | 140.4 / 35.5 | 98.2 / 35.3 | 48.5 / 35.6 | 109.2 / 82.1 | 374.3 / 184.5 |
| Q09 | 2540 | 483.1 / 278.6 | 383.4 / 279.0 | 559.6 / 446.8 | 110.1 / 54.2 | 81.2 / 54.7 | 139.5 / 82.8 | 858.9 / 883.1 | 1,421.5 / 816.2 |
| Q10 | 4 | 49.0 / 0.361 | 26.0 / 0.337 | 3.1 / 0.289 | 12.1 / 0.083 | 4.8 / 0.086 | 0.674 / 0.067 | 0.344 / 0.054 | 79.2 / 2.9 |
| Q11 | 224 | 186.0 / 1.8 | 116.2 / 1.7 | 12.4 / 1.6 | 18.9 / 0.507 | 13.5 / 0.493 | 2.2 / 0.476 | 2.1 / 0.953 | 87.0 / 8.3 |
| Q12 | 15 | 311.3 / 38.3 | 211.0 / 34.2 | 54.4 / 34.6 | 51.4 / 3.6 | 38.2 / 3.5 | 7.8 / 3.6 | 4.3 / 2.2 | 111.1 / 19.1 |
| Q13 | 33 | 253.3 / 2.3 | 179.1 / 2.1 | 20.2 / 1.9 | 32.6 / 0.291 | 23.0 / 0.286 | 3.0 / 0.265 | 0.456 / 0.177 | 87.6 / 4.6 |
| Q14 | 75547 | 244.2 / 152.5 | 213.6 / 155.0 | 179.3 / 153.1 | 108.8 / 86.8 | 104.2 / 85.0 | 92.3 / 86.1 | 111.5 / 97.7 | 589.7 / 393.0 |

### LUBM(1) isolated pairs

Each cell is first / repeat in ms. The first three columns use eight
sections, the next three one section. The final columns are embedded.

| Query | Rows | MinIO 8 | RustFS 8 | Disk 8 | MinIO 1 | RustFS 1 | Disk 1 | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ALL | — | 537.2 / 78.1 | 336.0 / 76.5 | 143.6 / 84.5 | 211.7 / 42.4 | 115.9 / 45.1 | 53.9 / 43.0 | 209.5 / 179.4 | 1,908.0 / 477.5 |
| Q01 | 4 | 22.4 / 0.305 | 12.9 / 0.286 | 1.9 / 0.275 | 11.1 / 0.086 | 4.0 / 0.080 | 0.476 / 0.063 | 0.208 / 0.053 | 91.1 / 15.5 |
| Q02 | 0 | 22.3 / 2.0 | 15.3 / 1.9 | 7.1 / 1.9 | 8.1 / 0.397 | 3.5 / 0.406 | 0.880 / 0.379 | 22.2 / 19.2 | 86.2 / 15.4 |
| Q03 | 6 | 21.9 / 0.368 | 13.0 / 0.362 | 1.9 / 0.339 | 9.1 / 0.093 | 3.4 / 0.090 | 0.401 / 0.074 | 0.218 / 0.061 | 87.2 / 14.5 |
| Q04 | 34 | 39.0 / 4.0 | 24.4 / 4.0 | 8.7 / 4.6 | 15.2 / 0.750 | 7.2 / 0.712 | 1.3 / 0.618 | 1.1 / 0.592 | 110.9 / 8.5 |
| Q05 | 719 | 32.6 / 4.0 | 22.4 / 3.9 | 10.0 / 4.0 | 11.5 / 1.3 | 6.9 / 1.3 | 1.9 / 1.3 | 5.4 / 3.2 | 111.0 / 15.7 |
| Q06 | 7790 | 32.5 / 12.3 | 25.9 / 12.3 | 17.3 / 13.2 | 18.5 / 9.0 | 13.2 / 9.0 | 9.6 / 9.1 | 12.3 / 10.8 | 147.9 / 18.4 |
| Q07 | 67 | 30.6 / 3.2 | 19.9 / 3.2 | 5.4 / 3.2 | 14.7 / 0.489 | 5.8 / 0.497 | 1.1 / 0.465 | 1.3 / 0.448 | 106.0 / 20.8 |
| Q08 | 7790 | 88.0 / 23.6 | 61.2 / 23.2 | 32.2 / 23.6 | 34.3 / 18.3 | 27.3 / 19.0 | 19.6 / 18.0 | 82.0 / 74.3 | 371.4 / 181.6 |
| Q09 | 208 | 77.4 / 16.9 | 40.2 / 16.4 | 33.1 / 22.6 | 22.4 / 4.7 | 10.3 / 4.6 | 8.4 / 4.9 | 65.9 / 58.6 | 237.9 / 107.3 |
| Q10 | 4 | 35.3 / 0.307 | 15.4 / 0.297 | 1.9 / 0.269 | 15.3 / 0.076 | 4.0 / 0.077 | 0.461 / 0.062 | 0.384 / 0.053 | 88.5 / 14.3 |
| Q11 | 224 | 34.0 / 0.532 | 19.2 / 0.518 | 2.8 / 0.489 | 8.5 / 0.282 | 3.6 / 0.277 | 0.699 / 0.275 | 2.1 / 1.0 | 90.4 / 10.2 |
| Q12 | 15 | 50.4 / 0.757 | 28.9 / 0.735 | 5.3 / 0.680 | 11.1 / 0.229 | 4.6 / 0.221 | 0.839 / 0.205 | 3.8 / 2.1 | 106.1 / 17.6 |
| Q13 | 1 | 19.1 / 0.162 | 10.9 / 0.151 | 1.7 / 0.135 | 8.3 / 0.060 | 2.9 / 0.063 | 0.359 / 0.050 | 0.169 / 0.040 | 83.4 / 14.7 |
| Q14 | 5916 | 31.4 / 9.1 | 23.5 / 9.0 | 13.3 / 9.4 | 15.3 / 6.9 | 10.2 / 6.7 | 7.4 / 6.7 | 9.4 / 8.0 | 142.9 / 18.9 |

## Measurement and checks

The 18 matrices contain **5,356 verified query executions**. Workers
checked the projected variables, row count and SHA-256 of the sorted
binding multiset against the independent SQLite references for
[one](../../lubm/answers.json) and [ten](../../lubm/ten/answers.json)
universities. They cover 173,606 and 2,160,529 ground triples respectively
after materialization. Q2 returns 0 / 28 rows and Q9 returns 208 / 2,540.
The query files, oracle, input, layout pins, object hashes and prior worker
were matched against the earlier five-arm manifests. The two single-pattern
queries Q6 and Q14 delegate to the stock evaluator. The other twelve use
compact bindings, with translation across section dictionaries. All
noncyclic queries retained their previous physical plan IDs.

The runners rotate query and engine order. The timer covers parsing,
planning, execution and collecting all projected RDF strings. It excludes
process startup, reader open, JSON serialization and checking. Raw records
also include open time and the s3graph catalog request. A fresh process
does not flush the OS or service caches. The client watchdog uses peak
RSS (OS high-water and 2 ms sampling) with a 256 MiB, 120 s per-process
limit. Server memory is excluded. Oxigraph 0.5.14 opens RocksDB read-only.
Blazegraph 2.1.6 RC uses a private journal copy, OpenJDK 21 and a 96 MiB
heap. Small samples and separate service runs make minor differences
inconclusive. These workloads guided the optimization.

Both S3 endpoints used local HTTPS on macOS arm64. MinIO ran on
127.0.0.1 port 9000 and RustFS 1.1.0 on a temporary loopback port.
Staging verified all object contents under a unique prefix for each layout.
Both servers confirmed empty prefixes after removing 9, 2, 2, 9 and 33
objects respectively across their five layouts. There was no WAN,
distributed cluster, database import or concurrent writer in these timings.

## Regression tests

The release suite passed 152 tests with default features and 131 without
them. Four additional planner diagnostics passed, including the large
overlap and spill test. The W3C subset passed 68 read cases per policy
and 61 updates. All 68 read cases delegated to the standard evaluator.
Cycle coverage comes from LUBM, a separate triangle enumerator over
six pattern orders, the bridge and parallel-edge test, and the two
[dense multi-section tests](../../../tests/planner_cost.rs).

The mixed-size regression demonstrates why zero repeat GETs are specific
to this benchmark. With a one-byte coalescing threshold one section fits
in the whole-section cache. The warm plan changes from `L(L(0,2),1)`
to `L(L(2,1),0)` and reads two previously unused index pages (6,866
bytes total, one POS and one SPO). It decodes zero additional dictionary
bytes. With two larger sections, known local predicate IDs and the same
plan, the test also checks zero repeat GETs.

## Reproduction

Follow the [fixture instructions](../../../benches/lubm/README.md).
Use the prepared one- and ten-university inputs, generated queries,
embedded stores and compiled BlazeLubm class. Rebuild the single-section
snapshots with the current release CLI to include bound-value statistics.
Use `sections.py` without predicate partitioning for the other snapshots.
Use absolute paths for all environment variables below. Keep the previous
Hypergraph release worker as `PRIOR`. To reconstruct its behavior from
current source in a disposable copy, omit the assignment to
`graph.cycle_edges` in Graph::extract and rebuild the benchmark worker.
A zero mask bypasses the cost, cardinality and read changes. The order-only
diagnostic retains that assignment and omits the geometric-mean adjustment
and speculative read budget. The archived prior worker predates the
diagnostic flags.

```sh
H="$PWD/benches/lubm"
cargo build --release --locked --manifest-path "$H/Cargo.toml" --features trace --bin sg-lubm
BIN="$CARGO_TARGET_DIR/release/sg-lubm"
OXI="$CARGO_TARGET_DIR/release/oxi-lubm"
CLI="$CARGO_TARGET_DIR/release/s3graph"
for n in 1 10; do
  python3 "$H/sections.py" "$CLI" "$OUT/$n" "$OUT/$n-8" 8
  for s in session stream; do
    trials=5
    if [ "$s" = stream ]; then trials=3; fi
    (cd "$OUT/$n" && python3 "$H/planner_matrix.py" "$BIN" "$OUT/disk-$n-$s" \
      --series "$s" --trials "$trials" --variant "prior=$PRIOR" \
      --oxigraph "$OXI" --blazegraph "$BLAZE_JAR" \
      --engines prior hypergraph oxigraph blazegraph)
  done
done
python3 "$H/sections.py" "$CLI" "$OUT/1" "$OUT/1-32" 32
for layout in 10-8 1-8 1-32 10; do
  trials=5
  series=stream
  if [ "$layout" = 10-8 ]; then trials=3; fi
  if [ "$layout" = 10 ]; then series=without9; fi
  (cd "$OUT/$layout" && python3 "$H/planner_matrix.py" "$BIN" "$OUT/disk-$layout-$series" \
    --series "$series" --trials "$trials" --variant "prior=$PRIOR" --engines prior hypergraph)
done
# Repeat separately for each local TLS server with the loopback environment
# described in the previous study and a distinct BACKEND output label.
for layout in 10-8 1 10 1-8 1-32; do
  trials=5
  if [ "$layout" = 10-8 ]; then trials=3; fi
  (cd "$OUT/$layout" && python3 "$H/remote_planner.py" "$BIN" "$OUT/$BACKEND-$layout" \
    --trials "$trials" --variant "prior=$PRIOR" --engines prior hypergraph)
done
# Audit raw runs or an archived directory with runs.jsonl.gz.
python3 "$H/cycle_report.py" evidence/hypergraph/cycles/minio/10-8-stream evidence/lubm/ten/answers.json
for q in q02 q09; do
  (cd "$OUT/10-8" && "$BIN" --planner hypergraph --s3-cost --stream "queries/$q.rq")
done
```
