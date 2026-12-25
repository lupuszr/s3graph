# Packing RDF segments during INSERT DATA

[Raw pairs](../evidence/insert-packing.jsonl.gz) · [Runner](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/dkg_paired.py) · [Storage format](../TRANSACTIONS.md#packing-rdf-across-graphs) · [Previous streaming writer](STREAMING_INSERT.md)

One update wrote **80,400 triples to 100 named graphs**. The previous
streaming writer uploaded each segment separately. The new writer encoded
the same 100 segments into one shared RDF object. The new binary completed
all 32 multi-graph S3 pairs faster, with identical graph-aware answers.
These are local HTTPS measurements on an Apple M3. They do not establish
distributed throughput or tail latency.

## End-to-end update time

Times are medians in milliseconds, from a preloaded SPARQL string through
the successful return of `Database::update`. Each cell shows the old and
new median. The speedup divides the two medians. Each row has eight
adjacent pairs per object server, plus four disk pairs.

| Graphs | Input | RustFS 1.1.0 | MinIO | Disk |
| --- | --- | ---: | ---: | ---: |
| 100 | Distinct triples, 6,924,225 B | 1,878.07 → 233.18 (8.05×) | 187.17 → 97.81 (1.91×) | 1,184.17 → 115.79 (10.23×) |
| 100 | Same 804 in each, 10,595,715 B | 2,055.58 → 227.38 (9.04×) | 302.16 → 129.38 (2.34×) | 1,157.56 → 142.37 (8.13×) |
| 1 | Same distinct triples, 6,920,166 B | 220.87 → 239.84 | 104.57 → 103.71 | 125.19 → 121.34 |
| 1 | 804 triples, 105,972 B | 108.20 → 123.43 | 11.33 → 12.19 | 33.59 → 33.66 |

For the distinct 100-graph case, RustFS ranged from 1,662 to 2,433 ms
before and from 182 to 397 ms after. MinIO ranged from 178 to 339 ms
before and from 91 to 112 ms after. The slowest packed trial was faster
than the fastest unpacked trial on each server for both multi-graph inputs.

## Comparison with Oxigraph and Blazegraph

Each cell gives **median update ms / median peak worker RSS MiB**.
The last four rows use the new s3graph binary from the main paired run
(eight workers per case per server) and the [archived embedded runs](../evidence/streaming-insert.jsonl.gz)
(five workers per case per engine, `series=scale`, `variant=embedded`).
Request SHA-256, byte length, graph and row counts, graph-aware answer
digest and triple multiset digest matched in all four cases.

| Input | s3graph + MinIO | s3graph + RustFS | Oxigraph 0.5.14 | Blazegraph 2.1.6-SNAPSHOT |
| --- | ---: | ---: | ---: | ---: |
| 80,400 triples, 1 graph, 50.58 MB¹ | 350.7 / 180.4 | 536.9 / 230.5 | 939.1 / 566.7 | 9,325.2 / 795.9 |
| 804 triples, 1 graph, 106 kB | 12.2 / 78.6 | 123.4 / 78.4 | 4.4 / 21.6 | 206.5 / 120.2 |
| 80,400 distinct, 1 graph, 6.92 MB | 103.7 / 107.8 | 239.8 / 103.4 | 569.1 / 301.2 | 2,840.0 / 346.6 |
| 80,400 distinct, 100 graphs, 6.92 MB | 97.8 / 90.4 | 233.2 / 89.0 | 543.8 / 253.9 | 2,891.9 / 346.8 |
| 804 repeated in 100 graphs, 10.60 MB | 129.4 / 95.3 | 227.4 / 93.9 | 586.3 / 266.3 | 2,418.0 / 450.2 |

¹ The entire 50.58 MB row comes from the [earlier streaming comparison](STREAMING_INSERT.md#comparing-processes-and-servers).
It uses four s3graph and three embedded trials per cell. This input was
not rerun after packing was introduced.

The cross-engine figures are from separate sessions. Only the two
s3graph builds ran in adjacent pairs. The s3graph clients had a 256 MiB
worker check and the embedded engines had a 1 GiB budget. Client RSS
excludes S3 server memory and includes fixture staging. It includes
read-back for the last four rows. Embedded RSS covers the write process
through shutdown, with verification in a separate process.

## Single-graph controls

Both versions already write one RDF object for either single-graph case.
The main RustFS series showed 8.6% and 14.1% higher elapsed medians for
the large and small single-graph updates. To check whether that repeated,
we ran [a separate series](../evidence/insert-packing-controls.jsonl.gz)
with twelve pairs per input and server, excluding the multi-graph workloads.
The two series are reported separately. Each retained its own server
process for both builds. The follow-up started another temporary RustFS
instance and used the same existing MinIO service.

| Input | RustFS ms | Faster pairs | MinIO ms | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| 80,400 triples | 281.08 → 275.70 | 5/12 | 103.44 → 100.67 | 8/12 |
| 804 triples | 160.53 → 151.15 | 6/12 | 10.15 → 10.14 | 5/12 |

The single-graph slowdown did not repeat. The follow-up saw the new
writer finish earlier in 24 of 48 pairs, with identical S3 request counts.
There is no consistent single-graph speed improvement in these runs.
The control file includes 96 timed writes and four marked warmups.
All 100 additional prefixes were verified empty.

## Physical requests and bytes

| Per update on either server | Previous, 100 graphs | Packed, 100 graphs | One graph, both |
| --- | ---: | ---: | ---: |
| Logical RDF segments | 100 | 100 | 1 |
| Physical RDF objects | 100 | 1 | 1 |
| PUT | 103 | 4 | 4 |
| GET | 105 | 6 | 6 |
| DELETE | 1 | 1 | 1 |
| Total | 209 | 11 | 11 |

The reduction was 99 PUTs and 99 verification GETs, or 94.7% of the
requests. The four remaining PUTs create the pin, write RDF, write one
B+ tree pack and conditionally replace HEAD. This fixture also needed
five metadata GETs. The sixth GET verified the shared RDF object. The
DELETE released the transaction pin. The clock and counters exclude
fixture uploads, separate result verification queries and final cleanup.
On disk, the writer avoids 99 separate file and directory sync pairs.

The encoded RDF size stayed at 816,277 B for distinct groups and
1,627,300 B for repeated groups. Each packed leaf gains eight uncompressed
bytes for the offset and object length. Repeated physical IDs and digests
compress well. For distinct groups the median total PUT payload on RustFS
fell from 850,786.5 to 846,262.5 B and the GET payload from 1,040,655.5
to 1,036,131.5 B. These are body bytes without HTTP headers or TLS
framing. The main saving is the removal of entire round trips.

## Resource costs

Medians across the paired S3 runs. The CPU samples cover process user and
system time at the boundaries of the update call. Server CPU includes
any background work during that interval. Peak RSS covers the client
through fixture staging, update, verification and cleanup. Server RSS and
the Python controller are excluded.

| Server | Input | Client CPU ms | Server CPU ms | Client peak RSS MiB |
| --- | --- | ---: | ---: | ---: |
| RustFS | 100 distinct | 138.36 → 93.49 | 310.49 → 28.98 | 89.95 → 89.02 |
| RustFS | 100 repeated | 166.83 → 114.89 | 319.47 → 27.84 | 90.81 → 93.93 |
| MinIO | 100 distinct | 92.68 → 81.04 | 95.65 → 17.86 | 89.11 → 90.42 |
| MinIO | 100 repeated | 125.97 → 106.18 | 133.56 → 18.83 | 91.89 → 95.30 |

The largest client peak across the main series was 123.8125 MiB.
The 256 MiB benchmark check applies to one worker after it exits.
The writer's 8 MiB target applies to encoded output. A buffer can
temporarily contain a partial pack and the next complete segment. A
single oversized segment remains a standalone object. Deleting a graph
can leave unused bytes in a shared object until its last reference expires.

## Method and reproduction

Each worker used a fresh copy of the same retained v545 base with 544
graphs and 2,523,009 quads. The [scale harness](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/dkg_scale.py) verifies
the input sample and compares every returned triple in every affected
graph after reopening v546. The request, answer and triple multiset
hashes match the [earlier scale series](../evidence/paired-insert.jsonl.gz).
The order of the cases rotated and each binary ran first in half the
pairs. The same server process handled both versions within a series.
The main evidence contains 160 timed writes and six marked warmups.
All 132 temporary S3 prefixes were checked empty after cleanup.

The old executable used the streaming parser and one object per graph.
The new one also transfers ownership of completed buffers to the S3 client
so that it can avoid a full request-body clone. SHA-256 of the two local
benchmark executables, in order, is recorded below. The binaries are
local build artifacts. They are not stored in the repository.

```text
73a5f5853d9a2ef994818ca6486944eb193210236020c5c36159d9a7d7d6bea4  before
af407dfeac7c6ccb82c290d550e24f2e3900c19a9af7d58ecdcb77f2043d06e9  after
```

Use the [DKG fixture and server setup](README.md#transaction-benchmark).
Save the dkg_get executable printed by `cargo bench --locked --bench dkg_get --no-run`
for each build. Set OLD and NEW to their absolute paths. From the fixture
directory, use the [new runner](native/README.md) in a separate process
per engine. Each pair shares a fresh local RustFS process for that case.

```sh
"$BENCH_RUN" embedded scale . rustfs.jsonl --arms rustfs --rustfs "$RUSTFS_BIN" \
  --worker "$NEW" --variant old="$OLD" --dkg "$DKG_INPUT" --trials 8 --cases split,base,replicas,single
"$BENCH_RUN" embedded scale . disk.jsonl --arms disk --worker "$NEW" \
  --variant old="$OLD" --dkg "$DKG_INPUT" --trials 4 --cases split,base,replicas,single
```

For a separate single-graph control use `--cases base,single --trials 12`.
The archive uses `old` and `new` with a separate warmup. The new JSONL
uses `old` and `current` and retains the commit samples for each worker.
