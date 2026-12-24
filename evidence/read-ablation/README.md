# Sharing RDF reads across HTTP requests

[All timings and resources](results.md) · [Medians and trial times](summary.json) · [Reproduction](../../benches/full/README.md#independent-http-read-controls) · [Server and Rust options](../../HTTP.md#sharing-immutable-reads)

One release executable ran all six conditions on a loopback HTTPS RustFS
1.1.0 server on Apple M3, macOS 15.5, Rust 1.93.0. The all-off control
uses the same build, caching policy for metadata, group commit and query
planner as the other conditions. All four new switches default to off.
The comparison measures read options within the build. Earlier HTTP runs
supply reference answers only.

## Results

The 16 MiB RDF range cache delivered the largest repeatable reduction in
storage traffic. Every serial repeat with the cache enabled needed just
one HEAD read per query. The pin PUT and DELETE per query also remain.
A single user running the 14 LUBM 10 queries again saved 1,485 GETs and
about 550 ms with just the cache. Decompression, scans, joins and response
serialization still run.

| Repeat, one client | Baseline ms | Cache ms | Singleflight ms | Shared pool ms | Reduced diagnostics ms | All four ms | GETs, baseline / all |
|---|---:|---:|---:|---:|---:|---:|---:|
| DKG agents | 1851.0 | 1696.7 | 1915.8 | 1863.4 | 1842.7 | 1712.0 | 567 / 4 |
| LUBM 1 | 702.9 | 668.4 | 660.2 | 646.5 | 691.9 | 650.3 | 162 / 14 |
| LUBM 10 | 2024.0 | 1473.7 | 2010.8 | 2010.8 | 1967.3 | 1488.4 | 1499 / 14 |

The reduced diagnostics setting changed repeat medians by −0.4%, −1.6%
and −2.8% in these three workloads. Three trials give little evidence
for a durable latency gain this small. Singleflight cannot merge any
requests in the serial runs. Neither LUBM fixture initialized the shared
RDF prefetch pool. Variations under those controls help show timing noise.

### Concurrency and first reads

Eight simultaneous clients used the same query. Each value covers the
entire wave from barrier release until the final response body arrived.

| Workload | First ms, baseline / all | Repeat ms, baseline / all | First GETs, baseline / all | Repeat GETs, baseline / all |
|---|---:|---:|---:|---:|
| DKG COUNT | 2696.9 / 2880.3 | 2532.5 / 2369.7 | 1348 / 183 | 1344 / 8 |
| LUBM 1 Q8 | 258.5 / 248.9 | 221.2 / 204.3 | 145 / 27 | 144 / 8 |
| LUBM 10 Q8 | 759.7 / 1381.9 | 725.3 / 470.7 | 2538 / 326 | 2536 / 8 |
| Synthetic 32-object projection | 355.2 / 193.3 | 183.8 / 175.5 | 266 / 42 | 264 / 8 |

The LUBM 10 Q8 first wave regressed in every trial with all four switches
(1,278–1,638 ms vs 755–768 ms). s3graph CPU rose from 2,755 to 5,747 ms,
while RustFS CPU fell from 1,051 to 216 ms. Cache alone took 1,037 ms.
Singleflight alone took 742 ms and avoided 477 reads. These observations
locate the increased CPU cost in the reader process. They do not establish
which code path accounts for it. The combined repeat was 35.1% faster.
The first DKG wave also slowed down by 6.8%.

The synthetic control makes 32 individual commits in distinct graphs so
the reader has work for parallel prefetch. On the first concurrent wave
the shared pool alone cut wall time by 43.0% with unchanged GETs. Singleflight
alone reduced GETs from 266 to 86. All four cut them to 42. The combined
serial repeat of this small control was slower (55.1 vs 36.9 ms) with
a wide 32.1–108.0 ms range.

## Resource accounting

The LUBM 10 serial repeat used 1,559 vs 1,077 ms of combined CPU and
296 vs 366 MiB combined RSS with all four. s3graph alone rose from
148 to 174 MiB. The LRU charge was 8.54 MiB. RustFS remained alive
throughout the fixture, so its evolving RSS and file caches contribute
to inter-trial differences. In the concurrent DKG repeat, cumulative
CPU fell from 14.06 to 12.61 seconds and combined RSS remained near
1.4 GiB. A bounded cache does not bound each query's working memory.

CPU sums user and system deltas for the s3graph and RustFS processes.
RSS sums their separately sampled peaks (50 ms cadence plus endpoints)
within each trial. This can miss short peaks and the two process peaks
may occur at different times. Each table column takes its own median.
The client is excluded. Serial CPU and RSS samples span the suite including
intervals between timed requests. Latencies exclude response validation and
metrics requests.

GETs and KiB in cover S3 requests and response payloads including metadata.
HTTP response sizes, pin PUT bytes, DELETE counts and resource split are
in the raw files. Disk I/O comes from macOS per-process counters. Cached
reads can register zero physical bytes. The complete RustFS data directory
was sampled before and after reads. Each fixture retained the same number
of objects and payload bytes. All four temporary prefixes were verified
empty on cleanup.

## Procedure and checks

A fresh s3graph process opens the same immutable fixture per mode, trial and
client count. The first pass starts with empty application caches. RustFS
and OS caches persist. The second pass runs immediately on the same
s3graph process. Mode order rotates across three trials. There are six
conditions, four fixtures, two client counts, two passes and three trials.
The 288 timed passes returned 2,340 successful responses.

The 136-request replay produced the 203,882-triple agents graph. The four
queries and both sets of 14 pinned LUBM queries match the
[original HTTP suites](../http-full/README.md). Both LUBM loads used
175,000-line batches. All 2,016 DKG and LUBM responses matched the prior
s3graph, Oxigraph and Blazegraph RDF answer references. The extra 324
responses matched the deterministic 32-row projection. Checks use unordered
RDF binding hashes including multiplicity. Byte-identical repeats reuse
the prior validated body hash. Timing starts at the HTTP request and
includes the entire JSON body. No public endpoints or live DKG nodes were
used. The server did not cache query answers.

[Agents](agents.jsonl.gz) · [LUBM 1](lubm1.jsonl.gz) · [LUBM 10](lubm10.jsonl.gz) · [Synthetic control](fanout.jsonl.gz) · [Storage and cleanup](inventory.jsonl.gz)


## Validation

The release test suite passed 183 tests. The four separately invoked W3C
runners logged 265 successful checks on the pinned suite. Formatting and
all-target, all-feature Clippy checks passed. The read-specific tests cover
LRU eviction, shared backing allocations, in-flight errors and retries, page
integrity, masks, pinned readers, restore, GC, worker reuse and HTTP row totals.
