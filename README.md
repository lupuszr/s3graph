# s3graph

Build an immutable RDF snapshot, inspect its binary pages and query it with
SPARQL. The evaluator runs in the same Rust process as the local or S3
range reader. The default writer combines R226DIC1 dictionaries, adaptive
triple pages and a graph-scoped catalog.

[Byte format](FORMAT.md) · [Measurements](RESULTS.md) · [Reproduction](benches/README.md)

[Predicate search measurements](PREDICATES.md) cover 544 graph snapshots
on local files and loopback MinIO.
[Dictionary frame measurements](FRAMES.md) compare disk, local MinIO and
local RustFS with the same two SELECTs on Oxigraph and Blazegraph.
[The current defaults](FRAMES.md#current-defaults) use 64 terms per Zstd
frame and a 64 MiB per-reader cache ceiling.

## A cross-object join

Tested with Rust 1.93. Use a fresh output directory on each build.

```sh
cargo build --release --locked
mkdir -p work
target/release/s3graph build work/demo \
  urn:factory=examples/domain.nt urn:factory=examples/range.nt
target/release/s3graph inspect work/demo --segment 0
target/release/s3graph query work/demo examples/join.rq
```

Each file becomes a separate object. The result binds `?graph` to
`<urn:factory>`, `?property` to `<urn:property:quantity>` and `?range` to
`<http://www.w3.org/2001/XMLSchema#integer>`. The two subject IDs are
resolved independently. The query needs both objects.

Supply a bare file path for a default graph document or `IRI=path` for a
named graph. The CLI splits at the first equals sign. Use N-Triples,
Turtle with absolute IRIs or RDF/XML, including files with the owl
extension. Each input is one independent RDF document. Document-local
blank nodes are standardized apart. Partition mixed named-graph datasets
before importing. For the original graph partition, keep related blank
nodes in the same input document. Repeating a graph name adds a segment.
Empty named graphs are represented in the catalog.

The CLI prints one JSON result on stdout. Query counters go to stderr.
Use `query --union` for an explicit union default over all graphs. By
default a query outside GRAPH reads only default documents. GRAPH ?g
excludes the default graph. SELECT preserves multiplicities, ASK returns
a Boolean and CONSTRUCT returns a set of serialized triples. FROM clauses
are rejected. There is no custom SERVICE handler or update endpoint.

Use `build --codec raw` for three plain u32 IDs per index row, `--codec
packed-v1` for frame packing or `--codec adaptive-v1` for the default.
`--flags 0..7` selects dictionary features. `--aligned` aligns page starts
to eight bytes. Inspect the actual offsets with `inspect`.

### Selective Zstd decoding

The default writer compresses 64 terms in each Zstd frame. Override this
with `build --frame-terms 16`, 32, 128 or 512. Use 512 to write the
original layout for older readers. Existing snapshots stay readable
without rebuilding. Uncompressed dictionaries always use whole pages.
Independent frames require Zstd and an updated reader. Page integrity and range reads still operate on
up to 512 terms. One read can feed many separately decoded frames.
`dictionary_frames` counts decompressions. `dictionary_decoded` counts
dictionary output bytes, excluding the outer seek table. See the
[binary layout](FORMAT.md#independent-dictionary-frames).

## Bound predicates

`build --predicate-index frequent` is the default. It stores exact section
lists and section-local IDs for predicates found in at least four sections.
For other predicates the reader uses normal dictionary lookup. Choose
`local` for all predicates, `presence` for complete membership without IDs,
or `off` to omit the table. These modes change only the catalog. The
physical RDF data and dictionary bytes stay the same. Existing snapshots
continue to work. Rebuild from source to add the optional index.

Before prefetch, the reader intersects graph scope and section filters
with the predicate list. With a local ID, a pattern such as
`?s <urn:p> ?o` goes directly to POS and reuses the supplied IRI.
Subject and object bindings can still require the same dictionary page.
Counters report eliminated sections (`predicate_skips`), reverse lookups
(`predicate_lookups`), IDs used (`predicate_id_hits`) and materialized
dictionary bytes (`dictionary_decoded`).

## Compact a local snapshot

```sh
target/release/s3graph compact work/demo work/packed-demo --object-bytes 8388608
target/release/s3graph inspect work/packed-demo --segment 1
target/release/s3graph query work/packed-demo examples/join.rq \
  --max-gap-bytes 4096 --max-range-bytes 1048576
```

Use a new destination directory. The default target is 8 MiB. The
compactor streams whole segments in catalog order into new files. A
segment larger than the target gets its own object. This writes the
payload once, with no RDF parsing, page decoding, re-encoding, or added
padding. It validates the source catalog and physical sizes. The reader
verifies each pinned page when used. Keep a single authorization boundary
per snapshot since one physical read can span multiple graphs.

The new catalog is `rfc226-graphs-2`. The original catalog remains
readable. `inspect` reports the physical file name, total length and
segment base. Add that base to each segment's page offsets to obtain
file offsets. Graph identity, blank nodes, local dictionaries
and the three triple orders remain unchanged.

The reader merges nearby requested ranges in the same object. The
defaults allow a gap of 4,096 bytes and a total merged span of 1 MiB.
A gap limit of zero allows adjacent ranges only. A range limit of zero
disables merging. The maximum configurable merged length is 16 MiB.
An individual page or small section can exceed a chosen merge limit.
The reader plans small sections together across segments and groups
index and dictionary pages within each larger section. Separate query
steps that discover additional ranges can still require more reads.

The counters distinguish physical data objects (`touched`) and logical
segments (`segments_touched`). `bytes` includes `gap_bytes`. `reads` also
counts the catalog and `gets` counts remote requests. Grouping uses
`Bytes::slice` into the same response buffer. Each shared allocation is
charged once until its last cached slice is evicted. Raw page views use
no additional payload copy. The transport fills the original buffer.
Zstd and bitpacking require decoded buffers, and reconstructing RDF terms
can allocate. `copied` tracks the explicit page-copy experiment only.

## S3 reads

Keep the trusted local pin in the snapshot directory. For a snapshot
already present in an authorized bucket, set AWS_ENDPOINT_URL_S3 to
its HTTPS origin and supply AWS_DEFAULT_REGION, AWS_ACCESS_KEY_ID and
AWS_SECRET_ACCESS_KEY through the environment. AWS_CA_BUNDLE optionally
selects a local certificate bundle. Keep credentials outside arguments
and project files. The client implements path-style SigV4 with a static
key pair, no redirects, no proxies and no credential discovery. A nonempty
prefix must end in a slash. The reader only requests catalog.z and numeric
object names under that prefix.

```sh
target/release/s3graph query work/demo examples/join.rq \
  --bucket "$BUCKET" --prefix "$SNAPSHOT_PREFIX"
```

The CLI has no remote publishing or deletion command. The test harness
has its own loopback restriction and private receipts under the work
directory. No external endpoint was used for these measurements.

## Modules and bounds

- [prepare](src/prepare.rs) parses RDF into bounded term runs, heap-merges
  the runs, remaps temporary IDs and sorts three orders in chunks. Limits
  include 24 million temporary IDs, 192 runs, 500,000 blank nodes and
  one million rows per sort chunk. Counts and term lengths affect actual
  RAM usage. Temporary disk is required.
- [writer](src/writer.rs), [dict](src/dict.rs) and [pack](src/pack.rs)
  write sequential pages and root pins. [format](src/format.rs) declares
  fixed byte arrays and explicit LE formats. The library forbids unsafe Rust.
- [store](src/store.rs) and [s3](src/s3.rs) implement the same exact-range
  interface. [reader](src/reader.rs) verifies stored pages before decoding,
  prefetches eligible sections up to 64 KiB in batches of at most 16
  physical ranges and 16 MiB. It caches up to 64 MiB of charged buffers
  per reader by default (override with `query --cache-mib` or
  `Reader::set_cache_mib`). This ceiling allocates memory on demand.
  The metrics distinguish `cache_limit_bytes` from `cache_bytes`,
  with a separate eight-entry parsed dictionary cache. For a legal
  dictionary page larger than the cache, the section view holds one
  transient decoded page until the scan moves on.
- [query](src/query.rs) implements spareval QueryableDataset. The reader
  admits up to 32,768 reads, 128 MiB transferred and 512 MiB of page
  materialization per budget interval. It checks elapsed time at reads
  against 180 seconds. Call Reader::replay between queries to reset
  counters while retaining verified cache entries. Result materialization
  is bounded at 65,536 rows and 16 MiB of serialized term content.
  Cross-section duplicate tracking stops above 250,000 unique matches
  per pattern. Limits abort the operation instead of truncating results.
- [inspect](src/inspect.rs) also accepts the original dictionary pins. For
  example, use `inspect schema-prefix-front-zstd.bin --pins schema-files.json`.
  Pass the same options to query, plus a query file. The old external
  descriptor omits row counts, so opening it also reads the SPO directories.

This project assumes authorized, immutable snapshots. Pin integrity depends
on trusting the writer and its catalog summaries. Restrict the pin, files
and bucket configuration outside the query language. The measured 256 MiB
guard belongs to the query benchmark. It does not limit an arbitrary
library caller or provide kernel isolation. Large joins, general-purpose
untrusted SPARQL, atomic remote publication, account policy and updates
require additional controls.

## Tests

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --no-default-features
```

The W3C fixtures are external. See [benchmark instructions](benches/README.md)
for the exact checkout and explicit test command.
