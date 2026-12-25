# Transactional RDF packing and DKG engine comparison

[Transaction format and API](TRANSACTIONS.md#packing-rdf-across-graphs) · [Earlier DKG control](DKG_GET.md) · [Rust runner](benches/dkg_get.rs) · [SELECT trials](evidence/dkg-pairs.jsonl.gz) · [INSERT trials](evidence/dkg-insert.jsonl.gz) · [Disk and MinIO runs](evidence/dkg-pack.jsonl.gz) · [Checks and memory](evidence/dkg-pack-checks.json)

On this dataset packing reduced cross-graph range reads. An 8 MiB target
gave the fewest physical objects. The 64 KiB target had the lowest
cross-graph median on loopback MinIO. A single fixed graph still needed
one RDF GET. For writes, the number of commits mattered much more than
the number of triples in one insert.

## Input and validation

The same 544 local public SWM testnet exports as in the [earlier
run](DKG_GET.md#what-was-tested) contain 2,523,009 quads. The exporter
omitted graph names. We assigned each document its snapshot-key IRI in
all three stores. The common N-Quads stream SHA-256 was
`2fc3b5f5e660a32df320d64383135b2e04e1ca08c123c8ee3c9955a85d76c72d`.
These snapshots contain repeated long strings and no blank nodes.
The results apply to this data and these operations.

We reused the previously checked s3graph version 544 with routing
summaries and fresh local copies of the matching Oxigraph and Blazegraph
stores. Both foreign engines ran again. Their imports were outside the
timings. All 1,204 timed SELECT answers matched the pinned sorted RDF
bindings, including projection order and multiplicity. The 8 MiB packed
version and a separate copy after retention were each checked against
all 2,523,009 source quads graph by graph. No raw terms are in the evidence.

Apple M3, macOS, Rust 1.93.0, native Oxigraph 0.5.14 with RocksDB 10.9.1,
Blazegraph 2.1.6-SNAPSHOT with OpenJDK 21.0.9. Embedded APIs, no SPARQL
HTTP endpoint. The only object server was local HTTPS MinIO. All 36
temporary prefixes (21 reads/replays and 15 writes) were verified empty.
Process creation, fixture staging, cleanup and answer comparison are
excluded. OS and server caches remained enabled. All times are in ms.
Totals are paired medians, so individual columns need not add up.

## INSERT DATA

Each trial started from a fresh copy of the same populated store. The
s3graph copy had the shared 8 MiB layout at version 545. We used one
previously absent benchmark graph. The first triple or all 804 triples
came from the unchanged 105,916-byte document 0294. These are new quads
using terms already in the dataset. We measured one triple, one batch of
804, and the same 804 in 16 contiguous batches of 50 or 51. Each SPARQL
request commits separately. No CLEAR, compaction or GC is in the timer.
The source-derived new graph matched after reopening in all 60 trials.
The harness checks the request hashes and exact sorted RDF tuples.

Five independent trials per row. The local order rotates. MinIO is a
separate series. Write includes SPARQL parsing through successful API
return. For 16 commits it sums the 16 intervals for each trial. Open
covers the writable handle. MinIO defers connecting to storage until
the first request. Verification gets its own handle or process.

| Case | Engine | Open | Write | Open + write | Max worker RSS MiB |
| --- | --- | ---: | ---: | ---: | ---: |
| one | disk | 16.021 | 39.479 | 55.272 | 7.500 |
| one | minio | 0.111 | 9.182 | 9.280 | 89.891 |
| one | oxigraph | 42.595 | 0.119 | 42.702 | 17.719 |
| one | blazegraph | 310.651 | 96.723 | 407.374 | 105.359 |
| batch | disk | 15.386 | 41.391 | 56.378 | 9.031 |
| batch | minio | 0.110 | 13.008 | 13.119 | 91.750 |
| batch | oxigraph | 49.762 | 4.458 | 54.329 | 21.688 |
| batch | blazegraph | 295.903 | 198.912 | 493.748 | 119.906 |
| many | disk | 16.449 | 520.269 | 533.617 | 13.125 |
| many | minio | 0.115 | 96.892 | 97.004 | 94.766 |
| many | oxigraph | 38.762 | 4.783 | 43.670 | 18.844 |
| many | blazegraph | 296.756 | 418.625 | 715.381 | 126.984 |

Here `disk` and `minio` mean s3graph. RSS is for the measured worker.
The Rust worker also stages the disposable copy and reopens it for
verification. The Oxigraph and Blazegraph verification processes are
separate. The runner checks each process against 256 MiB. The MinIO
server and orchestration process are excluded.

### What the commit acknowledges

The engines use their own commit defaults. These measurements compare API
acknowledgments. They do not establish identical power-loss guarantees.

- Local s3graph calls `sync_all` on each staged file and the parent
  directory. A new single-graph insert publishes a data object, a version
  pack and HEAD. This entails six sync calls in the normal disk path.
- The tested Oxigraph Rust wrapper creates default RocksDB write options.
  Its linked RocksDB has `WriteOptions.sync = false`. The harness adds
  no per-commit flush. Oxigraph close occurs outside the commit timer.
- Blazegraph uses DiskRW and explicit `commit()` after each request.
  The pinned jar reports `DEFAULT_FORCE_ON_COMMIT = ForceMetadata`.
- MinIO acknowledges writes through the local HTTPS object API. Its
  backing storage and synchronization policy are separate from s3graph's
  direct file path. The results do not predict WAN performance.

### Local MinIO write requests

| Case | GET | PUT | DELETE | Read B | Written B |
| --- | ---: | ---: | ---: | ---: | ---: |
| One triple | 6 | 4 | 1 | 213,841 | 23,972 |
| One batch | 6 | 4 | 1 | 229,568 | 39,699 |
| 16 batches | 109 | 64 | 16 | 780,273 | 282,773 |

Each commit creates a pin, writes data and version metadata, publishes
HEAD conditionally and releases the pin. Reads include dependency checks.
The GET count varies with tree paths and history. Packing existing graphs
does not eliminate this publication cost. One batch cut the s3graph disk
write time by 12.6× and MinIO write time by 7.4× compared with 16 commits.
Only the single batch makes all 804 quads visible at once.

## SELECT on local disk

Seven fresh processes per configuration and query, with rotated order.
Both SPARQL patterns select `https://schema.org/name`. The fixed graph
has the largest result for this predicate. The variable query matches 273
graphs. The text paths open a general snapshot or store, then parse and
materialize the same SPARQL text twice. These rows are the direct engine
comparison. The prepared controls include parsing and selective catalog
loading in open and reuse the parsed query on repeat. The split control
sets the grouped read limit to zero, disabling both page and section
grouping. Peak RSS is the highest per-process peak in the seven runs.

### GRAPH ?g, 1,645 rows

| Reader | Open | First | Open + first | Repeat | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| loose / text | 8.590 | 17.573 | 26.521 | 7.192 | 50.484 |
| packed / text | 7.946 | 15.114 | 23.148 | 7.338 | 50.578 |
| Oxigraph | 2.181 | 16.651 | 18.874 | 7.333 | 47.750 |
| Blazegraph | 304.036 | 119.606 | 425.817 | 10.062 | 121.969 |
| loose / prepared | 9.520 | 17.497 | 27.483 | 7.461 | 50.516 |
| packed / prepared | 7.751 | 14.937 | 23.854 | 7.001 | 50.359 |
| packed / split | 8.861 | 17.083 | 26.626 | 7.062 | 50.547 |

### Fixed graph, 101 rows

| Reader | Open | First | Open + first | Repeat | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| loose / text | 7.480 | 0.470 | 7.944 | 0.271 | 9.609 |
| packed / text | 7.959 | 0.452 | 8.423 | 0.267 | 9.000 |
| Oxigraph | 2.137 | 0.926 | 3.124 | 0.297 | 18.594 |
| Blazegraph | 312.127 | 80.237 | 402.825 | 15.483 | 112.781 |
| loose / prepared | 5.669 | 0.413 | 6.080 | 0.264 | 6.359 |
| packed / prepared | 6.237 | 0.423 | 6.654 | 0.269 | 6.547 |
| packed / split | 7.759 | 0.463 | 8.271 | 0.277 | 9.875 |

In the text comparison Oxigraph won both open-plus-first timings.
The variable repeat was effectively tied. Blazegraph had the largest
opening cost. The s3graph variable text path went from 321 to 156 RDF
reads. On the same packed snapshot, disabling both types of grouping
took 333 RDF reads. The grouped response carried 1,059 gap bytes.
The reader still decoded 34,222,612 bytes in all three layouts.

## Packing and range requests

The Rust transaction runner starts each series with the existing database
handle and pool, an empty metadata cache and a fresh prepared reader.
These timings exclude handle creation. This differs from the fresh
process comparison above. Three isolated trials per backend and treatment,
with the object size sweep run after the initial series. Treat small
timing differences cautiously. All same-reader repeats used zero reads.
The cold total covers open and first query. GETs exclude the pin PUT
and close DELETE. Bytes are client payloads for metadata and RDF.

`default` is the production shared cache and lazy reader. `all` is the
previous four-optimization treatment, including catalog repacking.
`packed` uses an 8 MiB target. `packed-rdf` repeats that layout, then
merges the updated graph after replay. Smaller targets are explicit
controls. The target bounds new packs. Larger segments stay independent.
The Objects column counts all active RDF objects.

### GRAPH ?g

| Mode | Objects | Meta GET | RDF GET | Total GET | MinIO B | MinIO cold | Repeat | Disk cold |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| default | 544 | 35 | 321 | 356 | 1,506,073 | 65.821 | 7.115 | 33.810 |
| all | 544 | 2 | 321 | 323 | 1,505,198 | 64.449 | 6.614 | 34.006 |
| packed-64k | 259 | 8 | 177 | 185 | 1,494,176 | 55.559 | 7.603 | 24.355 |
| packed-256k | 96 | 8 | 158 | 166 | 1,487,565 | 61.013 | 7.831 | 18.942 |
| packed-1m | 28 | 8 | 156 | 164 | 1,484,422 | 80.040 | 7.035 | 17.897 |
| packed | 4 | 8 | 156 | 164 | 1,483,381 | 88.618 | 6.914 | 20.132 |
| packed-rdf | 4 | 8 | 156 | 164 | 1,483,380 | 85.989 | 7.054 | 18.555 |

### Fixed graph

| Mode | Objects | Meta GET | RDF GET | Total GET | MinIO B | MinIO cold | Repeat | Disk cold |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| default | 544 | 4 | 1 | 5 | 48,240 | 2.915 | 0.281 | 1.050 |
| all | 544 | 2 | 1 | 3 | 244,910 | 3.073 | 0.280 | 2.292 |
| packed-64k | 259 | 4 | 1 | 5 | 216,396 | 3.276 | 0.293 | 1.707 |
| packed-256k | 96 | 4 | 1 | 5 | 209,785 | 3.971 | 0.288 | 2.029 |
| packed-1m | 28 | 4 | 1 | 5 | 206,642 | 3.749 | 0.253 | 1.563 |
| packed | 4 | 4 | 1 | 5 | 205,601 | 3.782 | 0.257 | 1.561 |
| packed-rdf | 4 | 4 | 1 | 5 | 205,600 | 3.706 | 0.257 | 1.523 |

A shared object can still need many independent page reads. The 8 MiB
layout reduced total GETs by 54% but increased median MinIO latency by
35%. The 64 KiB target reduced GETs by 48% and median latency by 16%.
This sweep does not isolate a server-side cause. Fixed-graph transfer
rose because the publication rewrote many segment leaves and opening
fetches the latest version pack. The default pack target remains 8 MiB.
Choose a target explicitly when optimizing for a particular workload.

### One-time maintenance

| Mode | GET | PUT | DELETE | Read B | Written B | MinIO ms | Disk ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| all | 37 | 3 | 1 | 459,029 | 228,596 | 30.953 | 41.974 |
| packed-64k | 534 | 109 | 1 | 11,564,762 | 5,764,327 | 297.618 | 1,338.356 |
| packed-256k | 629 | 75 | 1 | 32,982,105 | 16,469,693 | 468.007 | 1,166.148 |
| packed-1m | 609 | 31 | 1 | 52,266,292 | 26,110,215 | 516.542 | 768.749 |
| packed | 585 | 7 | 1 | 52,265,251 | 26,109,174 | 487.242 | 545.810 |
| packed-rdf | 585 | 7 | 1 | 52,265,250 | 26,109,173 | 452.712 | 537.667 |

The 8 MiB pass verified 544 old segments and four new packs. It wrote
exactly 25,925,644 RDF bytes and added zero RDF padding. At 64 KiB the
534 maintenance GETs equal just over three savings of 171 GETs per
cross-graph read. That calculation ignores PUTs, byte costs and latency.

### Update replay

The replay clears and restores the same graph in 16 commits using only
its 804 original triples. This is controlled fragmentation, separate from
the pure insertion test. Packed trials start replay with the packed
neighbours still active. After replay `packed-rdf` merges the 16 new
segments of this graph only. It costs 31 GETs, four PUTs, one DELETE
and 18.429 ms on MinIO. Both the fragmented and final RDF views matched
version 544. Historical queries, reopen and per-operation I/O are in the
raw logs. Each row gives the final state after its selected maintenance.

| Mode | Fixed GET | Variable GET | Fixed ms | Variable ms |
| --- | ---: | ---: | ---: | ---: |
| default | 21 | 374 | 4.349 | 65.219 |
| all | 3 | 323 | 2.878 | 55.624 |
| packed-64k | 21 | 205 | 4.025 | 49.191 |
| packed-256k | 21 | 186 | 4.611 | 53.805 |
| packed-1m | 21 | 184 | 4.282 | 77.355 |
| packed | 21 | 184 | 4.646 | 82.882 |
| packed-rdf | 5 | 168 | 2.779 | 72.855 |

## Stored bytes and retention

| Store | Logical bytes | Allocated bytes | RDF objects on disk |
| --- | ---: | ---: | ---: |
| s3graph v544, all versions | 33,460,293 | 35,942,400 | 544 |
| s3graph v545, all versions | 59,570,050 | 62,062,592 | 548 |
| s3graph v545, latest only | 27,004,478 | 27,131,904 | 4 |
| Oxigraph | 1,167,361,075 | 1,167,433,728 | — |
| Blazegraph | 1,092,419,584 | 980,172,800 | — |

Only a separate s3graph copy underwent GC with keep=1. It removed 1,033
objects. Metadata still includes receipts and shared tree pages. Other
stores retain their own indexes and journal policies. APFS allocation
counts can include shared blocks. The input is especially compressible.
The numbers are specific to these stores and retention policies.

## Reproduction

Use the local fixture and the lazy template from the [earlier
guide](DKG_GET.md#reproduction). Build from the project root. Keep the
source files private. The commands assume a fresh working directory,
JDK 21, RocksDB through pkg-config, and the pinned Blazegraph jar.
The [Rust runner](benches/native/README.md) supersedes the original harness.

```sh
export ROOT="$PWD" DKG_INPUT="$PWD/work/side-testnet"
export CARGO_TARGET_DIR="$ROOT/target"
sh benches/native/build.sh --dkg --oxigraph
export BENCH_RUN="$ROOT/target/release/bench-run"
# Export DKG_BIN as the absolute path of the reported bench executable.
export OXI_BIN="$ROOT/target/release/oxi-lubm"
mkdir work/dkg-repro
cd work/dkg-repro
cp -R "$ROOT/work/dkg-get/lazy" loose
cp -R loose packed
"$ROOT/target/release/s3graph" tx packed pack --id dkg-pack
"$DKG_BIN" verify packed "$DKG_INPUT" packed
cp -R "$DKG_INPUT/db" rocks
cp "$DKG_INPUT/quads.jnl" blaze.jnl
javac -proc:none -cp "$BLAZE_JAR" -d . "$ROOT/benches/lubm/BlazeLubm.java"
"$BENCH_RUN" embedded dkg . pairs.jsonl --worker "$DKG_BIN" --dkg "$DKG_INPUT" \
  --arms loose-text,packed-text,loose-prepared,packed-prepared,packed-split,oxigraph,blazegraph --trials 7
"$BENCH_RUN" embedded insert . insert-disk.jsonl --worker "$DKG_BIN" \
  --dkg "$DKG_INPUT" --arms disk,oxigraph,blazegraph --trials 5
cp -R packed gc-proof
"$ROOT/target/release/s3graph" tx gc-proof gc --keep 1
for mode in packed default all packed-rdf packed-256k packed-64k packed-1m; do
  "$DKG_BIN" disk "$mode" "$DKG_INPUT" "$ROOT/work/dkg-get" >"disk-$mode.jsonl"
done
```

If the reference stores are absent, prepare a fresh `rocks` directory
with `"$OXI_BIN" load-nq` in the directory containing graphs.nq.
For a fresh journal in that same directory run
`java -Xmx2g -Dbenchmark.quads=true -cp ".:$BLAZE_JAR" BlazeLubm load`.
These are separate fixture-build steps outside query worker budgets.

For S3 use only the [private local MinIO configuration](benches/README.md#local-minio-matrix).
Repeat the disk loop with backend and output prefix `minio`. Run
`"$BENCH_RUN" embedded insert . remote.jsonl --arms minio --worker "$DKG_BIN" --dkg "$DKG_INPUT"` separately. Each remote
worker verifies the namespace is empty before staging and after cleanup.
The file `dkg-pack.jsonl.gz` contains 804 operation records from 42
trials, `dkg-pairs.jsonl.gz` contains 98 fresh processes and
`dkg-insert.jsonl.gz` contains all 60 write series. For a retention
check, copy packed to a disposable directory, run `tx <copy> gc --keep 1`
only there, and repeat the full verification on that copy.
