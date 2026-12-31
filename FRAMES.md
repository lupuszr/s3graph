# Independent dictionary frames on DKG snapshots

The [current defaults](#current-defaults) use 64 terms per frame and
a 64 MiB reader cache. The original matrix below held cache capacity
at 32 MiB. At that capacity, **128 terms** was a conservative choice. It added
9.2% logical storage, reduced first-query dictionary output by 33.0%
and avoided the rise in repeat requests observed at 32 and 64 terms.
**16 terms** gave the lowest repeat latency for the variable graph query
at the cost of 47.0% more storage. A small change in cache capacity
changes the conclusion. The original 512-term layout is the baseline.

[Raw pairs](evidence/frame-pairs.jsonl) · [Storage](evidence/frame-storage.jsonl) · [Cache trace](evidence/frame-trace.jsonl) · [Checks and cleanup](evidence/frame-checks.json) · [Replay](benches/README.md#dictionary-frame-comparison)

The measurements below predate [authenticated frame ranges](FORMAT.md#authenticated-frame-ranges).
They measure independent decoding with whole-page reads. New large pages
can also be fetched and verified one frame at a time.

## Workload and correctness

23 December 2026, Apple M3, macOS arm64. The same 544 unsplit snapshot
files as the [predicate experiment](PREDICATES.md) yielded 2,523,009
quads and 2,737,571 section-local terms. The serializer omitted original
graph names. The fixture uses one `urn:sha256:<snapshot-key>` per input.
The two unchanged queries select the name predicate from all named
graphs or one fixed graph. They returned 1,645 and 101 rows respectively.
All 170 pairs (340 executions) matched the same two independently checked,
sorted result digests, retaining duplicate bindings.

All five s3graph builds used the same prepared source, adaptive-v1,
prefixes, front coding every 16 terms, Zstd level 3, frequent predicate
index, one object per snapshot and zero added padding. The 512 build
reproduced the previous catalog pin. A streaming hash over each object's
index bytes, graph name, term count, length-prefixed reconstructed words
in ID order, followed by the predicate index, matched across all layouts.
For every configuration the reader fetched and verified whole pages,
then decoded just the needed frames. The reader did not issue per-frame
GETs. The explicit page-copy counter stayed zero. Zstd output and RDF
materialization still allocate memory.

## Storage

| Terms/frame | Frames | Outer table B | Dictionary payload B | Catalog B | Logical B | Change | Allocated B |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 512 | 5,722 | 0 | 3,034,481 | 80,178 | 21,214,478 | baseline | 22,429,696 |
| 16 | 171,442 | 685,768 | 12,996,852 | 81,556 | 31,178,227 | +47.0% | 32,325,632 |
| 32 | 85,789 | 343,156 | 11,318,249 | 81,189 | 29,499,257 | +39.1% | 30,797,824 |
| 64 | 43,088 | 172,352 | 7,825,925 | 80,488 | 26,006,232 | +22.6% | 27,373,568 |
| 128 | 21,675 | 86,700 | 4,983,197 | 80,557 | 23,163,573 | +9.2% | 24,473,600 |

The outer table is included in dictionary payload. All builds have
5,722 pages and 261,528,770 bytes before Zstd, including offsets.
The index uses 11,003,836 payload and 346,140 metadata bytes. Dictionary
roots take 6,749,743 bytes. Splitting frames moves existing offsets
outside compression, adds Zstd headers and limits history sharing.
At 16 terms the outer tables total 685,768 bytes, explaining only part
of the 9,962,371-byte payload increase. There is no reserved tail capacity.

Logical bytes include the catalog, 544 objects and the local 100-byte pin.
Allocated bytes use macOS st_blocks × 512. Both exclude measurement files,
directories and build scratch. S3 uploads exclude the pin. Server disk
allocation and process memory were not measured. Sizes of the local
reference databases below describe their own persistent layouts, with
different capabilities, indexes and update support.

| Reference | Files | Logical B | Allocated B |
| --- | ---: | ---: | ---: |
| Oxigraph | 30 | 1,167,361,075 | 1,167,433,728 |
| Blazegraph | 1 | 1,092,419,584 | 980,172,800 |

## I/O and decoding

First / repeat. Counts and byte volumes matched across all five trials
and the three s3graph backends. Disk issues local reads and zero HTTP
requests. GET counts include the catalog on first open. Transfer counts
are response payload before decompression, excluding TLS and HTTP overhead.
Dictionary output counts the actual bytes produced by Zstd. The outer
table stays in the borrowed input buffer.

| Query | Terms/frame | GETs | Transferred B | Zstd frames decoded | Dictionary output B | Total materialized B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| variable | 512 | 322 / 321 | 1,330,094 / 1,249,916 | 285 / 285 | 129,404,078 / 129,404,078 | 130,439,439 / 130,439,439 |
| variable | 16 | 322 / 0 | 1,431,229 / 0 | 484 / 0 | 31,422,926 / 0 | 32,458,287 / 125,491 |
| variable | 32 | 322 / 1,353 | 1,399,265 / 1,151,622 | 376 / 376 | 32,096,990 / 32,096,990 | 33,132,351 / 33,132,351 |
| variable | 64 | 322 / 1,317 | 1,357,096 / 1,133,534 | 331 / 331 | 33,187,251 / 33,187,251 | 34,222,612 / 34,222,612 |
| variable | 128 | 322 / 321 | 1,336,828 / 1,256,271 | 318 / 318 | 86,728,856 / 86,728,856 | 87,764,217 / 87,764,217 |
| fixed | 512 | 2 / 0 | 94,970 / 0 | 1 / 0 | 17,310 / 0 | 27,331 / 120 |
| fixed | 16 | 2 / 0 | 99,895 / 0 | 22 / 0 | 9,029 / 0 | 19,050 / 120 |
| fixed | 32 | 2 / 0 | 98,383 / 0 | 12 / 0 | 10,763 / 0 | 20,784 / 120 |
| fixed | 64 | 2 / 0 | 96,808 / 0 | 6 / 0 | 10,787 / 0 | 20,808 / 120 |
| fixed | 128 | 2 / 0 | 96,180 / 0 | 4 / 0 | 17,294 / 0 | 27,315 / 120 |

### Why a repeat can require more GETs

The first variable scan read 261 small objects whole and made 61 other
requests including the catalog. The reader plans prefetch using the keys
resident at planning time. Scanning earlier objects can evict a small
object before it is consumed. The ordinary page path then reads its parts
separately. At width 32, the repeat read 3 small objects whole and made
1,290 individual reads across the other 258 plus 60 other requests.
At width 64 it read 12 whole, 1,245 parts across 249 objects and 60 other
ranges. The additional requests carried fewer bytes than the first scan.

A separate **local** trace changed only the page cache cap from 32 to
34 MiB. There were zero repeat reads at 16, 32 and 64 terms. The resident
buffers required 33,190,127 B, 33,832,594 B and 34,881,387 B respectively.
The original 33,554,432-byte cache only held the first of these. At 128
and 512 terms the repeat still issued 321 reads. The 34 MiB control is
excluded from timings. This is a cache threshold specific to this query,
order and data. It does not predict the hit rate for a different workload.

## Query time and memory

All times are milliseconds. Values are medians of five fresh worker
processes. Ranges give minimum and maximum. Cold includes store open
and full first query materialization. Warm repeats on the same handle
without caching answers. Open is already part of cold. The OS and S3
server caches stayed enabled. Process startup, transport client setup,
uploads, result hashing and cleanup are outside the query timer. RSS
and macOS physical footprint show separate maxima in MiB across five
workers. The 256 MiB stop threshold covers the query worker, excluding
the object server and import. It is a watchdog rather than a kernel cap.

### All named graphs

| Engine | Terms/frame | Open | Cold | Cold range | Warm | Warm range | RSS | Footprint |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Disk | 512 | 1.52 | 34.64 | 31.19–37.46 | 31.62 | 30.10–38.50 | 142.70 | 46.84 |
| Disk | 16 | 1.57 | 19.79 | 18.57–22.94 | 7.17 | 6.97–8.53 | 47.56 | 43.94 |
| Disk | 32 | 1.54 | 19.41 | 18.00–24.21 | 24.28 | 21.71–25.67 | 72.45 | 50.56 |
| Disk | 64 | 1.50 | 18.98 | 18.37–23.52 | 22.68 | 22.11–23.88 | 80.50 | 51.13 |
| Disk | 128 | 1.54 | 25.52 | 24.48–26.98 | 24.80 | 23.94–26.06 | 104.22 | 43.53 |
| MinIO | 512 | 8.29 | 92.68 | 91.13–93.42 | 69.76 | 65.98–72.62 | 127.52 | 48.11 |
| MinIO | 16 | 8.28 | 88.58 | 76.15–97.77 | 8.00 | 7.85–8.34 | 53.63 | 47.38 |
| MinIO | 32 | 9.01 | 94.81 | 76.34–154.47 | 305.26 | 289.86–582.62 | 74.17 | 64.41 |
| MinIO | 64 | 8.97 | 79.55 | 74.25–142.57 | 294.64 | 281.77–303.53 | 74.80 | 64.53 |
| MinIO | 128 | 8.17 | 84.49 | 81.57–86.47 | 59.93 | 58.29–60.72 | 95.86 | 45.56 |
| RustFS | 512 | 8.51 | 90.27 | 83.58–119.65 | 56.47 | 50.19–59.22 | 129.94 | 49.39 |
| RustFS | 16 | 8.48 | 69.37 | 67.82–81.68 | 6.34 | 6.10–7.14 | 55.08 | 48.75 |
| RustFS | 32 | 7.94 | 73.57 | 65.36–75.04 | 143.85 | 138.52–179.22 | 71.56 | 62.95 |
| RustFS | 64 | 8.21 | 75.38 | 65.68–76.92 | 135.46 | 131.91–143.28 | 73.53 | 63.81 |
| RustFS | 128 | 8.02 | 77.00 | 75.74–83.27 | 42.12 | 40.78–47.00 | 95.36 | 48.03 |
| Blazegraph | — | 277.72 | 374.97 | 371.84–406.81 | 7.51 | 7.18–9.72 | 96.64 | 82.35 |
| Oxigraph | — | 2.25 | 19.68 | 18.78–332.76 | 8.62 | 8.17–8.80 | 60.20 | 50.16 |

### Fixed graph

| Engine | Terms/frame | Open | Cold | Cold range | Warm | Warm range | RSS | Footprint |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Disk | 512 | 1.55 | 2.01 | 1.93–2.07 | 0.26 | 0.26–0.27 | 8.06 | 4.38 |
| Disk | 16 | 1.54 | 2.02 | 1.91–2.17 | 0.26 | 0.26–0.28 | 8.05 | 4.38 |
| Disk | 32 | 1.50 | 1.95 | 1.92–2.10 | 0.26 | 0.25–0.27 | 8.05 | 4.39 |
| Disk | 64 | 1.50 | 1.95 | 1.84–1.98 | 0.27 | 0.26–0.30 | 8.00 | 4.30 |
| Disk | 128 | 1.49 | 1.95 | 1.90–2.00 | 0.26 | 0.25–0.27 | 8.02 | 4.31 |
| MinIO | 512 | 8.86 | 10.63 | 9.46–11.44 | 0.30 | 0.28–0.32 | 11.84 | 5.56 |
| MinIO | 16 | 8.61 | 9.46 | 8.99–16.70 | 0.27 | 0.27–0.30 | 11.92 | 5.64 |
| MinIO | 32 | 8.30 | 9.14 | 8.88–11.63 | 0.29 | 0.27–0.31 | 11.91 | 5.64 |
| MinIO | 64 | 8.99 | 10.23 | 8.99–12.63 | 0.28 | 0.27–0.32 | 12.11 | 5.86 |
| MinIO | 128 | 8.74 | 10.45 | 9.16–12.52 | 0.28 | 0.27–0.32 | 11.86 | 5.63 |
| RustFS | 512 | 7.70 | 8.40 | 8.22–9.24 | 0.18 | 0.18–0.23 | 13.00 | 6.74 |
| RustFS | 16 | 8.15 | 8.79 | 8.17–9.83 | 0.18 | 0.17–0.19 | 12.84 | 6.56 |
| RustFS | 32 | 8.09 | 8.78 | 8.11–8.91 | 0.18 | 0.18–0.20 | 12.98 | 6.70 |
| RustFS | 64 | 7.90 | 8.56 | 8.16–9.76 | 0.19 | 0.18–0.20 | 13.08 | 6.78 |
| RustFS | 128 | 8.32 | 9.00 | 8.66–22.00 | 0.18 | 0.18–0.20 | 13.17 | 6.94 |
| Blazegraph | — | 275.78 | 360.00 | 356.87–529.17 | 15.75 | 3.60–15.92 | 91.17 | 76.88 |
| Oxigraph | — | 2.32 | 3.34 | 3.18–31.60 | 0.37 | 0.34–0.48 | 29.88 | 19.75 |

### Limits on comparison

The measured MinIO and RustFS instances both served path-style HTTPS on
loopback. RustFS used the native macOS arm64 [1.1.0 release](https://github.com/rustfs/rustfs/releases/tag/1.1.0)
in a fresh single-directory setup, console disabled, with a temporary
private CA. MinIO used the existing local setup. Backend batches ran
sequentially. Within each s3graph batch the order of the five frame sizes
rotated across trials. Timing ranges overlap for several configurations.
The results describe these installations. Different configurations and
OS cache state preclude a general server ranking. All ten temporary
prefixes were verified empty after deleting 5,450 objects in total.
The temporary RustFS bucket and server were removed.

Oxigraph 0.5.14 ran through PyOxigraph Store.read_only on a copy of the
optimized database. Blazegraph 2.1.6 RC ran on a copy of the DiskRW quad
journal through a read-only BigdataSail connection with inference off
and OpenJDK 21.0.9. The JVM used -Xms12m -Xmx96m -Xss512k,
-XX:+UseSerialGC, -XX:TieredStopAtLevel=1, -XX:ActiveProcessorCount=2
and -XX:MaxDirectMemorySize=40m. The two stores came from the same
N-Quads export. Fresh measurements reused existing loaded stores, so
no import speed is inferred. Their drivers materialize all RDF terms
using their native bindings. The Java output was normalized outside the
timer before comparing answers. The time to open a journal and initialize
the JVM's RDF stack contributes to Blazegraph's cold figure. No server
or S3 transport is involved in either embedded database.

## Current defaults

New builds use 64 terms per independent frame. The logical page still has
up to 512 terms. Each reader allows 64 MiB of retained page buffers by
default. The library and CLI can override the limit. Existing snapshots
retain their encoding. This experiment used the `frequent` catalog and the
reader baseline. The [current query defaults](OPTIONAL.md) use the same
544 data objects and add a rare-predicate Bloom filter to the catalog.

[All 95 pairs](evidence/default64-pairs.jsonl) contain 190 verified SELECT
executions. The source snapshots, two original queries, machines, engines
and memory accounting follow the earlier matrix. Each cell reports a
median of five trials, with process peaks reported separately. The fresh
S3 runs used loopback HTTPS. The harness verified deletion of 545 objects
on each service, then shut down the temporary RustFS instance.

### All named graphs, 1,645 bindings

| Engine | Open ms | First incl. open ms | First excl. open ms | Repeat ms | Peak RSS MiB | Peak footprint MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| s3graph disk | 1.46 | 18.89 | 17.45 | 7.42 | 49.39 | 45.74 |
| s3graph MinIO | 9.45 | 97.61 | 88.23 | 7.77 | 55.53 | 49.31 |
| s3graph RustFS | 8.23 | 78.60 | 70.37 | 6.85 | 56.56 | 50.11 |
| Oxigraph | 2.13 | 19.88 | 17.75 | 8.57 | 60.48 | 50.39 |
| Blazegraph | 272.53 | 364.65 | 92.83 | 7.10 | 96.30 | 82.03 |

Independent medians need not add up. All s3graph first scans read
1,357,096 bytes in 322 ranges. The repeat needed zero reads on all
three backends. Both S3 clients therefore executed the repeat locally.
The difference between their repeat timings says nothing about the
servers' response times. The fixed graph still required two initial
requests and zero repeat requests on both S3 backends.

### Page cache control on disk

| Limit MiB | Cached B after first scan | First incl. open ms | Repeat ms | Repeat reads |
| ---: | ---: | ---: | ---: | ---: |
| 32 | 33,490,915 | 19.01 | 22.60 | 1,317 |
| 34 | 34,881,387 | 18.53 | 7.55 | 0 |
| 64 | 34,881,387 | 19.07 | 7.39 | 0 |

The ceiling leaves room for other workloads. This query only uses
33.27 MiB. It shows no clear timing advantage over the 34 MiB setting.
The smaller cache can still evict entries between prefetch planning and
use. A larger budget does not eliminate that behavior for larger scans.
The disk row above uses the separate interleaved engine comparison.

### Does reuse require identical query results?

Each worker opens its database once and executes two queries. The target
always returns graph, subject and name from all graphs. We varied the
first query, rotated the engine order and checked both sorted multisets.
The projection control leaves the graph variable in the pattern and
omits it from SELECT. Its two-column digest was derived by dropping the
graph binding from the verified three-column results. The fixed control
visits a single named graph and returns 101 rows. All values below are
target execution time in ms, excluding open.

| Engine | First query on fresh handle | After identical query | After two-column query | After fixed graph |
| --- | ---: | ---: | ---: | ---: |
| s3graph disk | 17.45 | 7.42 | 7.51 | 17.71 |
| Oxigraph | 17.75 | 8.57 | 9.36 | 16.02 |
| Blazegraph | 92.83 | 7.10 | 9.27 | 25.07 |

The projection control retains much of the gain across engines. In
s3graph it leaves zero further reads, whereas the fixed query leaves
320. s3graph evaluates SPARQL again without a result cache. These timings
cannot identify which internal caches the other engines used or isolate
engine initialization, JVM warm-up and OS caching. For the identical
repeat, s3graph's 7.17–7.70 ms range overlaps Blazegraph's 7.06–8.29 ms.
