# Bound predicate lookup on 544 DKG snapshots

The default **frequent** index stores section-local IDs for 45 predicates.
It reduced the variable query's cold MinIO GET count from 648 to 322
and the response payload by 88.9%. The compressed catalog grew by 13,692
bytes. No data object changed. The full presence table had the lowest
cold MinIO median in this run. Its timing range overlaps the other indexed
variants. We selected frequent for the small catalog, few requests and
low local opening cost. A workload centered on rare predicates may benefit
from the complete local index instead.

[All 80 pairs](evidence/predicate-pairs.jsonl) · [Sizes](evidence/predicate-storage.jsonl)
· [Verification](evidence/predicate-checks.json) · [Run instructions](benches/README.md#predicate-index-comparison)

## Inputs and checks

This historical matrix uses 512 terms per frame and a 32 MiB page cache.
See the [new defaults](FRAMES.md#current-defaults) for a separate run.

The test used all 544 local public SWM snapshots from the testnet inventory.
The serializer omitted graph names, so the fixture assigns one
`urn:sha256:<snapshot-key>` graph per file. There are 2,523,009 quads,
10,249 distinct predicates and 24,947 distinct predicate-section pairs.
Every original file was imported intact. No split or omitted documents.
The comparison uses the same 544 sections in all four layouts. The earlier
556-section corpus had split twelve files. A separate [legacy check](evidence/predicate-legacy.json)
reproduced its 234,615,365 dictionary bytes and 599 warm reads.

The variable query is `SELECT ?g ?s ?name WHERE { GRAPH ?g { ?s <https://schema.org/name> ?name } }`.
The fixed query projects `?s ?name` from the single named graph specified
by the existing fixture. Every cold and warm SELECT matched the sorted
reference bindings including duplicates, with 1,645 and 101 rows respectively.
A separate PyOxigraph parse of the original N-Triples reproduced the result
digests and checked every section occurrence and local ID against the
independently sorted unique RDF terms. Input files and bindings remain local.

## Storage

| Mode | Keys | Postings | Catalog B | Extra B | Raw catalog B | Logical B | Allocated B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| original | 0 | 0 | 66,486 | 0 | 265,640 | 21,200,786 | 22,417,408 |
| presence | 10,249 | 24,947 | 109,214 | 42,728 | 954,260 | 21,243,515 | 22,458,368 |
| local | 10,249 | 24,947 | 177,616 | 111,130 | 1,032,522 | 21,311,917 | 22,528,000 |
| frequent | 45 | 3,938 | 80,178 | 13,692 | 295,193 | 21,214,478 | 22,429,696 |

Logical bytes sum the 544 object lengths, catalog.z and local pin.json.
Allocated bytes sum each file's st_blocks times 512 on the measured macOS
volume. These exclude sizes.json, temporary files and directory metadata.
The 21,134,200 object bytes are identical in all variants. Only the catalog
is uploaded alongside the objects. The pin stays local. Zlib sizes include
the entire catalog. Presence records ordinals, local adds the corresponding
term IDs, and frequent stores only predicates present in four or more
sections. An unlisted term in frequent mode uses ordinary lookup.

## Requests and materialization

Each pair of numbers is first query / immediate repeat. The first includes
one catalog GET. Local range counts match the remote request counts.
The local backend issues zero HTTP requests.

| Query | Mode | GETs | Response bytes | Materialized bytes | Dictionary bytes | Reverse predicate lookups |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| variable | original | 648 / 647 | 12,022,288 / 11,955,802 | 241,821,965 / 241,821,965 | 234,578,494 / 234,578,494 | 544 / 544 |
| variable | presence | 334 / 333 | 1,359,130 / 1,249,916 | 130,439,439 / 130,439,439 | 129,404,078 / 129,404,078 | 273 / 273 |
| variable | local | 322 / 321 | 1,427,532 / 1,249,916 | 130,439,439 / 130,439,439 | 129,404,078 / 129,404,078 | 0 / 0 |
| variable | frequent | 322 / 321 | 1,330,094 / 1,249,916 | 130,439,439 / 130,439,439 | 129,404,078 / 129,404,078 | 0 / 0 |
| fixed | original | 2 / 0 | 81,278 / 0 | 27,331 / 120 | 17,310 / 0 | 1 / 1 |
| fixed | presence | 2 / 0 | 124,006 / 0 | 27,331 / 120 | 17,310 / 0 | 1 / 1 |
| fixed | local | 2 / 0 | 192,408 / 0 | 27,331 / 120 | 17,310 / 0 | 0 / 0 |
| fixed | frequent | 2 / 0 | 94,970 / 0 | 27,331 / 120 | 17,310 / 0 | 0 / 0 |

On the variable query, 271 sections were eliminated before prefetch and
273 were retained. Local IDs removed all 273 remaining predicate lookups.
An offset trace verified the extra 12 GETs saved over presence alone.
In 12 objects the reverse lookup fetched one dictionary page before
the subject and object IDs were known. With local IDs the reader could
fetch two adjacent pages together, turning 24 reads into 12 with the same
267,545 stored bytes. The subject or object still required the predicate
page, so the total materialized dictionary bytes stayed the same.
The separate regression with a predicate on its own page verifies that
the reader skips that page entirely. Materialized bytes include raw verified
pages as well as decompressed pages. They exclude the catalog. The warm
scan still exceeds the 32 MiB page cache, so it issues 321 GETs with the
default index. No result cache is used.

## Latency and memory

Apple M3, macOS arm64, optimized Rust build. Each row uses five fresh
worker processes, rotating variant, query and backend order. Cold starts
with an empty reader cache and includes catalog open. Warm immediately
re-evaluates the query on the same handle. The process launch, client
initialization, upload, answer verification and cleanup are outside the timer.
OS and server caches were left enabled. The displayed times are medians
in milliseconds. Ranges show all five cold samples.

| Query | Backend | Mode | Open ms | Cold ms | Cold range ms | Warm ms | Peak RSS MiB | Peak footprint MiB |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| variable | File | original | 1.24 | 65.66 | 63.66–75.05 | 65.61 | 155.00 | 50.20 |
| variable | File | presence | 2.80 | 32.95 | 32.04–35.08 | 31.95 | 149.53 | 48.70 |
| variable | File | local | 3.68 | 33.48 | 33.12–34.75 | 29.86 | 126.13 | 49.94 |
| variable | File | frequent | 1.49 | 31.49 | 30.23–38.26 | 31.43 | 133.03 | 45.63 |
| variable | MinIO | original | 8.80 | 237.67 | 221.90–248.19 | 176.15 | 127.41 | 49.69 |
| variable | MinIO | presence | 9.97 | 129.58 | 123.51–180.99 | 94.48 | 117.67 | 49.55 |
| variable | MinIO | local | 12.07 | 138.40 | 117.69–174.05 | 88.25 | 112.00 | 48.44 |
| variable | MinIO | frequent | 9.24 | 158.67 | 127.86–166.33 | 90.71 | 110.47 | 47.81 |
| fixed | File | original | 1.25 | 1.68 | 1.59–4.84 | 0.26 | 8.00 | 4.44 |
| fixed | File | presence | 2.77 | 3.21 | 3.10–3.31 | 0.26 | 9.77 | 6.16 |
| fixed | File | local | 3.73 | 4.21 | 4.02–4.24 | 0.26 | 9.91 | 6.31 |
| fixed | File | frequent | 1.44 | 1.87 | 1.84–1.95 | 0.26 | 7.95 | 4.38 |
| fixed | MinIO | original | 8.70 | 9.97 | 9.16–11.99 | 0.29 | 11.83 | 5.64 |
| fixed | MinIO | presence | 11.29 | 12.83 | 11.49–13.15 | 0.28 | 13.75 | 7.55 |
| fixed | MinIO | local | 11.67 | 13.22 | 12.53–14.73 | 0.28 | 13.98 | 7.83 |
| fixed | MinIO | frequent | 9.97 | 11.66 | 10.77–21.94 | 0.27 | 11.88 | 5.72 |

Peak columns are separate maxima across each group's five pairs.
The worker checks its getrusage peak RSS about every 2 ms and at the
end, with a 256 MiB stop threshold. The physical footprint comes from
macOS proc_pid_rusage lifetime high water. These figures cover the
query worker and exclude MinIO, build and staging. This is a watchdog,
not a kernel reservation. The largest observed RSS was 155 MiB.

The fixed graph was already selective. It still requires two cold GETs
and zero warm GETs. The larger catalog adds transfer and parsing overhead.
All S3 calls used loopback MinIO over HTTPS. The four fresh prefixes
were checked empty after deletion. Other experiments' objects were
outside those prefixes.
