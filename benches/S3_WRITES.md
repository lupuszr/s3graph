# DKG writes over local HTTPS object storage

[Reproduction](README.md#transaction-benchmark) · [Raw measurements](../evidence/s3-writes.jsonl.gz) · [Transaction guarantees](../TRANSACTIONS.md)

These measurements precede [packing RDF objects during INSERT](INSERT_PACKING.md).

The number of RDF objects affected commit latency more than the number
of transferred bytes on these servers. With 80,400 distinct triples,
one graph took 298 ms on MinIO and 402 ms on RustFS. Splitting those
same triples across 100 graphs increased the RDF payload by 9.7% and
added 99 PUTs and 99 GETs. The medians rose to 720 and 1,774 ms.
Oxigraph was faster than either 100-graph run in the supplemental series.

## One large request

The original selection contained long literals. Its 50,577,029 bytes
of N-Triples produced a **50,577,085-byte SPARQL update**. The version
measured below accepted the whole request in one `apply`, built a complete
syntax tree and staged two RDF objects under one commit. The current
[streaming writer](STREAMING_INSERT.md) stages one RDF object for this
graph and borrows canonical terms directly from the request. See the [remaining limits](../TRANSACTIONS.md#limits).

### Same preloaded request on all four engines

All four used identical SPARQL bytes with SHA-256
`a402a3caf822d955ff92e52cbde3e8c3f5c74f775599031442c36e155763e238`
and verified the resulting 80,400 triples in the new graph. Three
fresh workers per engine. The timer covers the public update call through
commit with input already loaded. The S3 clients used `Database::update`.
The embedded controls ran with a 1 GiB process budget, a 704 MiB Java
heap and 96 MiB direct allocation ceiling for the Java file read.
RSS is the write process high water through commit for s3graph, and
through writer shutdown for the embedded engines.

| Engine | Median ms | Min ms | Max ms | Max writer RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| s3graph MinIO | 806.091 | 790.842 | 834.706 | 365.922 |
| s3graph RustFS | 909.019 | 897.206 | 922.886 | 356.203 |
| Oxigraph | 993.788 | 926.251 | 1,028.276 | 567.266 |
| Blazegraph | 9,142.736 | 9,064.899 | 9,434.989 | 811.312 |

### Paired server and client memory

Three additional trials per backend sampled both processes on macOS
using [proc_pid_rusage](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/dkg_memory.py) with a 2 ms sleep. There were
312 to 507 paired observations per API call. The sampler kept pairs
fully inside the write interval. Both processes are sampled in sequence
a few microseconds apart. Each row shows one trial in MiB. The server
baseline is the last sample before the API call after staging. Growth
is the difference to that server's peak during the call. The two
columns at the combined peak are from the same pair. The last column
uses the separate macOS physical footprint metric.

| Server | Trial | Before staging | Before update | Server peak | Growth | Client at peak | Server at peak | Combined RSS peak | Combined footprint peak |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| minio | 1 | 42.81 | 257.11 | 263.53 | 6.42 | 325.70 | 259.72 | 585.42 | 566.15 |
| minio | 2 | 313.50 | 335.78 | 340.39 | 4.61 | 364.50 | 340.39 | 704.89 | 596.75 |
| minio | 3 | 392.44 | 410.14 | 414.88 | 4.73 | 313.77 | 412.14 | 725.91 | 603.19 |
| rustfs | 1 | 120.42 | 152.81 | 153.53 | 0.72 | 371.08 | 149.09 | 520.17 | 314.39 |
| rustfs | 2 | 155.52 | 170.58 | 170.91 | 0.33 | 364.95 | 166.00 | 530.95 | 348.10 |
| rustfs | 3 | 161.41 | 172.25 | 174.08 | 1.83 | 358.98 | 172.64 | 531.62 | 342.46 |

MinIO was already running. RustFS was started for this series. Each
server persisted across its three trials. In particular, MinIO had a
substantial pre-existing footprint and its resident set varied across
staging, validation and cleanup. There is no controlled server cold
start here. The sum includes that baseline and may double-count shared
pages. It excludes the Python controller and kernel caches. The increase
in the server RSS alone is not a measure of all allocations attributable
to a single request. Comparisons to embedded process peaks are approximate
because the latter cover the worker lifetime.

### Input batching on s3graph

For comparison the harness also issued complete INSERT DATA operations
in the same transaction, grouping this blank-node-free N-Triples input
at record boundaries. All four treatments publish v546 once. The
timer covers reading the source, constructing the request, parsing,
staging, validation and commit. Each row summarizes three fresh
processes. The maximum RSS through commit includes fixture setup.
The last column includes the later full read-back too. The 256 MiB
reference was not enforced for this experiment.

| Input MiB per call | Server | Calls | RDF objects | RDF B | GET | PUT | Median ms | Peak MiB | Through verification MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| one | minio | 1 | 2 | 1,066,374 | 8 | 5 | 815.428 | 369.797 | 369.797 |
| one | rustfs | 1 | 2 | 1,066,374 | 8 | 5 | 951.238 | 374.047 | 374.047 |
| 24 | minio | 3 | 3 | 1,058,013 | 9 | 6 | 817.797 | 228.703 | 303.641 |
| 24 | rustfs | 3 | 3 | 1,058,013 | 9 | 6 | 953.303 | 217.703 | 283.969 |
| 8 | minio | 7 | 7 | 1,336,382 | 13 | 10 | 832.684 | 157.984 | 268.375 |
| 8 | rustfs | 7 | 7 | 1,336,382 | 13 | 10 | 1,033.053 | 146.781 | 253.875 |
| 2 | minio | 25 | 25 | 1,890,481 | 31 | 28 | 908.464 | 111.609 | 241.766 |
| 2 | rustfs | 25 | 25 | 1,890,481 | 31 | 28 | 1,220.591 | 103.891 | 243.781 |

Every row also incurred one pin DELETE. Each trial reopened the database
and compared all 80,400 triples by sorted SHA-256 of canonical N-Triples
lines and checked absence in v545. Verification used the quad iterator
and the normal 64 MiB cache. An exploratory 8 MiB cache hit the per-query
decoded-byte budget on a 24 MiB batch read-back after a successful commit.
That attempt is outside the timing series. A separate local CLI check
rejected a late invalid graph operation without publishing, accepted
the full file, replayed the same request ID at v1 and counted 80,400.

## One INSERT DATA, four engines

All stores start with the [same 544 DKG graphs](../DKG_PACK.md#input-and-validation)
and 2,523,009 quads. Each trial uses fresh copies, existing RDF terms and
new graph IRIs. Every server runs separately on the same Apple M3 Mac.
The S3 clients use a private unversioned loopback namespace on HTTPS MinIO
or temporary single-directory RustFS 1.1.0 with its own TLS certificate.
Oxigraph 0.5.14 uses embedded RocksDB and Blazegraph 2.1.6-SNAPSHOT uses
an embedded DiskRW journal with JDK 21. No SPARQL HTTP server is involved.
This setup measures client API latency, without remote networking or
replication. It does not establish equivalent durability across engines.

- **base** inserts the 804 triples of document 0294 in one new graph.
- **single** inserts 80,400 distinct triples into one new graph.
- **split** inserts the same 80,400 triples in 100 new graphs of 804 each.
- **replicas** writes 0294 into 100 different graphs. Each of the 80,400
  quads is distinct. This yields exactly 100 times the base RDF bytes
  across 100 objects. It reuses more terms than single or split.

For single and split the sampler starts at document 0294, wraps once
through the inventory and takes the first 804 unseen triples in each
qualifying document. It accepts the first 100 such groups no larger than
0294 (105,916 bytes per group). The combined input has 6,920,110 bytes.
The one-large-request experiment above omits that group size filter.
The [runner](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/dkg_scale.py) pins both inputs by SHA-256. The two experiments
have different data, despite identical row counts.

### 256 MiB reference

Median milliseconds for successful commits, followed by successes out
of five. The original reference run stopped embedded workers that crossed
256 MiB. The S3 runner checked the peak after cleaning up. None crossed
the threshold. Blazegraph used a 144 MiB Java heap. Its single and split
trials crossed the process threshold. All five replica trials exhausted
the heap. Oxigraph crossed the RSS threshold on 12 of 15 large writes.
A stopped trial has no commit time. The three successful split attempts
are a selected subset.

| Case | s3graph MinIO | s3graph RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| base | 15.645 (5/5) | 95.419 (5/5) | 4.615 (5/5) | 211.029 (5/5) |
| single | 297.937 (5/5) | 401.846 (5/5) | 0/5 | 0/5 |
| split | 719.939 (5/5) | 1,773.897 (5/5) | 574.871 (3/5) | 0/5 |
| replicas | 843.647 (5/5) | 1,894.997 (5/5) | 0/5 | 0/5 |

### Supplemental embedded runs up to 1 GiB

The embedded controls reran every input with a 1 GiB process ceiling and
a 704 MiB Java heap. The S3 columns repeat the preceding measurements.
Each successful trial compared all terms in every new graph after
reopening, including multiplicity. The request and graph-aware answer
hashes matched across engines. The single and split projections also
matched when ignoring graph identity.

| Case | s3graph MinIO | s3graph RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| base | 15.645 (5/5) | 95.419 (5/5) | 4.465 (5/5) | 220.590 (5/5) |
| single | 297.937 (5/5) | 401.846 (5/5) | 630.808 (5/5) | 3,083.231 (5/5) |
| split | 719.939 (5/5) | 1,773.897 (5/5) | 563.608 (5/5) | 2,991.976 (5/5) |
| replicas | 843.647 (5/5) | 1,894.997 (5/5) | 617.865 (5/5) | 2,608.515 (5/5) |

The clock starts with update text already loaded, immediately before
parsing, and stops at successful API return. Fresh process startup,
database handle creation, fixture staging, read-back and cleanup are
outside this interval. S3 defers connection establishment until use.
No explicit OS cache reset. These are five observations per cell, with
no claim about tail latency. The scale matrix ran before the update
batching change. All its inputs fit the former limits. The original
50 MB experiment above used the new writer.

| Case | Engine | Open ms | Paired open + write ms | Min write ms | Max write ms | Peak MiB | Separate verifier MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| base | minio | 0.124 | 15.769 | 14.037 | 22.447 | 79.172 | 0.000 |
| base | rustfs | 0.150 | 95.561 | 87.992 | 212.290 | 87.844 | 0.000 |
| base | oxigraph1 | 36.539 | 40.987 | 4.427 | 9.320 | 21.906 | 20.609 |
| base | blazegraph1 | 327.440 | 538.578 | 205.431 | 322.353 | 119.906 | 113.969 |
| single | minio | 0.120 | 298.050 | 295.007 | 302.759 | 179.594 | 0.000 |
| single | rustfs | 0.207 | 402.113 | 378.009 | 590.520 | 183.391 | 0.000 |
| single | oxigraph1 | 34.877 | 665.048 | 616.600 | 657.243 | 307.578 | 269.125 |
| single | blazegraph1 | 305.162 | 3,401.352 | 2,870.494 | 3,235.819 | 352.109 | 207.453 |
| split | minio | 0.122 | 720.055 | 685.812 | 831.902 | 134.625 | 0.000 |
| split | rustfs | 0.291 | 1,774.192 | 1,653.268 | 1,862.475 | 131.453 | 0.000 |
| split | oxigraph1 | 34.237 | 597.845 | 561.566 | 632.870 | 263.594 | 246.578 |
| split | blazegraph1 | 309.421 | 3,301.177 | 2,805.166 | 3,079.606 | 348.859 | 177.094 |
| replicas | minio | 0.133 | 843.837 | 771.889 | 867.197 | 144.922 | 0.000 |
| replicas | rustfs | 0.266 | 1,895.229 | 1,654.354 | 1,960.922 | 145.391 | 0.000 |
| replicas | oxigraph1 | 36.192 | 657.657 | 592.166 | 632.928 | 278.562 | 266.766 |
| replicas | blazegraph1 | 326.133 | 2,907.156 | 2,560.771 | 3,064.479 | 451.062 | 132.797 |

An engine suffix of 1 denotes the 1 GiB series. Peaks use the larger of
sampled RSS and process resource usage. S3 staging, write and verification
share one worker. Its verifier column is zero because there is no second
process. Server, Python and kernel memory are excluded. For the single
graph the s3graph verifier explicitly permits 80,400 SELECT bindings.
That override is outside the timed write and leaves product defaults
unchanged.

### Object traffic

The scale matrix uses the packed v545 fixture retained with keep=1.
These are median client payloads excluding protocol headers. Each RDF
object is uploaded and verified. The other PUTs create the pin, write
the B+ version pack and conditionally replace HEAD. The DELETE removes
the pin. The object count refers to s3graph's physical representation.

| Case | Server | SPARQL B | RDF B | All PUT B | All GET B | GET | PUT | DELETE |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base | minio | 105,972 | 16,273 | 36,875 | 226,744 | 6 | 4 | 1 |
| base | rustfs | 105,972 | 16,273 | 36,874 | 226,743 | 6 | 4 | 1 |
| single | minio | 6,920,166 | 743,865 | 764,672 | 954,541 | 6 | 4 | 1 |
| single | rustfs | 6,920,166 | 743,865 | 764,674 | 954,543 | 6 | 4 | 1 |
| split | minio | 6,924,225 | 816,277 | 850,829 | 1,040,698 | 105 | 103 | 1 |
| split | rustfs | 6,924,225 | 816,277 | 850,824 | 1,040,693 | 105 | 103 | 1 |
| replicas | minio | 10,595,715 | 1,627,300 | 1,660,036 | 1,849,905 | 105 | 103 | 1 |
| replicas | rustfs | 10,595,715 | 1,627,300 | 1,660,039 | 1,849,908 | 105 | 103 | 1 |

## Small write costs

This earlier series retains all 545 versions. The one, batch and many
cases use respectively one triple, 804 triples, and those same 804 in
16 commits of 50 or 51. Times sum the commit intervals within each of
five trials. The 16 smaller objects range from 1,764 to 1,931 bytes.
Variable version metadata can cause small changes in transmitted bytes.

| Case | MinIO ms | RustFS ms | GET | PUT | DELETE |
| --- | ---: | ---: | ---: | ---: | ---: |
| one | 9.998 | 84.807 | 6 | 4 | 1 |
| batch | 13.013 | 95.118 | 6 | 4 | 1 |
| many | 99.120 | 1,537.564 | 109 | 64 | 16 |

| Case | Server | RDF B | B+ pack B | HEAD B | Pin B | All PUT B | All GET B |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| one | minio | 668 | 23,202 | 96 | 6 | 23,972 | 213,841 |
| one | rustfs | 668 | 23,203 | 96 | 6 | 23,973 | 213,842 |
| batch | minio | 16,273 | 23,323 | 96 | 6 | 39,698 | 229,567 |
| batch | rustfs | 16,273 | 23,324 | 96 | 6 | 39,699 | 229,568 |
| many | minio | 29,548 | 251,601 | 1,536 | 96 | 282,781 | 780,287 |
| many | rustfs | 29,548 | 251,607 | 1,536 | 96 | 282,787 | 780,304 |

## Request timing without SPARQL

The same Rust client measures 25 serial rounds after three warmups.
The eight-request sequence creates a six-byte pin, reads HEAD, creates
and reads 668 data bytes, creates and reads 23,200 version bytes,
conditionally replaces the 96-byte HEAD and deletes the pin. Immutable
writes use If-None-Match. This synthetic sequence omits existing catalog
reads. Its total is measured per round. Plain PUT on a fresh key and a
16 KiB range from a 128 KiB object are separate controls. Writes and
pin deletion explain most of the observed gap. The client cannot
identify which server implementation detail caused it.

| Request | MinIO ms | RustFS ms |
| --- | ---: | ---: |
| pin_put | 0.597 | 11.903 |
| head_get | 0.263 | 0.643 |
| data_put | 0.592 | 14.341 |
| data_get | 0.271 | 0.679 |
| version_put | 0.699 | 15.082 |
| version_get | 0.319 | 0.765 |
| head_replace | 0.870 | 17.810 |
| pin_delete | 0.532 | 29.393 |
| sequence | 4.273 | 92.176 |
| plain_put | 0.578 | 12.757 |
| range_get | 0.338 | 0.656 |

The independent size control alternates request order, changes **one**
object from 16,273 to 1,627,300 pseudorandom bytes and verifies every byte.
Each conditional PUT uses a new key. GET includes the byte comparison.
The number of requests stays constant. The timings include client work.

| Payload B | Server | PUT ms | GET ms |
| ---: | --- | ---: | ---: |
| 16,273 | minio | 1.121 | 0.460 |
| 16,273 | rustfs | 14.562 | 0.753 |
| 1,627,300 | minio | 6.899 | 3.112 |
| 1,627,300 | rustfs | 23.284 | 3.706 |

## Existing-graph mutations and reads

Five trials each used a retained v545 copy. The original graph contained
101 names. DELETE DATA removed one, INSERT DATA restored it, an atomic
DELETE/INSERT WHERE moved all 101 to a marker predicate and DELETE WHERE
removed them. Fresh clients checked the exact sorted bindings and replayed
each ID. An open reader retained the original values. Historical queries
and restore to v550 recovered both 101 fixed and 1,645 variable bindings.
Only the first update call for each step enters its clock.

| Operation | MinIO ms | RustFS ms | GET | PUT | DELETE |
| --- | ---: | ---: | ---: | ---: | ---: |
| delete_data | 20.697 | 78.973 | 15 | 3 | 1 |
| insert_data | 6.723 | 102.703 | 8 | 4 | 1 |
| replace_where | 28.157 | 135.589 | 26 | 4 | 1 |
| delete_where | 24.205 | 93.254 | 22 | 3 | 1 |

Before the writes the driver warmed the connection, cleared metadata,
opened a prepared snapshot and ran the original graph queries twice.
The open includes a pin PUT. Close and its DELETE are excluded. The
same-reader repeats issued zero GETs.

| Query | Server | Open GET | Data GET | Open + first ms | Repeat ms |
| --- | --- | ---: | ---: | ---: | ---: |
| fixed | minio | 4 | 1 | 4.056 | 0.264 |
| fixed | rustfs | 4 | 1 | 15.540 | 0.387 |
| variable | minio | 8 | 156 | 80.147 | 7.384 |
| variable | rustfs | 8 | 156 | 96.003 | 7.346 |

## Transaction controls

Separate synthetic 6,000-quad fixture, five runs per server.
Both competing publication tests and the stale writer saw one conflict
per pair. Retry and old snapshot checks ran in the same harness. The GC
line also incurs LIST requests, recorded separately in raw I/O.

| Operation | MinIO ms | RustFS ms | GET | PUT | DELETE |
| --- | ---: | ---: | ---: | ---: | ---: |
| insert_one | 4.820 | 87.011 | 4 | 4 | 1 |
| insert_6000 | 23.047 | 117.867 | 5 | 5 | 1 |
| delete_one | 6.232 | 68.976 | 10 | 3 | 1 |
| move_100 | 12.258 | 78.235 | 17 | 4 | 1 |
| reject_stale | 2.656 | 40.965 | 4 | 2 | 1 |
| idempotent_retry | 1.677 | 38.828 | 2 | 1 | 1 |
| create_race | 11.450 | 153.265 | 9 | 10 | 2 |
| replace_race | 33.872 | 175.199 | 12 | 10 | 2 |
| tx_close | 0.677 | 24.381 | 0 | 0 | 1 |
| clear | 4.381 | 74.203 | 4 | 3 | 1 |
| compact | 21.256 | 109.945 | 9 | 5 | 1 |
| gc_keep_2 | 15.490 | 620.804 | 8 | 1 | 20 |

The evidence contains 672 records with suite names `scale`, `chunks`,
`insert`, `mutate`, `tx`, `probe`, `sizes`, `preloaded` and `memory`. The completed series
verified 130 private prefixes empty across both servers. Original RDF
documents, object keys and credentials are excluded.
