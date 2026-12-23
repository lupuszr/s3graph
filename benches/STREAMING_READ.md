# Streaming SPARQL reads after INSERT DATA

These measurements precede the [graph-aware deduplication and term reuse
experiment](GRAPH_REUSE.md). That report includes a fresh baseline and
the current defaults.

[Paired readings](../evidence/streaming-read.jsonl.gz) · [Query texts, input and answer pins, CLI checks](../evidence/streaming-read.json) · [Reproduction driver](dkg_read.py) · [Timed Rust worker](support/read_pair.rs)

Five DKG batches use the exact request bytes from the [INSERT comparison](INSERT_PACKING.md).
Every database starts empty and holds one committed batch. The earlier S3
write measurements included a 544-graph base. These read results describe
the inserted data in isolation. They measure a single client on an Apple M3
with local HTTPS MinIO or RustFS 1.1.0 and embedded Oxigraph 0.5.14 or
Blazegraph 2.1.6-SNAPSHOT.

## Full SELECT

Cells show median **first query ms / repeated query ms / peak process RSS MiB**.
The first query starts on an already opened store. Each pair runs the same
query twice on a single snapshot. Five fresh workers contribute to each cell.

| Input | MinIO | RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| 80,400 long, 1 graph | 508.18 / 368.03 / 67.78 | 430.82 / 410.30 / 68.14 | 457.24 / 467.69 / 518.52 | 1186.16 / 585.81 / 582.25 |
| 804, 1 graph | 3.20 / 2.02 / 9.94 | 3.19 / 2.59 / 9.98 | 2.35 / 2.21 / 16.02 | 84.90 / 7.91 / 110.06 |
| 80,400 short, 1 graph | 267.88 / 154.75 / 17.83 | 213.61 / 159.16 / 18.08 | 275.09 / 278.10 / 267.36 | 686.96 / 454.73 / 279.05 |
| 80,400 distinct, 100 graphs | 216.18 / 206.45 / 96.70 | 234.73 / 213.30 / 93.28 | 308.39 / 312.63 / 261.20 | 709.34 / 454.07 / 246.23 |
| 804 repeated, 100 graphs | 264.96 / 256.03 / 101.80 | 282.61 / 251.46 / 100.89 | 307.34 / 301.90 / 294.20 | 363.51 / 163.79 / 289.28 |

### Effect of streaming on s3graph

RSS columns give **previous → current MiB** for the same physical layout.
First-row latency is in ms from the start of the new SELECT. GET counts
include two metadata GETs for opening the snapshot on either S3 backend.
Pin creation and release also require a PUT and DELETE.

| Input | MinIO RSS | RustFS RSS | MinIO first row | RustFS first row | GETs |
| --- | ---: | ---: | ---: | ---: | ---: |
| 80,400 long, 1 graph | error → 67.78 | error → 68.14 | 9.20 | 8.20 | 72 |
| 804, 1 graph | 9.44 → 9.94 | 9.81 → 9.98 | 1.06 | 0.75 | 3 |
| 80,400 short, 1 graph | 47.86 → 17.83 | 47.50 → 18.08 | 8.97 | 5.37 | 67 |
| 80,400 distinct, 100 graphs | 124.00 → 96.70 | 123.72 → 93.28 | 2.04 | 2.47 | 3 |
| 804 repeated, 100 graphs | 134.75 → 101.80 | 134.83 → 100.89 | 4.68 | 5.77 | 4 |

The previous worker raised the SELECT ceiling from 65,536 to 80,400 rows.
Even then, every full scan of the long-literal batch failed on the 16 MiB
answer budget. The new reader uses default settings throughout. Its longest
answer contains 52,587,029 bytes of formatted terms. An independent CLI run
returned all 80,400 rows, about 53.8 MB of JSON. LUBM(10) Q6 and Q14 also
matched their SQLite references with 99,566 and 75,547 rows respectively.

Returning rows incrementally reduces output retention. Reader caches,
dictionary frames, joins, aggregate state and the cross-section duplicate
set still use memory. In the distinct 100-graph scan, the reader retains
cross-section keys even after the consumer has released each binding.

## Projection of schema.org/name across named graphs

The five result sizes in table order are 525, 101, 101, 101 and 10,100.
Cells use the same first / repeat / RSS units as above.

| Input | MinIO | RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| 80,400 long, 1 graph | 14.33 / 1.23 / 15.17 | 6.65 / 1.31 / 15.08 | 2.55 / 1.73 / 429.89 | 90.48 / 6.48 / 109.48 |
| 804, 1 graph | 1.11 / 0.33 / 9.81 | 1.70 / 0.37 / 9.72 | 0.35 / 0.24 / 15.69 | 94.90 / 15.06 / 109.98 |
| 80,400 short, 1 graph | 8.01 / 0.33 / 9.94 | 3.84 / 0.45 / 10.00 | 0.56 / 0.29 / 239.98 | 88.56 / 14.90 / 109.72 |
| 80,400 distinct, 100 graphs | 1.86 / 0.34 / 10.05 | 1.75 / 0.46 / 10.03 | 0.61 / 0.32 / 242.81 | 95.01 / 16.67 / 109.83 |
| 804 repeated, 100 graphs | 43.11 / 33.38 / 29.91 | 52.27 / 39.90 / 30.70 | 27.21 / 26.17 / 259.31 | 128.96 / 33.09 / 123.94 |

## Count and sum of object string lengths per graph

This query returns one row per graph. It still needs every object's string
value. An aggregate can consume the entire input before the first row.

| Input | MinIO | RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| 80,400 long, 1 graph | 288.57 / 159.72 / 68.94 | 207.00 / 154.49 / 68.55 | 85.89 / 82.88 / 427.09 | 972.94 / 133.49 / 249.12 |
| 804, 1 graph | 1.90 / 0.94 / 10.12 | 2.10 / 1.15 / 10.16 | 0.77 / 0.65 / 16.06 | 110.10 / 18.43 / 110.83 |
| 80,400 short, 1 graph | 195.19 / 93.30 / 19.23 | 112.67 / 79.68 / 18.48 | 73.64 / 72.78 / 240.66 | 450.50 / 312.74 / 169.45 |
| 80,400 distinct, 100 graphs | 150.20 / 139.72 / 98.78 | 171.00 / 149.99 / 97.16 | 72.85 / 77.28 / 239.17 | 464.33 / 305.15 / 170.19 |
| 804 repeated, 100 graphs | 163.18 / 155.92 / 100.64 | 202.77 / 156.03 / 101.33 | 68.07 / 66.64 / 255.36 | 281.57 / 156.20 / 142.62 |

## Method

Each series covers 360 query pairs. Each S3 server contributes 105 pairs,
including the loose-layout controls on the two 100-graph cases. Each embedded
engine contributes 75 pairs. All 720 executions of the new series matched
the expected columns, counts and sorted result hashes, including duplicate
bindings. Every S3 pair used its own empty prefix, with 210 verified cleanups.
All repeated S3 queries issued zero additional GETs.

The expected bindings were built from the source N-Triples and graph names
using pyoxigraph, with no evaluation of the measured SPARQL queries.
The verifier normalizes Java N-Triples escapes and checks the count and
character totals as xsd:integer values. Numeric normalization is confined
to the aggregate. The hash is SHA-256 over Python's default JSON encoding
of lexicographically sorted rows. Only hashes, counters and measurements
are included in the evidence.

The timed s3graph worker adds parsing and the first pull to the time spent
pulling the remaining formatted rows, releasing them and checking EOF.
JSON serialization is outside the timer. Per-row timing adds some overhead.
The previous reader and both embedded adapters collect the full answer
before JSON serialization. Small time differences across these separate
sessions cannot be attributed solely to streaming. OS and server caches
were left intact. There was no post-insert compaction or forced flush.
The RocksDB logs on the larger Oxigraph cases can make opening expensive.
The evidence records opening separately, after JVM startup for Blazegraph.

RSS includes serialization but excludes the verification process, the S3
staging parent and the S3 server. Workers were checked against 1 GiB.
Java used a 704 MiB heap and 96 MiB of direct memory. The S3 fixtures
were uploaded before the query worker started. Network counters refer to
the worker only.

## Reproduction

Use the [DKG source, Java and S3 setup](README.md#transaction-benchmark).
Set DKG_INPUT to the directory containing the 544 nt files, OXI_BIN to
the oxi-lubm executable, BLAZE_JAR to the pinned jar and BLAZE_CLASSES to
the directory containing BlazeLubm.class. Use absolute paths. Build the
CLI and set DKG_BIN to the dkg_get executable printed by the second command.
The optional LOOSE_CLI is the archived pre-packing writer. Omit it for
the four main columns, which all use the default physical layout.

```sh
cargo build --release --locked
cargo bench --locked --bench dkg_get --no-run
export S3GRAPH_BIN="$PWD/target/release/s3graph"
python3 benches/dkg_read.py prepare work/read-replay
python3 benches/dkg_read.py minio work/read-replay >work/minio-read.jsonl
# Switch to a dedicated temporary HTTPS loopback RustFS instance first.
python3 benches/dkg_read.py rustfs work/read-replay >work/rustfs-read.jsonl
python3 benches/dkg_read.py embedded work/read-replay >work/embedded-read.jsonl
```

The driver runs one server at a time. The worker enforces the loopback
backend before staging, uses a random prefix and checks cleanup. Each line
is one pair. Filter the archived records by series (collected or streamed),
engine, query, case and layout (new for packed or old for loose). Times are
in nanoseconds and peak_bytes is in bytes. For open-plus-first latency take
the median of each pair's open_ns plus runs[0].ns. The streamed S3 worker
also records runs[0].io.first_ns. The CLI and API share the streaming query
path, while the benchmark worker uses a separate JSON verification envelope.
