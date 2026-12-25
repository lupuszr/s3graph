# ![s3graph — Knowledge graphs on S3. SPARQL with time travel. Three versions of a graph, with HEAD pointing to v3.](assets/s3graph-hero.png)

[![CI](https://github.com/lupuszr/s3graph/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/lupuszr/s3graph/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/s3graph-db.svg?label=crates.io)](https://crates.io/crates/s3graph-db)

**s3graph** is a versioned RDF database for S3 and local disk. Run SPARQL
queries against your bucket, publish changes across graphs in one commit,
and rerun a query against an earlier version.

## Quick start

Install the CLI and start a local SPARQL server. No S3 credentials are needed.

```sh
cargo install s3graph-db --locked
s3graph serve work/graphs
```

Open the [dashboard](http://127.0.0.1:7878/) to explore graphs, run queries,
and monitor writes, CPU and memory. The server listens on loopback by
default and has no authentication or TLS. Keep it on loopback unless you
protect access separately.

For S3, [configure your bucket](#using-s3) and run
`s3graph serve graphs/live/ --bucket "$BUCKET"` with a dedicated prefix.

[HTTP API](#http-server) · [Version history](#see-how-an-answer-changes) · [Rust API](#rust-api) · [Benchmarks](#benchmarks)

### HTTP server

In another terminal, add a quantity to a part and read it back.

```sh
url=http://127.0.0.1:7878
curl -fsSi "$url/update" -H 'Content-Type: application/n-quads' \
  -H 'Idempotency-Key: part-42' \
  --data-binary '<urn:part:42> <urn:property:quantity> "12" <urn:factory> .'

curl -fsS "$url/query" -H 'Content-Type: application/sparql-query' \
  -H 'Accept: text/csv' \
  --data-binary 'SELECT ?qty WHERE { GRAPH <urn:factory> { <urn:part:42> <urn:property:quantity> ?qty } }'
```

Expect HTTP 204 with a version header, then a CSV column named `qty` with one
value, `12`. Use `/update` for SPARQL Update and `/query` for SELECT, ASK, CONSTRUCT and DESCRIBE.
[HTTP protocol](HTTP.md#send-a-request) · [Streaming uploads](HTTP.md#streaming-uploads) · [Cancellation](HTTP.md#streaming-and-cancellation)

### See how an answer changes

A query sees one consistent version even while other clients publish updates.
If a result disappears after an import, rerun the query against the previous
version and inspect the changes.

This example uses the files in the [repository](https://github.com/lupuszr/s3graph).
From the repository root, use the CLI you installed above.

```sh
demo=$(mktemp -d)

s3graph build "$demo/snapshot" \
  urn:factory=examples/domain.nt urn:factory=examples/range.nt
s3graph query "$demo/snapshot" examples/join.rq
```

Both files belong to `urn:factory`. One supplies the [domain](examples/domain.nt)
and the other the [range](examples/range.nt). The [query](examples/join.rq)
needs both files to answer.

```sparql
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?graph ?property ?range WHERE {
  GRAPH ?graph {
    ?property rdfs:domain <urn:Part> .
    ?property rdfs:range ?range .
  }
}
```

| graph | property | range |
| --- | --- | --- |
| `urn:factory` | `urn:property:quantity` | `http://www.w3.org/2001/XMLSchema#integer` |

The CLI streams JSON to stdout and reports storage I/O on stderr. Check the
exit status before accepting streamed output.

## Transactions

A **snapshot** is a read-only export. Import it once to create a **database**
with a version history. In the same shell, move the domain statement from
`urn:factory` to `urn:archive` in one [SPARQL Update](examples/transfer.ru).

```sh
s3graph tx "$demo/db" import --id seed "$demo/snapshot"
s3graph tx "$demo/db" update --id move-domain examples/transfer.ru
s3graph tx "$demo/db" query --version 1 examples/join.rq
s3graph tx "$demo/db" query examples/join.rq
s3graph tx "$demo/db" diff 1 2
```

Version 1 returns the row above. Version 2 returns no rows because the two
statements now live in different graphs. The diff shows one removal and one
addition. To read by timestamp, use `--at` with an RFC 3339 timestamp. To undo
a change, [restore a retained version](TRANSACTIONS.md#time-travel) as a new commit.

Give each write a unique ID. If you lose the acknowledgement, retry with
the same ID and identical contents. [Commit and recovery guarantees](TRANSACTIONS.md#visibility-and-conflicts)

To explore the updated database in the dashboard, stop the quick-start
server with Ctrl-C and run the following command in the shell where you
set `demo`.

```sh
s3graph serve "$demo/db"
```

## Using S3

Point a new server at a dedicated bucket prefix to query the data without
downloading the entire graph or rebuilding its indexes. The object store
must support consistent reads and conditional PUTs. Use an HTTPS endpoint
with path-style SigV4. Supply `AWS_ENDPOINT_URL_S3`, `AWS_DEFAULT_REGION`,
`AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` through the environment.
Set `AWS_CA_BUNDLE` for a private CA.

Set `BUCKET` to your bucket name. Stop the local server first, then use a fresh
prefix ending in `/`. This example imports the original snapshot at version 1.

```sh
s3graph tx graphs/factory/ --bucket "$BUCKET" import --id seed "$demo/snapshot"
s3graph serve graphs/factory/ --bucket "$BUCKET"
```

### S3 reads

Transactional readers create and delete pins to protect active versions from
garbage collection. For **read-only credentials**, upload the snapshot's
`.bin` files and `catalog.z` to a separate immutable prefix. Keep the trusted
`pin.json` locally. Set `SNAPSHOT_PREFIX` to that prefix, including its trailing slash.

```sh
s3graph query "$demo/snapshot" examples/join.rq --bucket "$BUCKET" --prefix "$SNAPSHOT_PREFIX"
```

Keep all graphs in one database within the same access boundary. A single
object can contain segments from several graphs. [S3 permissions and retention](TRANSACTIONS.md#cli)

## Rust API

Add the package to your application. The library and CLI both use the
name `s3graph`.

```toml
[dependencies]
anyhow = "1" # Used by the streaming example below
s3graph = { package = "s3graph-db", version = "0.1" }
```

### Streaming results

Reuse a `Database` handle to share storage connections and verified metadata.
Prepare a query against the latest version with `None`, or pass `Some(version)`
to read a retained snapshot. The last argument controls the union default graph.

```rust
use s3graph::tx::Database;
use std::io::Write;

fn export(db: &Database, sparql: &str, out: impl Write) -> anyhow::Result<()> {
    let query = db.prepare_query(None, sparql, false)?;
    query.execute_stream()?.write_json(out)
}
```

The stream borrows the pinned query. Sorting, joins and aggregation can still
require work before the first row. The crate includes the
[streaming parser](vendor/spargebra-zero-copy-stream/STREAMING.md) and
[query planner extensions](vendor/spareval-planner/PLANNER.md).

[Rust transactions](TRANSACTIONS.md#rust-api) · [Selective snapshots](TRANSACTIONS.md#selective-snapshots-and-shared-metadata)

## Build from source

From the repository root, build and start the server with Cargo. The examples
were tested on Rust 1.93.

```sh
cargo run --release --locked -- serve work/graphs
```

To use the local build in the [version history example](#see-how-an-answer-changes),
run `export PATH="$PWD/target/release:$PATH"` in the example shell.

## How it works

- **Write.** Each segment belongs to one graph. Local term IDs encode three
  sorted indexes (SPO, POS and OSP). Independent Zstd frames let the reader
  decode part of a dictionary page. [Binary format](FORMAT.md)
- **Publish.** Writers prepare immutable objects and update a persistent B+ tree.
  One conditional replacement of `HEAD` publishes the new roots on S3.
  The server can publish up to eight ready updates together, preserving a
  version and receipt for each successful write. [Group commit](HTTP.md#group-commit)
- **Read.** Graph and predicate summaries narrow the search before I/O.
  The reader merges nearby ranges and checks page bounds and digests.
  [Hypergraph](HYPERGRAPH.md) plans eligible SELECT joins. Other queries
  use the [adaptive planner](ADAPTIVE.md) or the general SPARQL evaluator.

### Compact a local snapshot

Pack the two segments into one object without rewriting the RDF indexes.

```sh
s3graph compact "$demo/snapshot" "$demo/packed"
s3graph inspect "$demo/packed" --segment 1
```

For a versioned database, use [incremental maintenance](TRANSACTIONS.md#incremental-maintenance)
and [retention and garbage collection](TRANSACTIONS.md#compaction-and-gc).

## Benchmarks

Eight concurrent 50.58 MB inserts used **312 MiB peak RSS including RustFS**
and took **2.38 s** to the last acknowledgement. Streaming cut combined
peak RSS by 64% versus buffered uploads, at the cost of 33% more CPU time.
One large insert took 11% longer. These are two-run means on a single Mac
with a local HTTPS object store. Network latency and data layout matter.

[All 50 HTTP workloads and the parallel test](evidence/http-stream/README.md) · [Oxigraph and Blazegraph](evidence/http-full/README.md) · [Reproduce the benchmarks](benches/full/README.md)

### One predicate across 544 named graphs

A lookup of `https://schema.org/name` across 2,523,009 quads returned
1,645 rows. See how [predicate routing](PREDICATES.md), [dictionary frames](FRAMES.md)
and [packing graphs together](DKG_PACK.md) affect GET counts and transferred bytes.

## Limits

- **Graphs.** An unscoped pattern reads the default graph. `GRAPH ?g` visits
  named graphs. Use `--union` to read their union with the default graph.
  Remote `SERVICE`, `LOAD` and blank graph names are unsupported.
- **Writes.** Each operation accepts up to 250,000 candidate changes before
  deduplication. Serialized terms must be shorter than 65,535 bytes.
  Large direct N-Quads and `INSERT DATA` requests can use temporary disk.
  General updates still need the full body. [Transaction limits](TRANSACTIONS.md#limits)
- **Reads.** Results have no default row or byte ceiling. The dashboard preview
  has a separate 64 MiB limit. A reader budget interval allows 32,768 reads,
  128 MiB transferred and 512 MiB decoded. The server defaults to a 30-second
  query deadline. [Memory controls](HTTP.md#reducing-read-memory)

## Next tasks

Reduce the GETs needed to open and query the latest version. Extend the
[concurrency tests](benches/CONCURRENCY.md) with 16 readers and four writers,
compaction, garbage collection and recovery after interrupted commits.

[Storage experiments](RESULTS.md) · [Join benchmarks](LUBM10.md) · [Tests and W3C fixtures](benches/README.md#optional-original-files-and-w3c-tests)

## License

s3graph is available under the [MIT license](LICENSE). The bundled Oxigraph
sources retain their original license notices in [vendor](https://github.com/lupuszr/s3graph/tree/main/vendor).
