# s3graph

**Query immutable RDF snapshots on disk or S3 with SPARQL.** s3graph is a Rust
library and CLI. Build the indexes once, then run queries in your application.
For S3 reads, the client keeps a small trusted file locally and fetches byte
ranges from the objects that match the query.

[Quick start](#quick-start) · [Benchmarks](#benchmarks) · [S3 reads](#s3-reads) · [Rust API](#rust-api) · [Binary format](FORMAT.md) · [Limits](#limits)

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

The CLI writes JSON to stdout and query metrics to stderr. Use
`target/release/s3graph inspect work/demo --segment 0` to see the graph,
index ranges and dictionary layout.

## Benchmarks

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
and `catalog.z`. The CLI only reads from S3.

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

## How it works

1. **Build.** The [importer](src/prepare.rs) sorts bounded runs on disk.
   The [writer](src/writer.rs) assigns local term IDs and writes three
   index orders, SPO, POS and OSP. Each segment identifies its graph once.
2. **Locate.** The reader filters sections by graph and predicate before
   fetching pages. For a single `GRAPH ?g` joined to `VALUES ?g`, it can
   restrict scans to the listed graphs. A bound predicate with a known
   local ID can go directly to the POS index. Other predicates use the
   dictionary.
3. **Read.** The [range reader](src/reader.rs) groups nearby requests and
   shares slices of the response buffer. Each verified dictionary page
   holds up to 512 terms. Independent Zstd frames let the reader decode
   as few as 64 terms from a full page. Decoding packed IDs, decompressing
   frames and reconstructing RDF terms can allocate memory.
4. **Join.** The [SPARQL adapter](src/query.rs) resolves IDs to RDF terms
   before comparing them across sections. It feeds quads directly to
   `spareval` in the same Rust process.

### Graph semantics

Pass a bare path to load the default graph or `IRI=path` to load a named
graph. Repeating an IRI adds another segment to that graph. Each file
is one document. Use N-Triples, Turtle with absolute IRIs or RDF/XML
(including `.owl`). Split mixed-graph inputs before import. Blank nodes
are scoped to their source document. Keep related blank nodes together.

Patterns outside `GRAPH` read the default graph. `GRAPH ?g` visits named
graphs only. Pass `query --union` to use the union of all graphs as the
default. The reader supports SELECT, ASK and graph results. It preserves
SELECT multiplicity and deduplicates CONSTRUCT triples. It rejects FROM
clauses and provides no update endpoint or custom SERVICE handler.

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
| `build --predicate-index` | `frequent` | Store local IDs for predicates in at least four sections. Use `local` for all IDs, `presence` for membership only or `off`. |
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
routing decisions. `dictionary_frames` and `dictionary_decoded` count
decompressions and dictionary output bytes. `copied` measures only the
explicit page-copy experiment. See the [wire format](FORMAT.md) for
frame offsets, flag bytes, integrity checks and legacy layouts.

</details>

## Limits

s3graph targets read-only snapshots from trusted writers. Budget checks
abort the operation on overflow. The 256 MiB benchmark watchdog covers
the query process. Library callers must manage their own process limits.

| Scope | Limits |
| --- | --- |
| Import per document | 24 million temporary IDs, 192 runs, 500,000 blank nodes and one million rows per sort chunk. Temporary disk is required. |
| Reader | 64 MiB of page buffers by default, plus eight parsed dictionary roots. A scan can hold one oversized page separately. |
| Prefetch | Sections up to 64 KiB, at most 16 physical ranges and 16 MiB per batch. |
| Query budget interval | 32,768 reads, 128 MiB transferred, 512 MiB of page materialization and a 180-second time check at reads. |
| Results | 65,536 SELECT rows, 16 MiB of serialized term content and 250,000 unique matches per pattern for cross-section deduplication. |

## Tests

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --no-default-features
```

The [benchmark guide](benches/README.md) covers input digests, local S3
setup, replay commands and the external [W3C fixtures](benches/README.md#optional-original-files-and-w3c-tests).
