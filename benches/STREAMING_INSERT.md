# Streaming SPARQL INSERT DATA

[Raw results](../evidence/streaming-insert.jsonl.gz) · [Parser patch](../vendor/spargebra-zero-copy-stream/STREAMING.md) · [Transaction limits](../TRANSACTIONS.md#limits) · [Earlier measurements](S3_WRITES.md)

These trials isolate parser and writer changes before the addition of
[automatic multi-graph packing](INSERT_PACKING.md). The streaming binary
here is the unpacked baseline in that comparison.

The writer takes a full UTF-8 update, folds a single INSERT DATA into
per-graph ID arrays, and publishes once. Identical triples in different
graphs stay distinct. Graph names are resolved once per GRAPH block.
The segment stores a graph ID and the three index permutations contain
only local S, P and O IDs. The writer sorts dictionary handles, remaps
temporary IDs in place, and sorts the same row storage for SPO, POS and OSP.
There is no temporary external sort or 32 MiB segmentation of INSERT DATA.

## Same request as the earlier large write

The DKG fixture contains 80,400 triples from 100 documents in a new named
graph. The SPARQL request has 50,577,085 UTF-8 bytes and SHA-256
`a402a3caf822d955ff92e52cbde3e8c3f5c74f775599031442c36e155763e238`.
The audit checked all 241,200 term occurrences against the input lines.
All were borrowed, covering 50,175,029 bytes of canonical tokens. The full
request, hash table, IDs, expanded syntax, output pages and compressed data
still require memory. A BASE declaration, prefixes, escapes, blank nodes,
collections and other normalization can cause allocations. The general
parser handles compound updates.

The comparison used the original executable from
`89894b015b07ba297dc27440f804c422bb9fc453` and the new release build.
Values are medians of elapsed time and per-process peak RSS across four
fresh workers per s3graph cell. The CLI timed the whole process on a new
empty local store, including file input. S3 used the public update call
with the input already loaded on the 544-graph, 2,523,009-quad DKG fixture.
Its client peak includes staging the fixture and stops before verification.
The 256 MiB figure is a reference for the large request, not an enforced
limit. The macOS measurements used one Apple M3 host and loopback HTTPS.

| Backend | Original ms | Current ms | Original client MiB | Current client MiB |
| --- | ---: | ---: | ---: | ---: |
| Local CLI | 873.29 | 330.59 | 247.02 | 73.71 |
| MinIO | 855.32 | 350.74 | 354.40 | 180.41 |
| RustFS | 1,129.33 | 536.87 | 382.96 | 230.52 |

The current MinIO trials ranged from 288 to 678 ms and RustFS from 502 to
652 ms. The CLI ranged from 300 to 578 ms. These short series cannot
establish tail latency. The physical RDF payload fell from 1,066,374
bytes in two objects to 998,572 bytes in one. GET/PUT/DELETE counts fell
from 8/5/1 to 7/4/1 including verification. The new workers read
1,224,640–1,224,645 bytes and wrote 1,033,397–1,033,402 bytes across
the comparison and paired trials. Headers and fixture management are
excluded. S3 trials checked the graph and all triple digests after reopening
v546 and verified that the graph remained absent in v545. The CLI checked
the row count. Every single-segment CLI variant produced the same binary
SHA-256 `f82f2b92be3ce30c5d8c3d01ac2366044c866bdf9ba25ab4dc8108b2c1575494`.

## Comparing processes and servers

Three additional trials per server sampled the client and object server
together with [dkg_memory.py](dkg_memory.py). Below, the S3 components are
from the observation at the median combined peak, not independent maxima.
The embedded controls used the same preloaded SPARQL request and verified
the graph and terms on a separate read. Their RSS covers the write process
through shutdown. They ran three times each with a 1 GiB process budget
and a 704 MiB Java heap for Blazegraph.

| Engine | Update ms | Client at pair peak MiB | Server at pair peak MiB | Combined or embedded RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| s3graph with MinIO | 350.74 | 196.66 | 478.34 | 675.00 |
| s3graph with RustFS 1.1.0 | 536.87 | 183.31 | 220.86 | 404.17 |
| Oxigraph 0.5.14 | 939.09 | — | — | 566.66 |
| Blazegraph 2.1.6-SNAPSHOT | 9,325.24 | — | — | 795.91 |

The pre-existing MinIO process already had 478.59 MiB resident immediately
before the update in that trial. RustFS was launched for the series and
already had 220.84 MiB resident. The combined figures include these baselines
and can double-count shared pages. They exclude kernel caches and the
controller. Server growth alone cannot measure all allocations. This
comparison does not establish equivalent durability or performance on a
distributed deployment.

## Parser controls

The first round rotated four implementations using the same ID-based
writer and request. The three superseded controls were retained experimental
binaries. No runtime switches for those implementations are part of s3graph.
The broader PEG implementation initially scanned tokens character by
character. The final rule uses str::find for ASCII delimiters and delegates
escaping and other noncanonical syntax to the existing grammar. The last
row below comes from the subsequent comparison round.

| Parser | CLI ms | CLI MiB | MinIO ms | RustFS ms |
| --- | ---: | ---: | ---: | ---: |
| Full Vec of quads | 749.75 | 215.45 | 743.78 | 807.69 |
| Streaming with owned terms | 738.21 | 140.55 | 713.22 | 782.83 |
| Restricted hand-written scanner | 293.45 | 71.57 | 280.83 | 368.12 |
| Streaming PEG with borrowed tokens | 411.57 | 76.24 | 404.85 | 473.11 |
| Streaming PEG with delimiter search | 330.59 | 73.71 | 350.74 | 536.87 |

The restricted scanner was faster for this narrow syntax. It has been
removed from the project. In the second round, rotating the scanner,
both PEG implementations and the original binary on the CLI yielded
309.80, 443.13, 330.59 and 873.29 ms respectively. The two server rounds
used different staging sequences and RustFS processes. The RustFS change
between rounds cannot be attributed to the delimiter optimization alone.

## Smaller requests and 100 graphs

**Separate sessions.** Use the [paired RustFS comparison](#paired-rustfs-comparison)
below to assess the effect of changing the writer.

Each row uses five fresh workers per backend for the current implementation.
The baseline is the [archived scale series](../evidence/s3-writes.jsonl.gz),
also five trials per cell. Request SHA-256, graph-aware answer digest, triple
digest, graph and row counts, RDF bytes, GETs, PUTs and DELETEs matched
those records. These were different sessions. Server and machine state can
change across sessions, so differences cannot be attributed solely to parsing.
The S3 scale harness used its 256 MiB process check. Its RSS measurement
covers the whole worker including read-back.

| Request | Graphs | MinIO ms archived → current | RustFS ms archived → current | MinIO MiB archived → current | RustFS MiB archived → current |
| --- | ---: | ---: | ---: | ---: | ---: |
| 804 triples, 105,972 B | 1 | 15.6 → 24.9 | 95.4 → 155.8 | 79.1 → 86.0 | 82.1 → 78.8 |
| 80,400 unique, 6,920,166 B | 1 | 297.9 → 165.1 | 401.8 → 317.6 | 171.1 → 112.3 | 174.9 → 110.4 |
| Same unique triples, 6,924,225 B | 100 | 719.9 → 499.7 | 1,773.9 → 3,734.5 | 128.4 → 95.2 | 127.3 → 84.6 |
| Same 804 in each graph, 10,595,715 B | 100 | 843.6 → 690.1 | 1,895.0 → 2,100.1 | 139.1 → 96.7 | 134.6 → 89.5 |

These unpacked 100-graph cases used 103 PUTs and 105 GETs. RustFS elapsed time
for 100 distinct groups ranged from 1.54 to 5.88 seconds within the five
current trials. The archived trials ranged from 1.65 to 1.86 seconds.

## Paired RustFS comparison

The apparent 111% slowdown for 100 distinct groups came from comparing
five writes on one server process with five on a different one. To
separate the writer change from run-to-run variation, we reused the two
actual scale binaries on **one** fresh loopback RustFS 1.1.0 instance.
The [paired runner](dkg_paired.py) rotates case order, alternates which
binary runs first for each case, and stages a fresh copy of v545 for every
commit. Each comparison uses the same input and checks every graph after
reopening. The Rust timer covers only the preloaded db.update call.

Each time column gives the old and new medians in milliseconds. The
relative change compares the two elapsed medians on RustFS. The win count
compares adjacent runs individually. Each RustFS case has eight pairs and
each disk control has four. One warmup per binary per backend is excluded.

| Case | RustFS elapsed | Change | New faster | Client CPU on RustFS | RustFS process CPU | Disk elapsed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 100 graphs, distinct triples | 2,087.3 → 2,033.2 | −2.6% | 5/8 | 345.9 → 147.0 | 295.4 → 322.2 | 1,383.1 → 1,242.8 |
| 100 graphs, repeated triples | 2,066.5 → 1,897.0 | −8.2% | 6/8 | 403.9 → 184.8 | 281.9 → 306.7 | 1,414.9 → 1,231.5 |
| One graph, 804 triples | 111.3 → 108.6 | −2.4% | 5/8 | 13.7 → 10.7 | 21.8 → 21.5 | 34.0 → 34.2 |
| One graph, 80,400 unique triples | 406.1 → 212.8 | −47.6% | 7/8 | 295.3 → 104.5 | 22.2 → 20.6 | 294.1 → 117.4 |

The three apparent regressions did not repeat. The small elapsed
differences for distinct groups and the 804-triple request are within
the observed variation. Client CPU fell in all 32 RustFS pairs. Server
CPU includes background work and its median increased by about 9% in
the two 100-graph cases. Even the disk-only control had a 2,796 ms
outlier for the new writer on distinct groups. These runs do not
establish a cause for individual stalls or a universal speedup.

Client and server CPU times are deltas in process user and system time
sampled at the worker's two output lines around the commit. The two
processes can overlap. Subtracting CPU time from elapsed time cannot
isolate network latency or disk sync time. In trials 4 and 6 of the
distinct 100-graph case, the same new binary took 1,564 and 3,101 ms.
It used 142 and 126 ms of client CPU, and RustFS used 281 and 285 ms
of server CPU. Both wrote exactly 816,277 RDF bytes. The timer captured
real delays, but these observations cannot identify their source.

The parser now borrows canonical terms and builds graph-local IDs
directly. Both writers produce one immutable RDF object per graph for
these four inputs. Each of the 100 objects requires a PUT and a later
verification GET before publication. Both versions make 103 PUTs, 105 GETs
and one DELETE for either 100-graph case. A 10 ms change in the average
duration of the 100 serial data PUTs alone would change wall time by a
second. Per-request latency was not measured in these pairs.

The [paired observations](../evidence/paired-insert.jsonl.gz) include 96
timed writes and four warmups. Group by engine, case and trial after
excluding warmups. The independent wall clock differed from the Rust timer
by at most 0.424 ms. Request and answer hashes matched the archived cases,
including graph identity. All 66 remote prefixes were verified empty.
The archived and current executable SHA-256 values were respectively
`8423f9ec2a8ed5691d1e177e11c48721dbdfc9376061353232a15a910fdddc84`
and `73a5f5853d9a2ef994818ca6486944eb193210236020c5c36159d9a7d7d6bea4`.

## All five requests across engines

Each cell reports median update time in **ms** and median peak worker RSS
in **MiB**. The first row uses the large-request trials above. For each
remaining row we ran five fresh workers per engine, including 20 new
Oxigraph and 20 new Blazegraph writes. All 40 completed within the 1 GiB
embedded process budget. Blazegraph used a 704 MiB heap and 40 MiB of
direct memory allowance for these four requests (96 MiB for the first
row). Every engine received the same request bytes for each case. The
harness checked the stored triples against the input in each named graph.

| Request | s3graph + MinIO | s3graph + RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| 80,400 triples, one graph, 50.58 MB | 350.7 / 180.4 | 536.9 / 230.5 | 939.1 / 566.7 | 9,325.2 / 795.9 |
| 804 triples, one graph, 106 kB | 24.9 / 86.0 | 155.8 / 78.8 | 4.4 / 21.6 | 206.5 / 120.2 |
| 80,400 unique, one graph, 6.92 MB | 165.1 / 112.3 | 317.6 / 110.4 | 569.1 / 301.2 | 2,840.0 / 346.6 |
| Same unique triples across 100 graphs, 6.92 MB | 499.7 / 95.2 | 3,734.5 / 84.6 | 543.8 / 253.9 | 2,891.9 / 346.8 |
| Same 804 in each of 100 graphs, 10.60 MB | 690.1 / 96.7 | 2,100.1 / 89.5 | 586.3 / 266.3 | 2,418.0 / 450.2 |

MinIO had the lowest median time in three cases. Oxigraph led on the
small request and on repeated triples in 100 graphs. Both s3graph clients
had lower peak RSS than either embedded process on all four large writes.
The S3 columns exclude server RSS. See [paired measurements](#comparing-processes-and-servers)
for the combined footprint of the 50.58 MB case. Verification ran in
separate processes for both embedded engines.

## Reproduction

Use the [transaction benchmark setup](README.md#transaction-benchmark)
with the same pinned DKG inputs, fresh fixture copies and an isolated
loopback server. Build the current workspace and record the executable
printed for dkg_get. The previous writer is available at the baseline
commit above. The intermediate experimental executables were local
measurements. Their source configurations are not selectable build modes.

```sh
cargo build --release --locked --bin s3graph
cargo bench --locked --bench dkg_get --no-run
```

Set DKG_BIN to the absolute benchmark executable. Run from the prepared
fixture directory once per server with SERVER set to minio or rustfs.
The standard runner produces three preloaded trials per invocation.
The main comparison here alternated two binaries over four trials each.
The audit command only reads a local file. The memory command requires
the matching local server PID on macOS.

```sh
export PYTHONPATH="$ROOT/benches"
python3 - <<'PY'
from pathlib import Path
from dkg_scale import groups
from dkg_insert import GRAPH
data = b"".join(groups(unrestricted=True))
Path("large.nt").write_bytes(data)
Path("large.ru").write_bytes(f"INSERT DATA {{ GRAPH {GRAPH} {{\n".encode() + data + b"} }")
PY
"$DKG_BIN" insert-audit large.nt
"$DKG_BIN" preloaded "$SERVER" large.nt gc-proof
python3 "$ROOT/benches/dkg_scale.py" "$SERVER" --preloaded --server-pid "$SERVER_PID"
python3 "$ROOT/benches/dkg_scale.py" "$SERVER" --trials 5
python3 "$ROOT/benches/dkg_scale.py" oxigraph --gib --preloaded
python3 "$ROOT/benches/dkg_scale.py" blazegraph --gib --preloaded
python3 "$ROOT/benches/dkg_scale.py" oxigraph --gib --trials 5
python3 "$ROOT/benches/dkg_scale.py" blazegraph --gib --trials 5
```

For the paired control, set OLD and NEW to absolute paths to the archived
and current dkg_get benchmark executables. Use one fresh RustFS process for
the entire first command. Run the disk control after shutting down that
temporary server. Both commands use the same gc-proof directory as above.

```sh
python3 "$ROOT/benches/dkg_paired.py" rustfs "$OLD" "$NEW" --pairs 8 --server-pid "$SERVER_PID" >rustfs-pairs.jsonl
python3 "$ROOT/benches/dkg_paired.py" disk "$OLD" "$NEW" --pairs 4 >disk-pairs.jsonl
```

For each CLI trial use a new empty database directory. Measure the worker
with the platform's process accounting, then check its content and segment
digest in a separate process. The S3 harness verifies results and removes
only its temporary prefix. All 100 prefixes were confirmed empty.

The original streaming-insert.jsonl.gz file contains the token audit and 178 measured
requests. Filter by `series` (cli, timed, paired, scale, embedded or audit).
The large embedded runs use `series=embedded`. Smaller embedded runs use
`series=scale` and `variant=embedded`. For s3graph writes, filter by
`round` (controls or comparison) and `variant` (original, general, stream,
borrowed, combined or final). Combined refers to the intermediate PEG build.
Final refers to the shipped delimiter rule. Time fields use the explicit
unit suffixes us and ns. RSS and footprint fields are bytes.
