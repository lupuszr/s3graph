# Reverse lookup for shared graph inserts

An optional in-memory index maps a graph ID to the immutable shared INSERT
objects that include that graph. It needs no new S3 objects or persistent
format changes. Enable it on a shared store with

```sh
s3graph serve ./trial --shared-inserts --reverse-index
```

For Rust, call `with_reverse_index(true)` on the `GraphDatabase` returned
by `Database::into_shared_inserts(None)`. A server using the same layout
without the feature can read and write concurrently. The CLI requires
`--shared-inserts`. The Rust setting is a no-op on other storage layouts.
See [the earlier write experiment](../wide-writes/README.md) for setup
and the other three switches.

## Scope and consistency

A scoped writer or live query with one provable graph reads two prefixes
in parallel. One holds this graph's local additions, removals and tips.
The other holds all shared inserts. The reader intersects the latter
with postings for the requested graph. Discovery still enumerates all
shared receipt names, so a workload dominated by shared objects gets
less pruning. Cold discovery can read every shared catalog. Only new
or uncached owners need decoding later. History, full snapshots, global
barriers and broad queries keep full discovery or their pinned cut. Local
numbered reads still validate the whole snapshot to preserve bookmark
identity. A live query with projection dependencies also uses full discovery.

The two responses must describe one possible state. If every returned key
was already known to exist before both probes started, append-only keys
and complete listings prove that the sets coexisted at the start. Otherwise
a second round must return the same two sets. Differences cause a conflict
and normal retry. Each paged listing or local directory traversal still
requires two matching passes. The existing gate checks remain in force.
This reasoning relies on complete, strongly consistent LIST and on retaining
immutable receipt and slot keys. It would need revisiting if GC deleted them.

A bounded LRU retains at most 8,192 positive key witnesses. A cache miss can
require an extra observation. The separate reverse map retains at most 32,768
graph/receipt pairs. It admits complete catalogs only and validates any
uncached receipts via the ordinary catalog reader. This bound can make a very
large store spend more time on uncached catalogs. Posting hits are intersected
with the observed IDs before applying local consumption, restores and masks.
There are no negative cache entries, network calls under index locks, or
background writers.

## Experiment

A/B release build based on 571d9b9, local MinIO over HTTPS with a 25 ms
delay per S3 request. Both arms use `--shared-inserts --direct-move
--parallel-publish --defer-fold`. Only the treatment adds `--reverse-index`.
The [private write workload](../wide-writes/README.md#workload) is unchanged.
There are three paired rounds, alternating order, with the long runs starting
with the opposite arm to the short runs. Fresh prefixes and servers, identical
seed, 732,253 input records, 16,404 named graphs. Three consecutive saves of
12 documents in each short run, 256 sequential mixed documents per long run.
The measurements exclude startup, fixture upload, snapshot creation and
verification. After restart, each of the 12 trial snapshots returned the same
reference row count and digest across the 28 affected graphs. No query text,
names or private payloads are included here.

All numbers are medians across rounds. For the short test each round first
takes the median of its three saves. P95 uses nearest rank per series. For a
12-request save this is the maximum. CPU and RSS refer to the s3graph process
including startup and all saves in its trial, excluding MinIO. Some test and
compiler activity overlapped the write experiment. Small timing differences
are inconclusive. GET includes LIST. Traffic is HTTP body bytes at the S3 proxy.

| Workload | Index | Time (ms) | Range (ms) | P95 (ms) | GET | LIST | PUT | Download (B) | LIST (B) | Upload (B) | Peak RSS (MiB) | CPU (ms) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 12 requests | off | 1,221.8 | 1,163.8–1,443.7 | 315.2 | 24 | 7 | 17 | 109,554 | 57,446 | 99,522 | 24.4 | 99.1 |
| 12 requests | on | 1,244.4 | 1,217.2–1,429.2 | 320.3 | 30 | 13 | 17 | 59,738 | 26,884 | 99,528 | 23.8 | 115.3 |
| 256 requests | off | 32,367.7 | 31,514.0–32,782.6 | 367.2 | 598 | 149 | 378 | 9,029,786 | 8,168,926 | 3,330,077 | 32.0 | 763.8 |
| 256 requests | on | 30,518.1 | 29,449.4–31,190.8 | 362.5 | 725 | 276 | 378 | 4,676,492 | 3,815,632 | 3,330,881 | 31.6 | 840.6 |

## Paged discovery control

Use one fresh store. Submit 1,050 separate single-graph INSERT DATA requests
for unrelated named graphs, then 32 INSERT DATA requests each touching two
unrelated graphs. Last, insert one triple into both the target and an auxiliary
graph in a single request. Use three alternating pairs of new servers. Each
runs this query once cold and three times warm on the same store. Cold here
means a fresh s3graph process, with MinIO still running. Each query must
return just integer 1. A separate live peer then adds 2 in a shared receipt
and removes 1 in the target. The indexed reader must return [1, 2], then [2].

```sparql
SELECT ?v WHERE { GRAPH <urn:target> { <urn:s> <urn:p> ?v } }
```

| Read | Index | Time (ms) | GET | LIST | Download (B) | LIST (B) |
|---|---|---:|---:|---:|---:|---:|
| First | off | 1,190.37 | 39 | 4 | 903,047 | 829,954 |
| First | on | 316.16 | 39 | 4 | 99,791 | 26,698 |
| Repeat | off | 238.90 | 6 | 4 | 830,114 | 829,954 |
| Repeat | on | 94.00 | 4 | 2 | 13,509 | 13,349 |

[Aggregates](medians.json), [write samples](samples.json), [read samples](select.json).
`abcd` is the control, `abcdr` includes the reverse index. Operation triples
are request count, uploaded bytes and downloaded bytes. CPU in the raw write
samples is seconds, CPU in the aggregates is milliseconds.

## Interpretation

For 256 updates the treatment won all three pairs. The median time fell
5.7%, while downloaded bytes fell 48.2%. The 127 extra GETs were all LISTs.
Each scoped observation split one complete listing into two concurrent
prefix listings. The short save showed no consistent latency gain. The
feature is opt-in because smaller responses can increase request costs.

At 1,083 insert objects the unfiltered list took two pages and needed a
second matching traversal. Both narrower lists fit on one page. The cold
reader also fetched 33 shared catalogs in groups of at most eight, while
the ordinary path loaded them sequentially. Thus the 3.77x first-query
speedup combines concurrency with pruning. Repeats used cached catalogs
and took 60.7% less time on this selective synthetic workload. This does
not predict general SPARQL latency or the cost of cross-graph queries.
