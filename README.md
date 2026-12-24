# s3graph

**Query and update RDF graphs on disk or S3 with SPARQL.** s3graph is a Rust
library, CLI and HTTP server. It uses immutable indexed segments and reads verified byte
ranges. A standalone snapshot has a local catalog pin. A transactional database
publishes a versioned catalog and supports atomic changes across graphs.

The standard build uses [Hypergraph](HYPERGRAPH.md) by default in the
Rust API, CLI and HTTP server. It plans connected SELECT joins in one
graph. Other queries use Adaptive when eligible, then the general SPARQL
evaluator. No snapshot rebuild is required.

[Quick start](#quick-start) · [Transactions](#transactions) · [HTTP server](#http-server) · [Benchmarks](#benchmarks) · [S3 reads](#s3-reads) · [Rust API](#rust-api) · [Binary format](FORMAT.md) · [Limits](#limits) · [Next tasks](#next-tasks)

## Quick start

From the repository root, build a snapshot and run a join across two files.
This example uses the bundled data and needs no S3 credentials. It was tested
with Rust 1.93. Use a fresh output directory for each build.

```sh
cargo build --release --locked
mkdir -p work
target/release/s3graph build work/demo \
  urn:factory=examples/domain.nt urn:factory=examples/range.nt
target/release/s3graph query work/demo examples/join.rq
```

Both files belong to the same named graph. One supplies the property's
[domain](examples/domain.nt), the other its [range](examples/range.nt).
The [query](examples/join.rq) needs both objects to answer.

```sparql
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?graph ?property ?range WHERE {
  GRAPH ?graph {
    ?property rdfs:domain <urn:Part> .
    ?property rdfs:range ?range .
  }
}
```

| ?graph | ?property | ?range |
| --- | --- | --- |
| `urn:factory` | `urn:property:quantity` | `http://www.w3.org/2001/XMLSchema#integer` |

The CLI streams a single JSON document to stdout and writes query metrics
to stderr. Check the exit status before treating a document as complete.
Use
`target/release/s3graph inspect work/demo --segment 0` to see the graph,
index ranges and dictionary layout.

## Transactions

Start with the snapshot above. Move a property definition to another graph,
then run the same query against both versions. The join returns one row at
version 1 and no rows at version 2.

```sh
target/release/s3graph tx work/live import --id seed work/demo
target/release/s3graph tx work/live update --id transfer-1 examples/transfer.ru
target/release/s3graph tx work/live query --version 1 examples/join.rq
target/release/s3graph tx work/live query examples/join.rq
target/release/s3graph tx work/live diff 1 2
```

Persistent B+ trees share unchanged catalog pages between commits. Use
`status --version 1` to get a timestamp and `query --at "$stamp" examples/join.rq`
to read as of an RFC 3339 instant. `restore --id revert-1 1` publishes
version 1's data as a new commit. [Time travel and retention](TRANSACTIONS.md#time-travel)

Standalone `INSERT DATA` and N-Quads check existing triples through the
[graph membership tree](TRANSACTIONS.md#checking-individual-triples) by
default. See the [disk and RustFS comparison](MEMBERSHIP.md). On an older
unindexed database, [initialize coverage](ACTIVITY.md#existing-databases)
to enable this path.

Reuse the same request ID and exact contents after an uncertain outcome.
A reader keeps its snapshot while other clients commit. Blind
`INSERT DATA` and N-Quads appends reuse staged segments on a conflict.
For S3, even a transactional reader needs permission to create and delete
its pin. See [Rust API, isolation, recovery and GC](TRANSACTIONS.md).

The transaction CLI selects catalog pages for each query. In Rust, use
[`prepare_query`](TRANSACTIONS.md#selective-snapshots-and-shared-metadata)
for a selective view and reuse the Database handle for its shared metadata
cache. To merge small segments in one graph and repack fragmented metadata,
run [incremental maintenance](TRANSACTIONS.md#incremental-maintenance)
explicitly, for example `s3graph tx work/live maintain --id maintenance-1`.

## HTTP server

Start a transactional database on disk. The server creates the directory
if necessary. Use a dedicated S3 prefix with `--bucket` for remote storage.

```sh
target/release/s3graph serve work/http-db --bind 127.0.0.1:7878
```

Large N-Quads and `INSERT DATA` uploads are prepared incrementally and
committed atomically. See [streaming uploads](HTTP.md#streaming-uploads)
for fallback, scratch space and retry behavior, and the [50-case comparison
and eight concurrent uploads](evidence/http-stream/README.md).

For repeated HTTP queries, try `--rdf-cache-mib 16`. Benchmark `--singleflight`
separately with concurrent readers before enabling it.
[Read controls](HTTP.md#sharing-immutable-reads) and the
[RustFS comparison](evidence/read-ablation/README.md) cover the memory
cost, request counts and measured effects of each option.

The server and Rust database use exact indexed graph counts, compact
duplicate keys and up to 32 MiB of shared decoded pages by default.
The aggregate workspace budget remains opt-in.
See [memory controls](HTTP.md#reducing-read-memory) and
[measurements with 1 to 16 clients](evidence/memory-read/README.md).

Open [the dashboard](http://127.0.0.1:7878/) to inspect writes, RDF changes
by graph, server RAM and CPU, and run SPARQL. **Last commit** shows the
most recent activity on an idle database. See the [dashboard guide](HTTP.md#dashboard)
for measurement scope and storage costs.

From another terminal, write to a named graph and query it.

```sh
curl -i http://127.0.0.1:7878/sparql \
  -H 'Content-Type: application/sparql-update' \
  -H 'Idempotency-Key: demo-1' \
  --data-binary 'INSERT DATA { GRAPH <urn:demo> { <urn:item> <urn:name> "Example" } }'

curl -G http://127.0.0.1:7878/sparql \
  --data-urlencode 'query=SELECT ?name WHERE { GRAPH <urn:demo> { ?s <urn:name> ?name } }'
```

The server has **no authentication or TLS** and binds to loopback by
default. Anyone with access can modify the database. Reads stream from
a pinned snapshot while other clients commit. POST N-Quads to `/update` or
request N-Quads for CONSTRUCT and DESCRIBE. The server automatically
reevaluates read-dependent updates after confirmed publication conflicts
up to `--max-update-retries` times (default 16). See the [HTTP guide](HTTP.md)
for formats, S3, cancellation, metrics and operational limits.

By default, `s3graph serve` publishes up to eight ready updates together
on disk and S3, including RustFS. Each successful new update gets its own
version. A lone update proceeds without waiting for more requests.
Use `--group-commit 0` for independent writers or `--group-commit 1` to
serialize individual publications. See [group commit](HTTP.md#group-commit)
and the [RustFS measurements](GROUP_COMMIT.md).

## Benchmarks

The [concurrent client test](benches/CONCURRENCY.md) ports Blazegraph's
quad workload to the s3graph Rust API. Run a short check with
`cargo bench --bench concurrency -- smoke`. The longer profiles are opt-in.

### Streaming SELECT after INSERT DATA

The [read benchmark](benches/STREAMING_READ.md) compares the same five DKG
batches on local HTTPS MinIO, RustFS, Oxigraph and Blazegraph. It checks
every binding and records first-row latency separately for s3graph. A full
scan of the long-literal batch now delivers all 80,400 rows with 52,587,029
bytes of RDF terms. The [CLI checks](evidence/streaming-read.json) also
cover LUBM(10) Q6 and Q14 with default settings.

The [follow-up reader comparison](benches/GRAPH_REUSE.md) isolates the cost
of duplicate detection and sharing parsed RDF terms across graph dictionaries.
Both optimizations are enabled by default. They leave the stored bytes unchanged.

### Reducing GETs on fragmented graphs

On local HTTPS MinIO, opening version 129 and reading all 129 values
from one frequently updated graph took **3 GETs** with shared caching,
selective reads and both maintenance passes, down from **138** in the
original B+ layout. The paired median fell from **44.62 to 2.08 ms**.
Merging that graph alone reached 5 GETs. Maintenance was invoked only
on the last append. Its combined cost added 135 GETs and one PUT over
128 appends. A query spanning the other 96 graphs still used 98 GETs.
[Six-way comparison, disk, raw data and reproduction](GET_COST.md)

### Transactional reads on 544 DKG testnet snapshots

On the original graph layout, the default reader reduced a fixed-graph
query from **36 GETs and 6.89 ms** to **5 GETs and 2.71 ms** on loopback
MinIO. Repacking the catalog reached 3 GETs but raised total bytes from
48,240 to 244,911. Across 273 matching graphs, even the combined treatment
needed 321 RDF GETs and two metadata GETs. The cross-graph query showed
no clear latency improvement. All 1,152 SELECT executions matched the
reference bindings. [DKG measurements, replay and raw trials](DKG_GET.md)

### Packing transactional RDF across graphs

`s3graph tx work/live pack --id pack-1 --object-bytes 65536` can share
one object across independent graphs. It leaves RDF bytes unchanged.
Across 273 matching DKG graphs the 64 KiB target reduced total MinIO
GETs from **356 to 185** and paired time from **65.82 to 55.56 ms**.
The 8 MiB target used **164 GETs** but took **88.62 ms**. One fixed graph
still used five GETs. [Measurements against embedded Oxigraph and
Blazegraph](DKG_PACK.md) include fresh processes, warm queries, storage,
update replay, maintenance cost and full answer checks.
[Transaction API and retention](TRANSACTIONS.md#packing-rdf-across-graphs)

**INSERT DATA.** The [write comparison](DKG_PACK.md#insert-data) uses
fresh copies of the same 544-graph store. For 804 triples in one commit,
median write times after open were 41.39 ms on disk and 13.01 ms on
MinIO for s3graph, 4.46 ms for Oxigraph and 198.91 ms for Blazegraph.
In 16 commits, the corresponding totals were 520.27, 96.89, 4.78 and
418.63 ms. The engines use different durability settings. All 60 new
graphs matched the source after reopening.

### Binary catalog

With 10,000 objects and 20,000 sections, the [binary catalog](FORMAT.md#pin-and-catalog)
occupies **1,622,032 B** with Zstd, down **45.9%** from 2,999,305 B for
JSON with zlib. Opening and checking the catalog from memory took **5.81 ms**
at the median, down from 52.99 ms. These times exclude disk, network and
SPARQL. Both formats produced identical results on 1,000 and 10,000 objects
and two layouts of the 544-graph dataset.
[Method and controls](benches/README.md#binary-catalog) · [Raw trials](evidence/catalog-binary.jsonl)

### Time travel and small writes

With 97 graphs and 129 versions, opening version 1 on loopback MinIO
fell from **130 to 4 GETs** and from **52.51 to 2.37 ms**. Across 128
one-triple appends, total acknowledged bytes fell **72.7%**. GETs rose
from 512 to 708, with 512 PUTs in both runs. Opening the latest version
and running the first SELECT took **57.17 ms**, up from **45.60 ms**.
These are three-trial medians on a fragmented synthetic database.
[History benchmark, raw trials and trade-offs](HISTORY.md)

### Transactional reads and writes

On a synthetic two-graph fixture with 6,000 quads, opening a version and
running the first JOIN on loopback MinIO took **6.89 ms** at the median,
compared with **4.81 ms** using a standalone catalog. Both read the same
37,479-byte segment in one GET. Repeating the JOIN on the open reader
needed no requests. Moving 100 values across graphs in one update took
**15.08 ms** on MinIO and **34.15 ms** on disk. These five-run client
measurements exclude service memory and snapshot close from query latency.
[Workload, request counts and limitations](TRANSACTIONS.md#measurements) · [Raw trials](evidence/transactions-tree.jsonl)

### Earlier engine comparisons

The engine comparisons and optimization studies below predate the binary
catalog. They used JSON with zlib. The two DKG engine comparisons used
the `frequent` catalog and the baseline reader. The
[optimization study](#query-optimizations) isolates the effect of the
query optimizations on the same input.

### LUBM joins

The [Hypergraph planner](HYPERGRAPH.md) chooses a join tree, build
sides and keys for connected SELECT patterns. A later
[binding optimization](evidence/hypergraph/bindings/README.md) keeps local
dictionary IDs through single-section joins. On MinIO the median peak
client RSS for LUBM Q9 at ten universities fell from 108 to 40 MiB
against the earlier hypergraph executor.

[Multi-section joins](evidence/hypergraph/translation/README.md) now share
four-byte bindings across dictionaries in one graph. On LUBM(10) with
eight sections partitioned by predicate, Q9 dropped from 602 to 272 ms
on loopback MinIO with the same plan and 99 query GETs. With 32 sections
on LUBM(1) the first Q9 was slightly slower. The translation table lives
for one query and requires no snapshot rewrite.

The [planner comparison](evidence/hypergraph/feedback/README.md) measures
14 LUBM queries with bound-value estimates and runtime join selection.
On ten universities spread across eight objects the full first pass on
loopback MinIO took 15.92 s with Adaptive, 4.39 s with the previous
Hypergraph planner and 3.76 s with both changes. Runtime selection alone
took 3.45 s. The combined mode reduced query transfer from 81.20 to
51.32 MB versus previous Hypergraph.

The [cycle study](evidence/hypergraph/cycles/README.md) repeats that
workload with the previous and current Hypergraph binaries. Q2 and Q9
together went from 1,358 to **165 query GETs**. The complete first
pass fell from 3.52 to 2.87 s on local MinIO and from 2.56 to 2.30 s
on local RustFS. Repeats already had zero GETs. Oxigraph completed the
same isolated queries in 1.53 s and Blazegraph in 4.10 s on disk.
The study also covers one-section graphs and persistent local sessions.
Use `--planner adaptive` on `query` or `tx ... query` for the former
default or `--planner stock` for the general evaluator. Builds without
the `lateral` feature default to Stock.

The following older comparisons used a different build and answer policy.

With [ten universities](LUBM10.md) and 2,160,529 triples, the adaptive
reader took **4.30 s** for the second pass, compared with 2.20 s for
the static hash control, 1.49 s for Oxigraph and 1.40 s for Blazegraph.
Q9 accounted for about 78% of the adaptive time. It performed 117,103
individual enrollment checks. All 1,400 executions matched the reference.
The benchmark raised the SELECT row ceiling for the larger result sets.

On [one university](ADAPTIVE.md), all 14 queries matched the independent reference
on all three engines. On the second pass, the
default took **95.47 ms**, Oxigraph 176.24 ms and Blazegraph 289.41 ms.
Oxigraph was faster on six queries. With the same s3graph snapshot and
cache settings, static hash took 177.07 ms and lateral took 700.92 ms.
The new executor uses the actual left input size to choose at each join.
All five configurations ran locally on 173,606 materialized triples.
[Reproduce the run](benches/lubm/README.md) · [Original comparison](LUBM.md).

### One predicate across 544 named graphs

We ran the same query on **2,523,009 quads** from 544 public DKG testnet
snapshots. The export omitted graph names, so each snapshot received a
graph IRI derived from its key. All five configurations returned the
same **1,645 rows**, including duplicates.

```sparql
SELECT ?g ?s ?name WHERE {
  GRAPH ?g { ?s <https://schema.org/name> ?name }
}
```

| Engine and storage | First query incl. open | First query excl. open | Repeat | Peak RSS |
| --- | ---: | ---: | ---: | ---: |
| s3graph · local files | 18.89 ms | 17.45 ms | 7.42 ms | 49.39 MiB |
| s3graph · MinIO | 97.61 ms | 88.23 ms | 7.77 ms | 55.53 MiB |
| s3graph · RustFS | 78.60 ms | 70.37 ms | 6.85 ms | 56.56 MiB |
| Oxigraph · embedded | 19.88 ms | 17.75 ms | 8.57 ms | 60.48 MiB |
| Blazegraph · embedded | 364.65 ms | 92.83 ms | 7.10 ms | 96.30 MiB |

**What the S3 numbers mean.** Both servers ran locally over HTTPS. Each
first query fetched **1.36 MB in 322 GETs**, including the catalog. The
reader retained 33.27 MiB of buffers. Repeating the query on the same
reader required **zero GETs**. The evaluator ran SPARQL again using cached
pages. Starting a new CLI process creates a fresh reader.

**How we measured.** Times are medians of five fresh processes on an Apple
M3 running macOS. The first query starts with an empty reader cache.
OS and server caches stayed enabled. Timings exclude process startup,
S3 client setup and answer verification. RSS is the highest query-process
peak across trials and excludes the S3 server. The repeat ranges for
s3graph on disk and Blazegraph overlap. This is one selective query on
one corpus. Remote network latency, concurrency and other query shapes
can change the results.

### Rule lookup with 34 OPTIONAL clauses

The second query selects five graphs from the same 544. It looks up
many properties of each subject using `OPTIONAL`, with a `UNION`,
`SELECT DISTINCT` and sorting. This tests a wide join on a shared subject.
It does not measure long paths through a graph. All 52 timed executions
returned the same **500 rows across 29 columns**, including unbound fields.

| Engine and storage | First query incl. open | First query excl. open | Repeat | Peak RSS |
| --- | ---: | ---: | ---: | ---: |
| s3graph · local files | 86.67 ms | 85.19 ms | 84.33 ms | 11.16 MiB |
| s3graph · MinIO | 99.62 ms | 90.09 ms | 84.80 ms | 15.20 MiB |
| s3graph · RustFS | 99.28 ms | 88.32 ms | 86.30 ms | 14.94 MiB |
| Oxigraph · five graphs supplied via API | 75.58 ms | 73.52 ms | 68.17 ms | 51.03 MiB |
| Blazegraph · embedded | 389.11 ms | 132.19 ms | 41.58 ms | 100.14 MiB |

**Six GETs on the first query, zero on repeat.** s3graph derived the five
graph names from `VALUES` in the query. One GET fetched the catalog and
five fetched the objects, totaling 109,099 bytes. The evaluator made
16,535 in-process calls to find matching triples on each run. Those calls
still take time when the pages are cached. Blazegraph completed the repeat
in about half the time of s3graph on disk.

The table uses the same five-pair method as above. The Oxigraph row
additionally passes the five graph names through its `named_graphs` API.
With only the SPARQL text, a separate **single pair** on Oxigraph took
89.98 **seconds** including open and 79.58 seconds on repeat. Graph
selection makes a large difference for this particular query.

[Join workload and checks](benches/README.md#optional-joins-across-five-named-graphs) · [Raw timings and I/O](evidence/join-pairs.jsonl)

### Query optimizations

New standalone snapshots use **`bloom-v1`**. The writer stores section-local IDs
for frequent predicates and a Bloom filter for rare ones. The reader
automatically routes bound graphs to their segments, reuses verified SPO
subject ranges and removes simple `OPTIONAL` branches when it can prove
the predicate is absent. The quick start uses all four defaults.

In a [separate controlled run](OPTIONAL.md), the same 500-row rule lookup
went from 16,535 to 3,535 in-process calls. All settings made six reads
on the first query and zero on repeat. Times are medians in milliseconds.

| Storage | Baseline first / repeat | Current defaults first / repeat | Default peak RSS |
| --- | ---: | ---: | ---: |
| Disk | 90.50 / 88.51 | 17.71 / 15.22 | 11.02 MiB |
| MinIO | 102.52 / 89.07 | 30.18 / 15.16 | 14.62 MiB |
| RustFS | 101.61 / 89.26 | 26.51 / 15.59 | 14.70 MiB |

Bloom added 28,656 bytes to the 80,488-byte JSON catalog. Its biggest benefit
was on a separate rare-predicate lookup across all 544 graphs. First-query
GETs fell from 677 to 11. The exact `presence` index used three.
See the [measurements and trade-offs](OPTIONAL.md) for all variants.

### Storage for the same data

| Persisted data | Logical size | Allocated on disk |
| --- | ---: | ---: |
| s3graph snapshot | 26.01 MB | 27.37 MB |
| Oxigraph database | 1,167.36 MB | 1,167.43 MB |
| Blazegraph journal | 1,092.42 MB | 980.17 MB |

Sizes use decimal MB. The s3graph total includes all 544 objects, the
catalog and the local pin. Oxigraph and Blazegraph have different indexes
and support updates. The table compares the files these configurations
produced. It excludes temporary build space and S3 server storage overhead.

[Method and cache controls](FRAMES.md#current-defaults) · [Raw timings](evidence/default64-pairs.jsonl) · [Snapshot sizes](evidence/frame-storage.jsonl) · [Database sizes](evidence/frame-checks.json) · [Run the benchmarks](benches/README.md)

<details>
<summary>Earlier experiments with 1,000 and 10,000 objects, DBpedia, GO and Schema.org</summary>

The synthetic join spans 15,811,072 triples in ten named graphs. The
domain and range of each matching property live in separate objects.
These are medians of three first queries with the earlier 512-term
dictionary frames and a 32 MiB cache. The GET count includes the catalog.

| Objects | Graph scope | Rows | Local files | Local MinIO | GETs |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1,000 | All named graphs | 1,000 | 33.32 ms | 192.02 ms | 979 |
| 1,000 | Graph 03 | 102 | 8.18 ms | 46.46 ms | 101 |
| 10,000 | All named graphs | 1,000 | 104.59 ms | 616.08 ms | 2,001 |
| 10,000 | Graph 03 | 102 | 49.51 ms | 124.09 ms | 205 |

On **20,208,729 triples** from DBpedia, GO and Schema.org, adaptive ID
packing reduced the combined object size from 778.46 MB to 362.72 MB
with the same compressed dictionary. The [nine-subject query](benches/fixtures/query.rq)
returned 162 rows and read 1.96 MB in 134 GETs.

[Named graph results](RESULTS.md#named-graphs) · [Real RDF results](RESULTS.md#real-rdf-documents) · [Padding and copies](RESULTS.md#padding-and-buffer-ownership) · [Predicate index](PREDICATES.md)

</details>

## S3 reads

Build the snapshot locally. Use your own upload tooling to place its
numbered `.bin` files and `catalog.z` under the same immutable bucket
prefix. Keep the matching `pin.json` in a trusted local directory. For
the quick start snapshot, the remote objects are `00000.bin`, `00001.bin`
and `catalog.z`. The standalone query command only reads from S3. The [transaction commands](TRANSACTIONS.md#cli) use a separate writable prefix.

Set `AWS_ENDPOINT_URL_S3` to the HTTPS origin and supply `AWS_DEFAULT_REGION`,
`AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` through the environment.
Use `AWS_CA_BUNDLE` for a custom certificate bundle. Keep credentials out
of arguments and project files. The client uses path-style SigV4 with a
static key pair and disables redirects and proxies.

```sh
target/release/s3graph query work/demo examples/join.rq \
  --bucket "$BUCKET" --prefix "$SNAPSHOT_PREFIX"
```

Set `BUCKET` to the bucket name and `SNAPSHOT_PREFIX` to a prefix ending
in `/`. Omit `--prefix` for the bucket root. The reader verifies the
catalog against the pin, then checks page bounds and SHA-256 digests.
Trust the writer and its catalog summaries. Keep all graphs in a snapshot
within one authorization boundary because a range can span multiple graphs.

## Rust API

Reuse one `Reader` to keep verified pages available between queries. The
following example uses the local snapshot from [Quick start](#quick-start).
`replay()` resets counters and query budgets while retaining cached data.

```rust
use s3graph::{reader::Reader, store::Local, writer::Anchor};
use std::{fs, path::PathBuf};

fn main() -> anyhow::Result<()> {
    let dir = PathBuf::from("work/demo");
    let pin: Anchor = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
    let mut reader = Reader::open(Box::new(Local(dir)), &pin, Default::default())?;
    let query = fs::read_to_string("examples/join.rq")?;

    let first = reader.query(&query)?;
    reader.replay();
    let second = reader.query(&query)?;
    assert_eq!(first, second);
    println!("Repeat reads = {}", reader.metrics().reads);
    Ok(())
}
```

### Streaming results

Both CLI query commands stream by default. In Rust, match on the result
and pull one binding at a time. The iterator borrows the reader. Dropping
it cancels the remaining work. An error can occur after earlier rows were
delivered, for example if a later S3 range fails verification.

```rust
use s3graph::{query::QueryStream, reader::Reader};

fn visit(reader: &Reader, query: &str) -> anyhow::Result<()> {
    if let QueryStream::Select { vars, rows } = reader.query_stream(query)? {
        for row in rows {
            for (name, value) in vars.iter().zip(row?) {
                println!("{name} = {value:?}");
            }
        }
    }
    Ok(())
}
```

`Binding` contains one optional RDF string per projected variable. An
unbound variable produces `None`. SELECT preserves duplicates and ordering
specified by SPARQL. `QueryStream::Ask` holds a boolean. `QueryStream::Graph`
yields unique N-Triples lines in encounter order. Graph deduplication
starts in memory. When its 4 MiB logical target is reached, it switches
to exact keys in an anonymous local temporary file using redb. Disk usage
then scales with unique triples. Closing the stream releases the file.

Use `stream.write_json(buffered_writer)` for the existing JSON shape.
The output buffer, current binding, reader caches and query operator state
are separate. ORDER BY, DISTINCT, aggregates and join batches can require
memory or work before the first row. `Reader::query` and `stream.collect()`
still collect the entire answer, including sorting graph output.
`Snapshot::query_stream`, `PreparedSnapshot::execute_stream` and
`Transaction::query_with` expose the same output for versioned reads.

## How it works

1. **Build.** The [importer](src/prepare.rs) sorts bounded runs on disk.
   The [writer](src/writer.rs) assigns local term IDs and writes three
   index orders, SPO, POS and OSP. Each segment identifies its graph once.
2. **Locate.** The reader verifies the [binary catalog](FORMAT.md#pin-and-catalog)
   and borrows names, postings and section records from the input buffer
   or one Zstd output buffer. It filters sections by graph and predicate
   before fetching pages. For a single `GRAPH ?g` joined to `VALUES ?g`, it can
   restrict scans to the listed graphs. A bound predicate with a known
   local ID can go directly to the POS index. Other predicates use the
   dictionary.
3. **Read.** The [range reader](src/reader.rs) groups nearby requests and
   shares slices of the response buffer. Each verified dictionary page
   holds up to 512 terms. Independent Zstd frames let the reader decode
   as few as 64 terms from a full page. Decoding packed IDs, decompressing
   frames and reconstructing RDF terms can allocate memory.
4. **Join.** [Hypergraph](src/planner/mod.rs) chooses a join tree and
   hash or bound lookups. It keeps local IDs within one dictionary and
   translates IDs across dictionaries using exact RDF term identity.
   The [adaptive fallback](src/adaptive.rs) keeps the pattern order from
   `sparopt` and chooses a join per batch for eligible SELECT queries.
   Remaining shapes use the general `spareval` evaluator. Check
   `planner_used` and `fallback_reason` to see the actual path. The
   `joins` metric records the first 128 adaptive decisions.
   A separate [OPTIONAL rule](ADAPTIVE.md#optional-scans-of-bound-graphs)
   lets the general evaluator open a named graph directly when the left
   side already binds its name. `graph_lateral_joins` counts these rewrites.

### Graph semantics

Pass a bare path to load the default graph or `IRI=path` to load a named
graph. Repeating an IRI adds another segment to that graph. Each file
is one document. Use N-Triples, Turtle with absolute IRIs or RDF/XML
(including `.owl`). Split mixed-graph inputs before import. Blank nodes
are scoped to their source document. Keep related blank nodes together.

Patterns outside `GRAPH` read the default graph. `GRAPH ?g` visits named
graphs only. Pass `query --union` to use the union of all graphs as the
default. Explicit `FROM` and `FROM NAMED` clauses override that choice and
select graphs from the pinned local catalog. The reader supports SELECT,
ASK and graph results. It preserves SELECT multiplicity and deduplicates
CONSTRUCT triples. There is no remote SERVICE handler. Submit updates via
`tx update`, the Rust API or [HTTP](HTTP.md). See the
[DKG node integration check](HTTP.md#dkg-node-integration-check).

## Compact a local snapshot

Combine small segments into fewer physical objects without re-encoding
RDF or adding padding. Use a new destination directory.

```sh
target/release/s3graph compact work/demo work/packed-demo --object-bytes 8388608
target/release/s3graph inspect work/packed-demo --segment 1
target/release/s3graph query work/packed-demo examples/join.rq
```

The target is 8 MiB by default. Oversized segments get their own object.
Compaction preserves graph IDs, blank nodes, dictionaries and index pages.
The [catalog](FORMAT.md#physical-placement) records each segment's base
offset. Both original and compacted snapshots remain readable.

<details>
<summary>Writer options, range grouping and counters</summary>

| Option | Default | Effect |
| --- | --- | --- |
| `build --codec` | `adaptive-v1` | Choose adaptive packing, `packed-v1` or `raw` u32 IDs. |
| `build --frame-terms` | `64` | Use 16, 32, 64 or 128 terms per Zstd frame, or 512 for the original layout. |
| `build --flags` | `7` | Combine namespace prefixes (1), front coding (2) and Zstd (4). Uncompressed pages use 512 terms. |
| `build --predicate-index` | `bloom-v1` | Store IDs for predicates in at least four sections and filter rarer keys. Other modes are `frequent` (IDs only for common keys), `local` (all IDs), `presence` (exact membership) and `off`. |
| `build --aligned` | Off | Align stored page starts to eight bytes. |
| `query --cache-mib` | `64` | Set the per-reader limit for retained page buffers. Memory is allocated on demand. |
| `query --max-gap-bytes` | `4096` | Limit intervening bytes in one merged read. Zero allows adjacent ranges only. |
| `query --max-range-bytes` | `1048576` | Limit a merged read to 1 MiB by default. Zero disables merging. The maximum is 16 MiB. |

A single page or section can exceed the configured merge limit. `calls`
counts triple-pattern lookups inside the query process. `reads` counts
storage reads including the catalog, `gets` counts HTTP GETs and `bytes` includes
`gap_bytes`. `touched` counts physical data objects and `segments_touched`
counts logical segments. Compare `cache_bytes` with `cache_limit_bytes`
to see how much of the budget is in use. The Rust equivalent of
`--cache-mib` is `Reader::set_cache_mib`.

`predicate_skips`, `predicate_lookups` and `predicate_id_hits` report
routing decisions. `segment_checks` counts segments visited by scans,
`subject_hits` counts reused SPO ranges and `optionals_removed` counts
branches removed before evaluation. `dictionary_frames` and `dictionary_decoded` count
decompressions and dictionary output bytes. `copied` measures only the
explicit page-copy experiment. See the [wire format](FORMAT.md) for
frame offsets, flag bytes, integrity checks and legacy layouts.

</details>

## Limits

Use trusted writers. Budget checks abort the operation on overflow.
The 256 MiB watchdog in the engine comparisons covers the query process.
Library callers must manage their own process limits. See the separate
[transaction limits](TRANSACTIONS.md#limits) for update and metadata budgets.

| Scope | Limits |
| --- | --- |
| Catalog or version pack | At most 16 MiB per stored object. Standalone catalogs and individual tree pages decode to less than 64 MiB. Active metadata has a 64 MiB logical budget. A database handle shares an 8 MiB metadata cache with its clones. |
| Import per document | 24 million temporary IDs, 192 runs, 500,000 blank nodes and one million rows per sort chunk. Temporary disk is required. |
| Reader | 64 MiB of page buffers by default, plus eight parsed dictionary roots, 128 subject descriptors, the graph directory and up to 1 MiB of logical charges for shared parsed terms. A scan can hold one oversized page separately. |
| Adaptive joins | 32 MiB of logical charges shared by the join stages. This excludes page buffers, scan state, in-flight rows and results. |
| Prefetch | Sections up to 64 KiB, at most 16 physical ranges and 16 MiB per batch. |
| Query budget interval | 32,768 reads, 128 MiB transferred, 512 MiB of page materialization and a 180-second time check at reads. |
| Results | No default row or answer-byte ceiling. A finite Rust `Policy::max_select_rows` reports an error on the first excess binding. Use SPARQL `LIMIT` for a successful restricted result. |
| Cross-section deduplication | The general reader keeps compact keys with a logical target of 32 MiB per pattern, then spills to temporary disk. A default union merges all its candidates into one output graph. Translated hypergraph scans use an exact pair set with an 8 MiB memory target per scan and temporary disk overflow. Single-candidate scans need no duplicate set. Only disabling both compact keys and the shared workspace restores the old 250,000-match guard. |

## Next tasks

The current priority remains reducing GET requests for the persistent B+ tree
and the latest snapshot. The following tasks are planned.

- [ ] **Add reproducible concurrency and stress tests.** Run 16 readers and
  4 writers with a seeded mix of queries, inserts, deletes and atomic updates
  alongside time travel, compaction and GC. Check snapshot consistency,
  conflicts and retries against a reference model. Interrupt test writers
  before and after HEAD publication and verify recovery without lost,
  partial or duplicate commits. Track latency, throughput, conflicts, RSS,
  physical footprint and S3 object growth. Include a short CI check and
  opt-in 10-minute, 2-hour and 24-hour runs with a 256 MiB client budget.
- [x] **Budget cross-section deduplication in bytes.** The
  [read memory experiment](evidence/memory-read/README.md) covers exact
  spill, planner eligibility and duplicate-heavy counts. The original
  250,000-match guard remains active when both compact keys and the
  shared workspace are disabled. The transaction writer has a separate
  `MAX_CHANGES` limit.

## Tests

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --no-default-features
```

The [benchmark guide](benches/README.md) covers input digests, local S3
setup, replay commands and the external [W3C fixtures](benches/README.md#optional-original-files-and-w3c-tests).
