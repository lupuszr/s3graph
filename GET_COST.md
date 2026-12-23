# GET costs for persistent snapshots

See [the DKG comparison](DKG_GET.md) for the same six treatments plus
two default-reader controls on 544 testnet snapshots.

[Driver](benches/get_cost.rs) · [Reader API](TRANSACTIONS.md#selective-snapshots-and-shared-metadata) · [Maintenance](TRANSACTIONS.md#incremental-maintenance) · [Final trials](evidence/get-cost.jsonl.gz) · [Memory](evidence/get-cost-memory.jsonl) · [Earlier trials](evidence/get-cost-first.jsonl.gz) · [Earlier memory](evidence/get-cost-first-memory.jsonl)

**Three GETs for the first SELECT, down from 138** on the fragmented
graph in this experiment. Merging its tiny segments accounts for most of
that reduction. The other 96 graphs still have one data object each.
A query matching all of those graphs needs 98 GETs with all four changes.
These counts apply to this layout and query shape.

## Treatments

Each mode uses the same persistent B+ writer, version protocol and RDF
format. The baseline disables all four options. Each single treatment
enables only the named change.

| Mode | Change |
| --- | --- |
| base | Original B+ catalog, full metadata traversal on each open |
| cache | 8 MiB database-wide LRU of verified immutable metadata buffers |
| lazy | Graph and predicate subtree filters and a query-specific reader |
| rdf | Merge small segments in one graph, starting at eight qualifying segments |
| metadata | Repack the active graph and segment trees at four or more distinct packs |
| all | Enable the four changes together |

[History fixture](HISTORY.md#fixture-and-checks), Apple M3, macOS 15.5,
Rust 1.93.0, release. Each mode and backend ran in a separate process
with three new databases. Only disk and HTTPS loopback MinIO were used.
There are 97 graphs at v1. Appends v2 through v129 add one value each
to the same subject. To preserve the exact 129 versions, maintenance
modes run one pass **inside the last commit**. The thresholds are checked
when maintenance is invoked. No scheduled or per-commit background work
is assumed. A separate standalone timing is reported below.

```sparql
SELECT ?v WHERE { GRAPH <urn:hot> { <urn:s> <urn:value> ?v } }
```

The original 9 catalog GETs and 129 data GETs reproduced on every
baseline trial. Unlike the earlier history harness, all six modes parse
the query during open, then execute the prepared algebra. Open includes
lease acquisition, HEAD, version selection, catalog selection and reader
construction. First includes evaluation and collection. Their sum is
calculated **within each trial** before taking the median. Warm replays
the same query on the same pinned reader, with zero network requests in
every mode. Each remote open also sends a six-byte PUT for a pin and each
close sends a DELETE. Close is timed separately in the raw records.

## Current version on MinIO

| Mode | Catalog GET | RDF GET | Open ms | First ms | Pair ms | Warm ms | Catalog B | RDF B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 9 | 129 | 19.683 | 25.355 | 44.623 | 0.698 | 29,326 | 77,829 |
| cache | 9 | 129 | 9.269 | 21.174 | 30.443 | 0.636 | 29,326 | 77,829 |
| lazy | 8 | 129 | 14.674 | 46.810 | 61.484 | 0.609 | 19,188 | 77,829 |
| rdf | 4 | 1 | 1.925 | 0.486 | 2.421 | 0.184 | 15,705 | 1,125 |
| metadata | 2 | 129 | 1.515 | 21.446 | 23.005 | 0.620 | 29,323 | 77,829 |
| all | 2 | 1 | 1.415 | 0.523 | 2.082 | 0.179 | 16,025 | 1,125 |

The metadata cache starts empty. Caching alone cannot save a cold GET.
The hot graph spans many leaves, so lazy selection alone saves only one
GET here. Its slower cold median recurred in both series. The query still
fetches 129 data objects. Repacking metadata alone consolidates requests
while transferring almost the same bytes. Combining all four saves
97.8% of GETs and 84.0% of read bytes for this query.

## Timing controls and disk

| Mode | First series ms | Final series ms | Disk open ms | Disk first ms | Disk pair ms | Disk warm ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 31.663 | 44.623 | 1.814 | 4.246 | 6.630 | 1.616 |
| cache | 29.952 | 30.443 | 1.702 | 5.882 | 7.164 | 1.516 |
| lazy | 44.015 | 61.484 | 1.186 | 6.182 | 8.375 | 1.593 |
| rdf | 2.374 | 2.421 | 1.233 | 0.792 | 2.025 | 0.625 |
| metadata | 23.351 | 23.005 | 1.323 | 5.978 | 8.241 | 1.291 |
| all | 1.713 | 2.082 | 0.460 | 0.286 | 0.740 | 0.189 |

The first series ran baseline through all on MinIO. After removing
redundant copies of internal references, the final series ran in reverse
order. Tables use the final build unless explicitly labeled. Both series
have identical first-query request counts. Disk uses logical file and
range reads in place of GETs. File and directory sync are part of writes.
The metadata cache is cleared for each cold case. OS and service caches,
TLS connections and thread pools are not reset. In particular, in-commit
maintenance can already have initiated parallel RDF reads before the
first timed query. Small timing differences cannot be attributed to a
specific optimization. Three trials do not characterize tail latency.

## Selective queries

Cells show metadata GETs + RDF GETs / median open and first query in ms.
Each view starts with empty reader and metadata caches. Queries run after
the initial history reads, with connections available for reuse.

| Mode | fixed | predicate | absent |
| --- | ---: | ---: | ---: |
| base | 9 + 1 / 2.678 | 9 + 96 / 11.806 | 9 + 0 / 2.570 |
| cache | 9 + 1 / 2.523 | 9 + 96 / 9.885 | 9 + 0 / 2.269 |
| lazy | 4 + 1 / 2.102 | 4 + 96 / 11.008 | 3 + 0 / 1.617 |
| rdf | 4 + 1 / 2.110 | 4 + 96 / 9.328 | 4 + 0 / 1.915 |
| metadata | 2 + 1 / 1.843 | 2 + 96 / 8.650 | 2 + 0 / 1.511 |
| all | 2 + 1 / 1.685 | 2 + 96 / 9.267 | 2 + 0 / 1.412 |

- `fixed` selects the one value for `urn:s7` with `urn:kind` in `urn:g7`.
- `predicate` selects graph and object for `urn:kind` across 96 graphs.
- `absent` asks for a predicate absent from all named graphs.

Lazy selection cuts the fixed query from ten GETs to five. For the
missing predicate it needs three instead of nine. Routing filters never
remove a positive match in these comparisons. A large repacked root may
transfer more bytes than a selective open because the entire latest
pack is fetched. For example, `fixed` reads 9,745 B with lazy alone and
16,545 B with all four, despite fewer GETs with all four.

## Reopen, advance and history

| Mode | reopen | newer | v128 | v65 | v1 |
| --- | ---: | ---: | ---: | ---: | ---: |
| base | 9 + 129 / 15.344 | 9 + 130 / 13.688 | 10 + 128 / 14.973 | 8 + 65 / 9.086 | 4 + 1 / 2.251 |
| cache | 1 + 129 / 11.931 | 2 + 130 / 11.824 | 10 + 128 / 12.541 | 8 + 65 / 7.755 | 4 + 1 / 2.239 |
| lazy | 8 + 129 / 15.973 | 8 + 130 / 15.050 | 9 + 128 / 16.716 | 7 + 65 / 9.371 | 4 + 1 / 2.344 |
| rdf | 4 + 1 / 2.389 | 4 + 2 / 2.442 | 10 + 128 / 12.726 | 8 + 65 / 7.958 | 4 + 1 / 2.188 |
| metadata | 2 + 129 / 14.723 | 4 + 130 / 13.760 | 10 + 128 / 12.832 | 8 + 65 / 9.127 | 4 + 1 / 2.386 |
| all | 1 + 1 / 1.463 | 2 + 2 / 1.821 | 9 + 128 / 12.543 | 7 + 65 / 7.844 | 4 + 1 / 2.290 |

The units are the same as above. Reopen drops the reader, then opens
the same v129 again on the same database handle. For newer, a v129
view opened by timestamp stays pinned as v130 appends one value. The
cache reuses unchanged pages and the new view sees 130 values. The
pinned view still returns 129. Only metadata is shared across readers.
The v128, v65 and v1 measurements each start with empty metadata caches.
Maintenance preserves older layouts. Historical opens can fetch more
bytes after a metadata repack. Opening and querying v1 read 20,012 B
at baseline and 30,412 B in the combined run.

## Cost of publication

The final single-triple append at v129 includes preparation, any
maintenance, publication, verification and release. Bytes and request
counts refer to the MinIO client. Acknowledged writes include HEAD,
pins, all staged objects and the immutable version pack. The RDF column
is a subset. The in-transaction RDF pass reads the newly staged segment
and its older siblings, then writes the merged object. The original
staged segment becomes collectible.

| Mode | MinIO ms | Disk ms | GET meta + RDF | PUT / DELETE | Read B | Written B | RDF written B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 6.612 | 29.544 | 5 + 1 | 4 / 1 | 14,346 | 6,822 | 605 |
| cache | 4.892 | 29.711 | 5 + 1 | 4 / 1 | 14,346 | 6,822 | 605 |
| lazy | 11.083 | 30.413 | 5 + 1 | 4 / 1 | 14,500 | 6,899 | 605 |
| rdf | 46.045 | 51.512 | 11 + 130 | 5 / 1 | 114,307 | 6,839 | 1,730 |
| metadata | 13.252 | 33.102 | 11 + 1 | 4 / 1 | 60,179 | 29,934 | 605 |
| all | 34.635 | 52.800 | 11 + 130 | 5 / 1 | 125,310 | 17,761 | 1,730 |

Total cost for all 128 appends, excluding the 97-graph seed, follows.

| Mode | MinIO ms | Disk ms | GET meta + RDF | PUT / DELETE | Read B | Written B | RDF written B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 707.701 | 4062.609 | 580 + 128 | 512 / 128 | 1,550,486 | 746,840 | 77,228 |
| cache | 782.921 | 4053.813 | 580 + 128 | 512 / 128 | 1,549,914 | 746,555 | 77,228 |
| lazy | 789.744 | 4051.841 | 580 + 128 | 512 / 128 | 1,614,825 | 778,888 | 77,228 |
| rdf | 784.986 | 4116.862 | 586 + 257 | 513 / 128 | 1,646,503 | 744,884 | 78,353 |
| metadata | 681.283 | 4207.551 | 586 + 128 | 512 / 128 | 1,595,401 | 769,494 | 77,228 |
| all | 716.780 | 4019.717 | 586 + 257 | 513 / 128 | 1,722,225 | 788,046 | 78,353 |

The combined run costs 135 extra GETs and one extra PUT over the 128
appends. A single subsequent cold hot-graph query saves 135 GETs.
This request-count comparison excludes storage time, payload costs and
the extra PUT. It does not predict a latency or billing break-even point.
The benefit depends on reuse before the next round of fragmentation.

### Standalone maintenance

After the v130 reads the harness retains three versions, restores the
fragmented v128 data as v131 and invokes a standalone pass at v132.
This includes opening the write transaction, validation, publication,
the pin lifecycle and all new-object verification. Only maintenance
treatments run this step.

| Mode | MinIO ms | Disk ms | GET meta + RDF | PUT / DELETE | Read B | Written B | RDF written B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | — | — | — | — | — | — | — |
| cache | — | — | — | — | — | — | — |
| lazy | — | — | — | — | — | — | — |
| rdf | 16.616 | 32.293 | 13 + 129 | 4 / 1 | 110,880 | 4,632 | 1,074 |
| metadata | 6.196 | 21.111 | 13 + 0 | 3 / 1 | 56,708 | 27,683 | 0 |
| all | 17.354 | 35.102 | 13 + 129 | 4 / 1 | 121,883 | 15,554 | 1,074 |

The standalone metadata pass never transfers RDF. A combined standalone
pass pays for reading the 128 old data objects and verifying the new one.
The first run and the final run both compare the restored and maintained
RDF sets, check retries, run GC again and query the surviving version.
The harness compares sorted typed SELECT bindings against independently
generated expectations on every first and warm execution. It checks
historical retention and verifies that a live reader prevents collection.

## Client memory

| Mode | Disk peak RSS B | Disk peak physical B | MinIO peak RSS B | MinIO peak physical B |
| --- | ---: | ---: | ---: | ---: |
| base | 13,664,256 | 8,570,240 | 21,118,976 | 14,042,816 |
| cache | 14,204,928 | 8,668,544 | 21,217,280 | 13,715,136 |
| lazy | 14,467,072 | 8,062,336 | 22,052,864 | 13,141,760 |
| rdf | 14,270,464 | 9,930,112 | 20,283,392 | 12,912,320 |
| metadata | 14,565,376 | 8,603,072 | 22,151,168 | 13,354,816 |
| all | 13,811,712 | 8,488,320 | 20,463,616 | 13,109,056 |

macOS `/usr/bin/time -l` covers one complete three-trial process per cell
pair, including setup, checks and temporary prefix cleanup. No hard memory
limit was imposed. These high-water marks exclude the server. This small
fixture does not fill the 8 MiB shared cache.

## Reproduction

```sh
for mode in all metadata rdf lazy cache base; do
  cargo bench --locked --bench get_cost -- disk "$mode" >"disk-$mode.jsonl"
done
```

For MinIO, provide the [private local test environment](benches/README.md#local-minio-matrix)
and replace `disk` with `minio` in the loop. The driver requires an
existing unversioned bucket on `https://127.0.0.1:9000`. Each trial uses
a fresh random prefix and verifies it is empty after cleanup. All 36
remote trial cleanups passed across both series. To measure process
memory, build with `cargo bench --locked --bench get_cost --no-run`
and run the printed executable as `/usr/bin/time -l BIN minio all`
(or the requested backend and mode) to exclude Cargo and rustc.

Each compressed JSONL file contains 6,048 observations indexed by
`backend`, `mode`, `trial`, `op`, `v` and `phase`. Elapsed time is
`us`. For read operations, metadata reads equal `io.reads - io.data_reads`.
Metadata bytes equal `io.read_bytes - io.data_read_bytes`. For example,
use this command to inspect the latest opens.

```sh
gzip -dc evidence/get-cost.jsonl.gz | jq -c \
  'select(.backend=="minio" and .op=="latest" and .phase=="open") |
   [.mode,.trial,.us,.io.gets,.io.read_bytes]'
```
