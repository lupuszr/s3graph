# Transactional GET costs on DKG testnet data

[Benchmark](benches/dkg_get.rs) · [Raw measurements](evidence/dkg-get.jsonl.gz) · [Process memory](evidence/dkg-get-memory.jsonl) · [Synthetic control](GET_COST.md) · [Storage protocol](TRANSACTIONS.md)

The [packing follow-up](DKG_PACK.md) measures shared RDF objects and reruns
both reference engines on the same input.

The fixed-graph query dropped from 36 GETs to 5 with the default reader
and to 3 after repacking the catalog. The default reader transferred only
48,240 B versus 244,911 B after repacking. Across graphs the same predicate
matched 273 independent RDF objects. All four optimizations left 321 RDF
GETs and reduced metadata GETs from 35 to 2. These runs do not demonstrate
a speedup for the original cross-graph query.

## What was tested

The fixture consists of 544 public SWM snapshot exports from a local DKG
testnet node, totaling 1,436,717,301 bytes and 2,523,009 unique quads
within their assigned graphs. The serializer omits graph names. As in the
[earlier comparison](README.md#one-predicate-across-544-named-graphs),
each graph IRI is `urn:sha256:<snapshot-key>`. These are document boundaries.
They cannot identify the original context graphs. The files are local
snapshots. Their inventory order has no assumed chronological meaning.

Each initial database has 544 commits in inventory order, with one
INSERT DATA per document. Each graph has a single segment. All original
files fit without splitting. Both template builds checked the ordered
canonical N-Quads byte stream against SHA-256
`2fc3b5f5e660a32df320d64383135b2e04e1ca08c123c8ee3c9955a85d76c72d`.
A separate verification pass streamed every graph from each template,
compared every graph name and the sorted per-row N-Triples SHA-256
digests to its source file, and checked the total count.

| Template | RDF bytes | All 544 version packs, B | Build seconds | Peak RSS B |
| --- | ---: | ---: | ---: | ---: |
| Original B+ tree | 25,925,644 | 7,309,108 | 44.13 | 242,057,216 |
| With subtree summaries | 25,925,644 | 7,534,553 | 51.21 | 229,294,080 |

These are single local builds. The figures exclude the 96-byte HEAD,
locks and filesystem allocation. Routing summaries added 225,445 B
across the retained packs. Each trial started from a fresh isolated copy
of the corresponding template. MinIO fixture staging and cleanup were
outside operation timings.

The two existing reference queries project `?s ?name` in graph 294
(the original test's graph with the most matches) and `?g ?s ?name`
across all graphs. Both use `<https://schema.org/name>`. The benchmark
pins the exact query file bytes and compares every sorted binding
multiset including duplicates, projection order and RDF term serialization
to the source-derived answers used in the earlier Oxigraph and Blazegraph
comparison. Those engines were not rerun. All 1,152 SELECT executions
passed across 48 trials. The expected counts were 101 and 1,645.

## Treatments and timing

- `base` uses the existing persistent B+ tree, with all four changes disabled.
- `cache` shares verified metadata between snapshots with an 8 MiB budget.
- `lazy` uses subtree summaries and query-specific catalog selection.
- `rdf` invokes the small-segment pass at eight eligible segments per graph.
- `metadata` invokes the catalog pass at four distinct active packs.
- `default` uses the current shared cache and lazy reader with no maintenance.
- `default-rdf` adds only the RDF pass to the default reader.
- `all` adds both passes to the default reader.

Each backend and mode ran three times, using Rust 1.93.0 release binaries
on macOS 15.5, Apple M3. The two default controls were added after the
initial six. For each layout the harness verifies graph, segment and
quad counts and performs a full metadata open outside the timed queries.
For each cold case it clears shared metadata and creates a new reader.
OS caches, MinIO caches and connections stay warm. Each remote open
creates a pin with a six-byte PUT. Closing sends one DELETE outside the
pair time. The timings are medians in milliseconds. Pair is the median
of each trial's open plus first SELECT. Open includes parsing and catalog
selection. The first and warm SELECTs include materializing the result.
The comparison and hashing run outside the timers. All warm SELECTs
on the same reader used zero reads on disk and MinIO. Three trials
cannot establish tail behavior or a reliable ranking for small differences.

## Original layout

The first pass tests each policy on the original 544 graphs. Only the
metadata pass publishes a change here. The RDF pass finds no graph with
multiple segments. Unless labeled disk, costs are client-side MinIO
medians. Read bytes combine metadata and RDF payloads.

### Fixed graph, 101 rows

| Mode | Meta GET | RDF GET | Read B | Open | First | Pair | Warm | Disk pair | Disk warm |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 35 | 1 | 245,266 | 6.192 | 0.695 | 6.887 | 0.289 | 2.832 | 0.251 |
| cache | 35 | 1 | 245,266 | 6.315 | 0.760 | 6.954 | 0.314 | 3.083 | 0.252 |
| lazy | 4 | 1 | 48,240 | 2.052 | 0.650 | 2.725 | 0.253 | 0.838 | 0.252 |
| rdf | 35 | 1 | 245,266 | 6.635 | 0.720 | 7.355 | 0.302 | 2.974 | 0.254 |
| metadata | 2 | 1 | 244,148 | 3.926 | 0.706 | 4.632 | 0.293 | 3.687 | 0.255 |
| default | 4 | 1 | 48,240 | 2.051 | 0.660 | 2.711 | 0.279 | 0.849 | 0.238 |
| default-rdf | 4 | 1 | 48,240 | 1.985 | 0.653 | 2.629 | 0.270 | 0.870 | 0.247 |
| all | 2 | 1 | 244,911 | 2.233 | 0.832 | 2.934 | 0.273 | 2.172 | 0.245 |

Lazy selection reduced the reader's candidate set from 544 segments to
one. With the default cache and lazy reader, one cold open reads 31,920 B
of metadata and the SELECT reads 16,320 B. Combining all four reads
228,591 B of metadata because the reader fetches the whole repacked root.
The lower GET count costs about five times as many total bytes.

### All graphs, 1,645 rows

| Mode | Meta GET | RDF GET | Read B | Open | First | Pair | Warm | Disk pair | Disk warm |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 35 | 321 | 1,505,554 | 6.260 | 56.354 | 62.595 | 6.895 | 33.143 | 6.436 |
| cache | 35 | 321 | 1,505,554 | 6.485 | 57.999 | 64.098 | 6.969 | 33.432 | 6.602 |
| lazy | 35 | 321 | 1,506,073 | 6.106 | 57.669 | 63.747 | 6.590 | 33.084 | 6.530 |
| rdf | 35 | 321 | 1,505,554 | 6.333 | 60.303 | 66.636 | 7.772 | 34.073 | 6.915 |
| metadata | 2 | 321 | 1,504,436 | 4.078 | 58.174 | 61.833 | 6.877 | 34.750 | 6.958 |
| default | 35 | 321 | 1,506,073 | 6.139 | 57.014 | 63.238 | 6.853 | 30.372 | 6.191 |
| default-rdf | 35 | 321 | 1,506,073 | 6.342 | 60.890 | 67.232 | 7.463 | 30.281 | 6.436 |
| all | 2 | 321 | 1,505,199 | 3.725 | 61.171 | 64.896 | 7.691 | 33.439 | 6.359 |

The 273 matching segments require 321 data reads and 1,276,608 RDF
bytes. The exact postings already eliminate other segments before RDF
I/O. The lazy reader reduces candidates to 273 but cannot skip enough
metadata ranges to reduce cold GETs in this layout. The first query
decodes 34,222,612 B in each mode.

### Reopen and history

Cells show metadata + RDF GETs / paired MinIO ms. Reopen creates a new
reader on the same Database with its metadata cache retained. Historical
opens version 295, which first includes graph 294. The final column reads
the original version 544 after replay and maintenance.

| Mode | reopen_fixed | reopen_variable | historical_fixed | original_version_variable |
| --- | ---: | ---: | ---: | ---: |
| base | 35 + 1 / 7.165 | 35 + 321 / 58.010 | 22 + 1 / 5.742 | 37 + 321 / 55.822 |
| cache | 1 + 1 / 3.824 | 1 + 321 / 52.202 | 22 + 1 / 6.009 | 37 + 321 / 61.715 |
| lazy | 4 + 1 / 2.529 | 35 + 321 / 56.540 | 4 + 1 / 3.084 | 37 + 321 / 55.249 |
| rdf | 35 + 1 / 7.570 | 35 + 321 / 56.869 | 22 + 1 / 5.419 | 37 + 321 / 58.479 |
| metadata | 2 + 1 / 4.699 | 2 + 321 / 53.702 | 22 + 1 / 6.526 | 37 + 321 / 57.274 |
| default | 1 + 1 / 1.639 | 1 + 321 / 52.885 | 4 + 1 / 2.790 | 37 + 321 / 56.796 |
| default-rdf | 1 + 1 / 1.693 | 1 + 321 / 51.430 | 4 + 1 / 2.858 | 37 + 321 / 56.611 |
| all | 1 + 1 / 1.823 | 1 + 321 / 70.256 | 4 + 1 / 3.628 | 37 + 321 / 61.644 |

## Controlled fragmentation on real triples

There is no observed update log in the export. Every mode restores the
original active roots at version 544. It then replaces graph 294 with
the same 804 triples, in the same order, using 16 contiguous batches
of 50 or 51 rows. The first transaction clears and inserts atomically.
All 16 batches contain matches. No new RDF terms were generated.
The resulting layout has 559 segments. The harness verifies the exact
RDF diff is empty between v544 and both the fragmented and final views,
including creation or deletion of empty graphs. Maintenance is explicit
and runs once after the last batch where enabled.

### Fixed graph after replay

| Mode | Meta GET | RDF GET | Read B | Open | First | Pair | Warm | Disk pair | Disk warm |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 38 | 16 | 261,972 | 6.892 | 1.647 | 8.539 | 0.362 | 5.245 | 0.619 |
| cache | 38 | 16 | 261,972 | 7.425 | 2.117 | 9.542 | 0.382 | 6.139 | 0.651 |
| lazy | 5 | 16 | 56,967 | 2.328 | 1.674 | 4.002 | 0.362 | 1.402 | 0.410 |
| rdf | 37 | 1 | 244,801 | 6.186 | 0.637 | 6.800 | 0.253 | 3.184 | 0.410 |
| metadata | 2 | 16 | 261,738 | 3.732 | 1.794 | 5.539 | 0.374 | 5.027 | 0.458 |
| default | 5 | 16 | 56,964 | 2.198 | 1.719 | 3.849 | 0.378 | 2.275 | 0.731 |
| default-rdf | 4 | 1 | 40,073 | 2.056 | 0.645 | 2.692 | 0.255 | 1.093 | 0.423 |
| all | 2 | 1 | 244,799 | 2.300 | 0.647 | 3.005 | 0.260 | 2.259 | 0.353 |

### All graphs after replay

| Mode | Meta GET | RDF GET | Read B | Open | First | Pair | Warm | Disk pair | Disk warm |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 38 | 336 | 1,522,260 | 6.404 | 53.107 | 59.149 | 6.951 | 23.782 | 7.171 |
| cache | 38 | 336 | 1,522,260 | 7.309 | 58.415 | 66.675 | 6.989 | 26.255 | 8.024 |
| lazy | 38 | 336 | 1,522,950 | 6.266 | 51.067 | 57.413 | 6.617 | 22.750 | 7.514 |
| rdf | 37 | 321 | 1,505,089 | 8.011 | 50.746 | 58.757 | 6.536 | 25.346 | 7.490 |
| metadata | 2 | 336 | 1,522,026 | 3.906 | 51.204 | 54.817 | 6.881 | 23.245 | 7.011 |
| default | 38 | 336 | 1,522,947 | 6.190 | 50.280 | 56.470 | 6.706 | 26.542 | 7.468 |
| default-rdf | 37 | 321 | 1,506,056 | 6.153 | 49.451 | 55.497 | 6.531 | 25.328 | 9.024 |
| all | 2 | 321 | 1,505,087 | 3.870 | 51.602 | 55.262 | 6.544 | 23.555 | 6.797 |

### New commits and retained views

The first column reopens the fixed graph after priming a metadata view
at batch 15 and publishing batch 16, before maintenance. The middle
columns reopen each final view. The last column opens the retained
fragmented snapshot by number after the maintenance decision. Units are
metadata + RDF GETs / paired MinIO ms.

| Mode | newer_fixed | final_reopen_fixed | final_reopen_variable | before_maintenance_fixed |
| --- | ---: | ---: | ---: | ---: |
| base | 38 + 16 / 7.979 | 38 + 16 / 7.985 | 38 + 336 / 57.830 | 38 + 16 / 8.108 |
| cache | 2 + 16 / 5.356 | 1 + 16 / 5.543 | 1 + 336 / 57.253 | 38 + 16 / 8.308 |
| lazy | 5 + 16 / 4.130 | 5 + 16 / 3.892 | 38 + 336 / 56.169 | 5 + 16 / 4.086 |
| rdf | 38 + 16 / 8.148 | 37 + 1 / 7.695 | 37 + 321 / 60.859 | 39 + 16 / 8.444 |
| metadata | 38 + 16 / 8.118 | 2 + 16 / 5.644 | 2 + 336 / 56.962 | 39 + 16 / 9.514 |
| default | 2 + 16 / 3.063 | 1 + 16 / 2.707 | 1 + 336 / 53.531 | 5 + 16 / 4.026 |
| default-rdf | 2 + 16 / 3.189 | 1 + 1 / 1.820 | 1 + 321 / 53.981 | 6 + 16 / 4.588 |
| all | 2 + 16 / 3.526 | 1 + 1 / 1.976 | 1 + 321 / 53.617 | 6 + 16 / 5.287 |

## Maintenance and write costs

The GET column includes RDF verification. The RDF subset shows how many
of those GETs read data objects. Bytes are payloads including verification,
pins and HEAD. A threshold check can read the catalog even when no
commit is published.

### Original layout

| Mode | MinIO ms | Disk ms | GET | RDF subset | PUT | DELETE | Read B | Written B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| rdf | 11.574 | 5.858 | 36 | 0 | 1 | 1 | 230,016 | 6 |
| metadata | 23.057 | 35.899 | 37 | 0 | 3 | 1 | 457,748 | 227,834 |
| default-rdf | 11.152 | 5.645 | 36 | 0 | 1 | 1 | 230,535 | 6 |
| all | 27.669 | 40.106 | 37 | 0 | 3 | 1 | 459,030 | 228,597 |

### Sixteen replay transactions

Totals sum the 16 updates within each trial, excluding the reset, cache
priming, reads and maintenance. Restoring the original roots preserves
the current receipt and history trees. Modes that repacked the initial
catalog have one extra commit in their history.

| Mode | MinIO ms | Disk ms | GET | RDF subset | PUT | DELETE | Read B | Written B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 105.927 | 552.027 | 145 | 16 | 64 | 16 | 856,994 | 284,104 |
| cache | 107.178 | 529.773 | 145 | 16 | 64 | 16 | 856,994 | 284,104 |
| lazy | 106.396 | 541.323 | 145 | 16 | 64 | 16 | 874,514 | 292,944 |
| rdf | 104.389 | 538.567 | 145 | 16 | 64 | 16 | 856,997 | 284,106 |
| metadata | 105.644 | 492.549 | 145 | 16 | 64 | 16 | 855,895 | 283,555 |
| default | 108.303 | 552.757 | 145 | 16 | 64 | 16 | 874,481 | 292,927 |
| default-rdf | 110.505 | 557.901 | 145 | 16 | 64 | 16 | 874,477 | 292,924 |
| all | 120.574 | 522.675 | 145 | 16 | 64 | 16 | 873,787 | 292,584 |

### Maintenance after replay

| Mode | MinIO ms | Disk ms | GET | RDF subset | PUT | DELETE | Read B | Written B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| rdf | 18.679 | 43.318 | 57 | 17 | 4 | 1 | 296,550 | 33,382 |
| metadata | 21.163 | 37.404 | 40 | 0 | 3 | 1 | 464,386 | 231,444 |
| default-rdf | 19.775 | 49.032 | 57 | 17 | 4 | 1 | 298,176 | 34,322 |
| all | 32.301 | 68.479 | 57 | 17 | 4 | 1 | 508,739 | 244,805 |

With the default reader, the RDF-only pass saves 16 GETs on each
subsequent cold fixed-graph read, from 21 to 5. That pass needs 57 GETs.
Four such cold reads offset its GET count, excluding PUTs, latency and
transfer costs. Repacking both trees as well reduces the cold count to
three but increases the pass from 34,322 to 244,805 written bytes.
For a workload dominated by selective reads, measure the value of fewer
requests against the cost of fetching the larger latest pack.

## Memory

Each row covers a complete three-trial process including local setup or
remote staging, maintenance, query validation and cleanup. The highest
client RSS stayed below 256 MiB across builds, verification and trials.
These are measured macOS high-water marks from `/usr/bin/time -l`.
The measurement excludes the MinIO service. No hard RSS limit was imposed.

| Mode | Disk RSS B | Disk physical B | MinIO RSS B | MinIO physical B |
| --- | ---: | ---: | ---: | ---: |
| base | 103,104,512 | 45,368,576 | 107,069,440 | 50,988,480 |
| cache | 96,321,536 | 45,073,664 | 104,628,224 | 54,625,856 |
| lazy | 95,174,656 | 45,958,272 | 110,493,696 | 54,855,424 |
| rdf | 101,007,360 | 44,565,696 | 101,236,736 | 57,017,984 |
| metadata | 117,030,912 | 45,106,368 | 105,578,496 | 55,608,640 |
| default | 99,041,280 | 47,236,480 | 102,481,920 | 54,674,880 |
| default-rdf | 104,316,928 | 45,483,136 | 106,840,064 | 58,771,200 |
| all | 110,542,848 | 49,677,632 | 111,165,440 | 55,477,824 |

## Reproduction

The [local source inventory](benches/README.md#predicate-index-comparison)
and the exact two query files are required. The repository contains
aggregate counters and hashes only. Individual bindings and the snapshot
files remain local. Use a fresh destination outside the source directory.

```sh
src=work/side-testnet
root=work/dkg-get-reproduction
mkdir "$root"
for layout in base lazy; do
  cargo bench --locked --bench dkg_get -- build "$layout" "$src" "$root/$layout"
  cargo bench --locked --bench dkg_get -- verify "$layout" "$src" "$root/$layout"
done
for mode in base cache lazy rdf metadata default default-rdf all; do
  cargo bench --locked --bench dkg_get -- disk "$mode" "$src" "$root" >"$root/disk-$mode.jsonl"
done
```

For the remote runs change the backend argument and output prefix to
`minio` after configuring the [private loopback environment](benches/README.md#local-minio-matrix).
Only `https://127.0.0.1:9000` is accepted. The driver checks an unversioned
bucket, stages only immutable transaction objects and HEAD under a fresh
random prefix, verifies the object inventory, then cleans and verifies
that prefix. All 24 temporary namespaces were confirmed empty.

For process memory, build with `cargo bench --locked --bench dkg_get --no-run`
and execute the reported binary under `/usr/bin/time -l` with the same
arguments. The compressed JSONL file has 916 records. Filter by
`backend`, `mode`, `trial`, `op` and `values.query`. Query records separate
`open_us`, `runs[0].us`, `runs[1].us` and `close_us`, each with its own
I/O counters. Build and verify records describe each template separately.
