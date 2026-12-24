# Streaming HTTP inserts on RustFS

[All 50 cases, restarts and parallel uploads](results.md) · [Metrics and inventories](summary.json) · [HTTP behavior](../../HTTP.md#streaming-uploads) · [Reproduction](../../benches/full/README.md#http-upload-memory)

Eight simultaneous 50.58 MB SPARQL requests used 74.5% less peak s3graph
RSS and 64.4% less peak RSS including RustFS. The combined physical footprint
fell 72.3%. Time to the last acknowledgement fell 12.7% in these two trials,
while total CPU time rose 33.4%. A single request of the same size used
29.4% less s3graph RSS and took 11.4% longer.

In the original suite, the new build had lower combined peak RSS in
24 of 50 cases and lower elapsed time in 32. Among the 14 write cases
the counts were 6 and 7 respectively. Case 201 adds the eight simultaneous
requests separately. The main benefit is controlling the largest peaks.

## Buffered → streaming

Memory columns are MiB. Application RSS covers s3graph. Combined figures
include the local RustFS process.

| Workload | App RSS | Combined RSS | Combined footprint | Elapsed ms | Combined CPU ms |
|---|---:|---:|---:|---:|---:|
| Eight 50.58 MB requests | 752.6 → 192.0 | 875.1 → 311.7 | 617.8 → 171.2 | 2,728.4 → 2,382.7 | 3,194.8 → 4,263.4 |
| One 50.58 MB request | 125.9 → 88.9 | 265.0 → 230.7 | 114.3 → 73.3 | 513.9 → 572.5 | 413.5 → 485.1 |
| LUBM 10, N-Quads | 208.3 → 83.2 | 355.4 → 252.1 | 145.3 → 114.0 | 7,284.7 → 7,157.1 | 5,505.2 → 5,496.1 |
| 136 DKG requests | 125.5 → 104.1 | 257.7 → 258.0 | 122.6 → 104.9 | 7,083.6 → 6,497.5 | 3,906.1 → 4,863.6 |
| 6.92 MB, one graph | 37.3 → 38.9 | 173.6 → 177.6 | 68.0 → 69.3 | 212.8 → 253.2 | 135.0 → 150.2 |
| 6.92 MB, 100 graphs | 35.1 → 30.0 | 171.6 → 168.0 | 73.8 → 70.1 | 202.0 → 244.6 | 126.1 → 147.1 |
| 10.60 MB, 100 replicas | 46.2 → 34.9 | 187.5 → 178.9 | 86.1 → 80.4 | 266.5 → 332.7 | 173.5 → 187.7 |
| 804 triples | 11.5 → 12.1 | 117.5 → 137.8 | 53.6 → 53.9 | 126.3 → 119.9 | 25.5 → 25.1 |

The LUBM 10 import sends 2,160,529 triples as 13 N-Quads requests with at
most 175,000 triples each. Memory fell substantially with little change
in total CPU or elapsed time. The 136-request DKG replay skipped the same
1,629,981 duplicate triples on both builds. It used 17.1% less app RSS
while combined RSS was effectively unchanged. DKG elapsed times varied
from 5.90 to 8.27 seconds before and 5.74 to 7.26 seconds after.

## Storage and CPU costs

| Workload | GET | PUT | Read MiB | PUT MiB | Disk writes MiB |
|---|---:|---:|---:|---:|---:|
| Eight 50.58 MB requests | 26.0 → 26.0 | 27.0 → 27.0 | 15.50 → 18.27 | 15.48 → 18.26 | 15.7 → 18.4 |
| One 50.58 MB request | 4.0 → 4.0 | 5.0 → 5.0 | 1.92 → 2.28 | 1.92 → 2.28 | 2.0 → 2.3 |
| LUBM 10, N-Quads | 64.0 → 64.0 | 65.0 → 65.0 | 30.69 → 30.69 | 30.52 → 30.52 | 31.0 → 31.0 |
| 136 DKG requests | 622.5 → 658.0 | 263.0 → 285.0 | 9.63 → 9.69 | 8.31 → 8.25 | 9.3 → 9.3 |
| 6.92 MB, one graph | 4.0 → 4.0 | 5.0 → 5.0 | 0.91 → 0.91 | 0.91 → 0.91 | 1.0 → 1.0 |
| 6.92 MB, 100 graphs | 4.0 → 4.0 | 5.0 → 5.0 | 1.01 → 1.01 | 1.01 → 1.01 | 1.1 → 1.1 |
| 10.60 MB, 100 replicas | 4.0 → 4.0 | 5.0 → 5.0 | 2.95 → 2.95 | 2.95 → 2.95 | 3.0 → 3.0 |
| 804 triples | 3.0 → 3.0 | 4.0 → 4.0 | 0.03 → 0.03 | 0.03 → 0.03 | 0.1 → 0.1 |

For the long-literal fixture, smaller independently sorted dictionaries
increase retained object payload from 2.014 MB to 2.389 MB. The following
full export needs 94 GETs instead of 71 and took 778 ms instead of 720 ms.
The eight-client test retained 19.15 MB instead of 16.23 MB. Batching
decisions can also change when requests finish preparation at different
times. Request counts include metadata and verification. The s3graph
disk-write counter stayed at zero on the long-literal tests. Highly
compressible content and deferred writes make that a poor proxy for
scratch-space demand. A separate regression test forces a spill with
less compressible input.

The [fixed-window control](plain) used the same 64 KiB input chunks and
8 MiB target. The final build prefers a newline in the latter half of a
full window, leaving the remainder for the next parse. The grammar still
decides which tokens are complete. For a single 50.58 MB request,
combined CPU time went from 738 to 485 ms and wall time from 850 to
573 ms. Average app RSS went from 75.4 to 88.9 MiB. With eight requests,
combined CPU time went from 6.60 to 4.26 seconds. These differences
measure the whole path. They do not isolate individual allocator or
parser functions.

## Comparison with the Oxigraph HTTP adapter

| Workload | RSS with RustFS | Oxigraph RSS | HTTP ms with RustFS | Oxigraph HTTP ms |
|---|---:|---:|---:|---:|
| Eight 50.58 MB requests | 311.7 | 2,565.0 | 2,382.7 | 17,155.5 |
| One 50.58 MB request | 230.7 | 685.1 | 572.5 | 989.9 |
| LUBM 10, N-Quads | 252.1 | 985.8 | 7,157.1 | 13,705.9 |
| 136 DKG requests | 258.0 | 1,627.0 | 6,497.5 | 24,044.0 |
| 6.92 MB, one graph | 177.6 | 325.4 | 253.2 | 562.2 |
| 6.92 MB, 100 graphs | 168.0 | 273.8 | 244.6 | 522.3 |
| 10.60 MB, 100 replicas | 178.9 | 309.2 | 332.7 | 573.9 |
| 804 triples | 137.8 | 30.3 | 119.9 | 5.0 |

The 50 standard Oxigraph cases reuse the original recordings. Case 201
uses two fresh runs with the identical eight-client driver and PyOxigraph
0.5.14 HTTP adapter. This adapter reads the whole body and converts it
to a Python string before calling Store.update. Its process includes
Python and RocksDB. This is a comparison of these HTTP deployments on
one host. There is no remote network or distributed RustFS cluster.

The two new Oxigraph measurements took 20.38 s and 13.93 s, with
2,288 and 2,842 MiB RSS respectively. Physical footprints reached 3,295
and 3,330 MiB. The 16 GiB host was under memory and disk pressure. System
swap use rose by about 2.5 GiB between the pre-test check and the first
trial. Free disk space dropped below 1 GiB during both trials. These
system observations cannot attribute swap to a single process. Treat
the latency gap as specific to this host and adapter. The two corresponding
streaming trials took 2.15 s and 2.62 s. Final logical RocksDB size was
956.81 MB in both runs. RustFS retained about 19.15 MB of test object
payload, excluding filesystem overhead and service metadata.

Across the standard 50 cases, s3graph plus RustFS had lower RSS in 33,
lower physical footprint in 32 and lower elapsed time in 13. Counting
s3graph alone would omit the storage service.

## Validation

The main report checked 468 RDF results across the buffered and streaming
builds and archived Oxigraph. Case 201 added six grouped-count checks and
48 complete 80,400-row export checks. The intermediate streaming control
matched the final answers, including restart controls and parallel
readbacks. All 54 recorded RustFS fixtures and four development pilot
fixtures reported zero objects remaining in their isolated prefixes.

Formatting, Clippy with all targets and features, and a check with no
default features passed. The release test suite passed 201 tests. Both
opt-in activity stress tests and all 265 W3C harness executions also
passed. Upload regressions include split Unicode, syntax at chunk
boundaries, truncated bodies, oversize requests, compound updates,
spilled N-Quads, blank-node scope, receipt compatibility and an intervening
delete that forces a stale group to retry.

## What changed

The [HTTP receiver](../../src/server/upload.rs) sends borrowed frame slices to
a parser through a bounded channel. Large direct updates now do most of the
parse and sorting work before admission to the publisher. The
[transaction layer](../../src/tx/upload.rs) stages private dictionaries and
sorted ID rows. A retry reuses the candidate rows and checks current graph
membership again. The client still receives one acknowledgement per logical
transaction. An interrupted upload cannot commit a syntactically valid
prefix.

The staging target is 8 MiB of estimated graph, term and ID storage per
worker. Each compressed replay stream rolls from memory to an anonymous
temporary file above 2 MiB. SPARQL retains compressed source for grammar
fallback. Requests with unknown length need the original bytes for the
length-prefixed receipt hash. The raw and prepared streams may coexist.
The fast path avoids retaining a full uncompressed request. Canonical terms
are borrowed while parsing and unique terms copied into each live batch.
Sorting, blank-node maps, compression, membership, physical object creation
and validation use additional memory. Neither the batch target nor the
replay threshold bounds process RSS. Direct bodies up to 512 KiB keep the
buffered path. Forms, queries and general updates still require full input.
See [upload limits and fallback](../../HTTP.md#streaming-uploads).

## Method and reproducibility

Use the [upload benchmark instructions](../../benches/full/README.md#http-upload-memory)
to rebuild, rerun or validate the archives. Each cell is the arithmetic
mean of two trials. The buffered control already has the
[membership optimization](../membership-ids/README.md). Comparing directly
against the earlier committed release would include that separate change.

The per-build order was buffered, fixed-window streaming, then streaming
with preferred newline boundaries. Each used two full trials, a 30-second
idle sample in the second trial, and two eight-client tests on fresh stores.
The fixed-window runs are archived in [plain](plain). The timing samples
exclude development pilots. No RSS cap was enforced. The operating system
file cache, CPU frequency and other processes were uncontrolled. Two
measurements describe these runs and cannot establish small changes in
latency. Tests within one fixture share a live process. For example, the
14 LUBM queries inherit state from the import.

All s3graph storage used isolated local HTTPS RustFS 1.1.0 instances. Each
run checked its own prefix after cleanup. The HTTP adapter, local RocksDB
and PyOxigraph version follow the [original comparison](../compare50/README.md).
Each graph in the eight-client test has a distinct IRI and the same 80,400
triples. The request content comes from the pinned long-literal fixture.
Eight established connections start at one barrier and send 32 KiB chunks
with Content-Length, totaling 404,616,680 bytes. The timed interval ends at
the last HTTP response. Verification then checks grouped counts and exports
all eight graphs separately. Those readbacks run outside the timed interval.

The macOS sampler measures the server at the operation boundaries and about
every 10 ms. It records the maximum simultaneous sum for combined RSS and
physical footprint. Sampling can miss short peaks. CPU is cumulative process
time across cores. Disk writes are process counters within the interval and
can miss deferred I/O. They differ from PUT bytes and retained object size.
Client allocations, including the request generator, are excluded. The
archives contain aggregate measurements and answer digests. Original RDF,
credentials and object contents stay outside the report.
