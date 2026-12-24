# Read memory on loopback RustFS

[Full matrix](results.md) · [Per-process medians](summary.json) ·
[Reproduction](../../benches/full/README.md#read-memory-experiment) ·
[Server and Rust API](../../HTTP.md#reducing-read-memory)

For eight simultaneous DKG graph counts, using the exact count in the pinned
membership index reduced s3graph RSS from 1,352 MiB to 14 MiB. Most of this
benefit disappears when the query must read every triple. Compact duplicate
keys made those scans cheaper. A 128 MiB shared workspace saved more RAM at
a substantial cost in scratch I/O. For eight LUBM 10 Q8 joins, sharing
decoded pages alone gave the lowest RSS and elapsed time in this sample.

## Which option helps

The numbers below are sampled **s3graph RSS in MiB** on repeat runs.
Each column after control enables the indicated option alone, except the last.
The suite rows measure one client executing every query in sequence.

| Workload | Control | Index | Compact keys | Decoded LRU | Workspace | All four |
|---|---:|---:|---:|---:|---:|---:|
| DKG, 4 SELECTs | 247.1 | 229.0 | 90.8 | 233.4 | 98.8 | 74.8 |
| DKG, 8 × COUNT(*) | 1,352.0 | 14.3 | 237.7 | 1,289.6 | 167.8 | 14.8 |
| DKG, 8 × COUNT(?s) | 1,242.1 | 1,361.0 | 257.3 | 1,189.4 | 171.9 | 131.4 |
| LUBM 1, 14 SELECTs | 19.4 | 20.0 | 19.4 | 18.9 | 19.6 | 19.8 |
| LUBM 1, 8 × Q8 | 31.3 | 30.6 | 29.8 | 24.6 | 30.8 | 25.2 |
| LUBM 10, 14 SELECTs | 165.9 | 179.6 | 127.2 | 180.8 | 178.0 | 114.9 |
| LUBM 10, 8 × Q8 | 313.7 | 292.7 | 309.1 | 219.6 | 238.4 | 228.9 |
| LUBM 10, 16 × Q8 | 476.0 | 502.3 | 519.8 | 370.3 | 441.1 | 424.8 |

* **Index.** Only the unrestricted DKG COUNT(*) uses the shortcut. Eight
  simultaneous cold counts required 179 GETs in the control and 12 with
  the index alone. Both repeats still needed eight metadata GETs, with
  zero RDF GETs. The control was spending CPU and RAM recreating the set
  of visible triples. Combined server and storage CPU fell from 14.28 s
  to 0.084 s with all four enabled. A COUNT(?s) over the same pattern
  returns exactly the same integer because the subject is always bound.
  It forces a scan. Differences with only the index enabled on ineligible
  queries show run-to-run noise.
* **Compact keys.** The unrestricted scan control at eight clients took
  1,980 ms. Compact keys alone took 665 ms. The all-four configuration
  took 4,135 ms and wrote about 113 MiB from the application process.
  The DKG serial suite improved from 1,805 ms to 1,100 ms with all four.
* **Decoded LRU.** Sharing pages is useful when multiple requests hold
  the same pages. With eight Q8 clients on LUBM 10 it reduced elapsed
  time from 540 to 489 ms. With a single client, retained pages can
  increase resident memory. The decoded LRU alone raised serial LUBM 10
  RSS from 166 to 181 MiB.
* **Workspace.** At 16 clients on LUBM 10, all four together took 5,823 ms
  versus 1,070 ms for control. Roughly five million keys per wave moved
  to temporary sets. The smaller per-reader caches also increased first
  pass GETs for the LUBM 10 suite from 663 to 831. Use this setting when
  the savings justify slower scans and storage writes. It does not cap RSS.

## Two extra controls

A separate replay varied the workspace size with all other options enabled.
Eight COUNT(?s) requests on 203,882 triples took **644 ms at 187 MiB**
with shared reservations disabled. The 128 MiB setting took 4,505 ms at
123 MiB. The first tested nonzero setting without scratch writes was
448 MiB, at 712 ms and 183 MiB resident. Reservations include estimated
table slack and double counting of shared pages, and sets stop growing
when overall usage reaches half the workspace. A configured budget does
not allocate that amount up front. Actual peaks depend on data, request
overlap and allocator behavior. See [all eight settings](results.md#eight-concurrent-dkg-scans-by-workspace-mib-0-disables-reservations).

The synthetic general-reader regression inserts two sections of 130,001
triples with 10,001 duplicates and no per-triple insert filter. COUNT(*)
returned exactly **250,001** in all six runs with indexed counts disabled.
With compact keys and a 32 MiB shared workspace the repeat wrote 54,930
keys to an anonymous file, used 51 MiB RSS and took 693 ms. With compact
keys alone it used 59 MiB and took 312 ms without spilling. The old 250,000-key
guard only applies when compact keys and the workspace are both disabled.

## Include the storage process when comparing engines

These are repeat RSS peaks in MiB. The combined column adds each pass's
separate process maxima. It can overstate the simultaneous peak.

| Workload | s3graph, all four | s3graph + RustFS | Oxigraph, previous | Blazegraph, previous |
|---|---:|---:|---:|---:|
| DKG, 4 SELECTs | 74.8 | 210.3 | 187.9 | 380.5 |
| DKG, 8 × COUNT(*) | 14.8 | 157.9 | 34.9 | 135.8 |
| LUBM 1, 14 SELECTs | 19.8 | 138.3 | 48.4 | 230.0 |
| LUBM 1, 8 × Q8 | 25.2 | 167.9 | 73.0 | 439.9 |
| LUBM 10, 14 SELECTs | 114.9 | 254.1 | 186.4 | 472.2 |
| LUBM 10, 8 × Q8 | 228.9 | 397.1 | 125.6 | 457.6 |

[Previous HTTP adapter runs](previous) used the same data and queries,
three fresh processes with one repeat each on the same Mac. Those processes
include their embedded stores. They were not rerun during the memory test.
The report checks their binding digests again. Only s3graph used an object
store. The whole local stack used more RAM than Oxigraph on all six workloads.

## Method and limits

Apple M3, macOS, release binary, isolated HTTPS RustFS 1.1.0 on loopback.
The control keeps the [previous read options](../read-ablation/README.md)
enabled throughout, with 16 MiB of raw RDF caching, singleflight, a shared
prefetch pool and reduced diagnostics. Query deadline 150 s, concurrency
limit 16. The new options are indexed counts, compact keys, 32 MiB decoded
cache and a 128 MiB shared workspace. The original control disables all four explicitly. The current database
defaults enable the first three. The workspace remains off.

The main comparison used one isolated database per fixture, one fresh
s3graph process per configuration and client count, one first pass and two
repeats in that process. Mode order rotates across cases. RustFS and OS
caches persist within each fixture. The DKG fixture replays 136 ordered
updates. The 14 queries per LUBM scale use the pinned input and query files
from the [HTTP suite](../../benches/full/README.md). Concurrent waves use
a barrier and independent connections. Wall time includes the complete HTTP
response, with validation outside that interval. The serial timing sums
the requests. A parallel timing ends at the last response.

Every request was checked against recorded RDF bindings or the exact
synthetic answer. The main matrix covers 360 passes and 2,412 responses,
the workspace sweep adds 192 and the overlap test adds six. No mismatch
or request error occurred. Each fixture checked its object inventory
before and after reads and reported zero remaining objects after cleanup.

RSS is the maximum of samples at boundaries and every 50 ms. Brief peaks
may be missed. The tables report the median of the two repeated maxima.
See the JSON for maximum observed repeat RSS, individual times, separate
CPU, disk I/O, HTTP and S3 traffic. CPU uses process user plus system
time. Disk values are macOS process counters and may include background
activity or omit buffered writes. Repeats share allocator state. The
sample is too small to resolve small timing differences or tail latencies.

Raw samples include [DKG](agents.jsonl.gz), [LUBM 1](lubm1.jsonl.gz),
[LUBM 10](lubm10.jsonl.gz), [inventory](inventory.jsonl.gz),
[workspace sweep](sweep.jsonl.gz) and [overlap](spill.jsonl.gz).
