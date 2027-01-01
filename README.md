# ![s3graph — Knowledge graphs on S3. SPARQL with time travel. Three versions of a graph, with HEAD pointing to v3.](assets/s3graph-hero.png)

[![CI](https://github.com/lupuszr/s3graph/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/lupuszr/s3graph/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/s3graph-db.svg?label=crates.io)](https://crates.io/crates/s3graph-db)
[![docs.rs](https://docs.rs/s3graph-db/badge.svg)](https://docs.rs/s3graph-db/latest/s3graph/)
[![MIT license](https://img.shields.io/badge/license-MIT-5de7bd)](LICENSE)

**s3graph is a versioned RDF database for S3 and local disk.** Run SPARQL
directly against object storage, update several graphs in one transaction,
and revisit any retained version.

**Projections** use your ontology to turn RDF statements into text for
**vector embeddings**. Search by meaning and join the matches with other
facts in the same SPARQL query.

[Getting started](#getting-started) · [HTTP](#http-server) · [S3](#using-s3) · [Rust API](#rust-api) · [Vector search](#vector-search) · [Architecture](#architecture) · [Benchmarks](#benchmarks)

<a name="quick-start"></a>

## Getting started

Install the CLI with Cargo, then choose **one** storage backend.

```sh
cargo install s3graph-db --locked
```

**S3** — [Configure your endpoint and credentials](#using-s3), then replace
`my-bucket` with an existing bucket. The database lives under `s3://my-bucket/graphs/`.

```sh
s3graph serve graphs/ --bucket my-bucket
```

**Local disk** — The server creates `demo-db/` in the current directory
and stores the database there. No S3 credentials are needed.

```sh
s3graph serve ./demo-db
```

Both options expose the same HTTP API. Leave the server running and
open a second terminal to try the examples with `curl`.

> The [dashboard](http://127.0.0.1:7878/) and API share the same port.
> Keep the default loopback address unless you provide authentication and TLS.

### Write

Write one fact about Alice. In RDF, a single fact is a **triple**.

```sh
url=http://127.0.0.1:7878
curl -fsSi "$url/update" --data-urlencode 'update=INSERT DATA {
  <https://example.org/alice> <https://schema.org/name> "Alice" .
}'
```

A successful write returns `204 No Content`.

### Read

Run `SELECT` to see the triple.

```sh
curl -fsSG "$url/query" -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT ?s ?p ?o WHERE { ?s ?p ?o }'
```

| Subject (`?s`) | Predicate (`?p`) | Object (`?o`) |
| --- | --- | --- |
| https://example.org/alice | https://schema.org/name | Alice |

Read the row from left to right. The subject identifies Alice, the
predicate says we're recording a name, and the object is the name itself.

### Update

Change Alice's name to “Alice Smith”. The variable `?old` matches her
current name so the update can replace it in one request.

```sh
curl -fsSi "$url/update" --data-urlencode 'update=
  DELETE { <https://example.org/alice> <https://schema.org/name> ?old }
  INSERT { <https://example.org/alice> <https://schema.org/name> "Alice Smith" }
  WHERE  { <https://example.org/alice> <https://schema.org/name> ?old }'
```

Run the [read command](#read) again. The same row now shows `Alice Smith`.

### Delete

Remove the updated triple.

```sh
curl -fsSi "$url/update" --data-urlencode 'update=DELETE DATA {
  <https://example.org/alice> <https://schema.org/name> "Alice Smith" .
}'
```

Run the read command once more. Only the CSV header remains.

[Named graphs](#named-graphs) · [Time travel](#time-travel) · [Vector search](#vector-search) · [Load your own RDF](#load-an-n-quads-file)

## Named graphs

So far, every triple has gone into the **default graph**. A named graph
lets you keep related facts together and choose which ones to query.

Put skills in one graph and employers in another. `PREFIX` gives long
identifiers a short form. For example, `ex:Mira` means `https://example.org/Mira`.

```sh
curl -fsSi "$url/update" --data-urlencode 'update=
  PREFIX ex: <https://example.org/>
  PREFIX schema: <https://schema.org/>
  INSERT DATA {
    GRAPH ex:people {
      ex:Mira schema:knowsAbout "solar panels and wind turbines" .
      ex:Alex schema:knowsAbout "database indexing" .
      ex:Sam  schema:knowsAbout "heart surgery" .
    }
    GRAPH ex:jobs {
      ex:Mira schema:worksFor ex:Acme .
      ex:Alex schema:worksFor ex:Acme .
      ex:Sam  schema:worksFor ex:CityHospital .
    }
  }'
```

### Join two graphs

Who works for Acme, and what do they know about? Paste this into the
[SPARQL editor](http://127.0.0.1:7878/#editor) and click **Run query**.
Using `?person` in both patterns joins the two graphs.

```sparql
PREFIX ex: <https://example.org/>
PREFIX schema: <https://schema.org/>

SELECT ?person ?topic WHERE {
  GRAPH ex:jobs   { ?person schema:worksFor ex:Acme }
  GRAPH ex:people { ?person schema:knowsAbout ?topic }
}
ORDER BY ?person
```

| person | topic |
| --- | --- |
| https://example.org/Alex | database indexing |
| https://example.org/Mira | solar panels and wind turbines |

## Time travel

### Revisit one graph

Start the [source build](#build-from-source) with `--graph-history` before
your first write. Choose one backend.

```sh
s3graph serve graphs/ --bucket my-bucket --graph-history
# Or use local disk
s3graph serve ./demo-db --graph-history
```

Run [Write](#write), [Update](#update) and [Delete](#delete). Each response
includes an `X-S3Graph-Revision` header. In the dashboard, choose **Graph
revision**, leave the graph IRI blank for the default graph and pick the
first write. Run the [read query](#read) to see Alice again.

To do the same with curl, copy the first write's revision ID.

```sh
curl -fsS "$url/api/revisions?graph="
revision='paste-the-revision-id-here'
curl -fsSG "$url/query" -H 'Accept: text/csv' \
  --data-urlencode 'graph=' --data-urlencode "revision=$revision" \
  --data-urlencode 'query=SELECT ?name WHERE {
    <https://example.org/alice> <https://schema.org/name> ?name
  }'
```

For a named graph, supply its full IRI in `graph` and use `GRAPH` in the
query. Only that graph is visible. [Restore just that graph](HTTP.md#graph-revisions)
without rolling back changes to other graphs.

### Revisit the whole database

[Save a numbered snapshot](#time-travel-over-http) to repeat joins across
graphs, pin an ontology or compare the whole database. Choose **Version**
in the dashboard and enter the snapshot number. **Compare with latest**
shows what changed across all graphs.

## Vector search

Find people by topic even when the search terms differ from the words
in the graph. This example uses the [people graph](#named-graphs) above
and a small file of precomputed embeddings.

Run the CLI commands from the directory where you started the server.
For S3, replace `./demo-db` with `graphs/ --bucket my-bucket` and use
the same bucket and credentials in both terminals.

### Vector embeddings

Give `schema:knowsAbout` a human-readable label in a separate vocabulary
graph. Save its version number so the projection always uses that wording.

```sh
curl -fsSi "$url/update" --data-urlencode 'update=
  PREFIX ex: <https://example.org/>
  PREFIX schema: <https://schema.org/>
  PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
  INSERT DATA {
    GRAPH ex:vocabulary { schema:knowsAbout rdfs:label "specializes in" }
  }'
vocabulary=$(curl -fsS -X POST "$url/api/snapshot")
```

Preview the text s3graph prepares for each statement in the people graph.

```sh
s3graph tx ./demo-db projection contexts \
  --graph https://example.org/people \
  --ontology https://example.org/vocabulary --ontology-version "$vocabulary"
```

Mira's statement now reads like a sentence.

> Mira specializes in solar panels and wind turbines.

An embedding model maps each distinct sentence to a vector. The same
model embeds the search text so s3graph can compare the two vectors.

### Create a projection

A **projection** is a named index that links the vectors back to their
RDF statements. We'll call this one `urn:expertise`.

Save the raw [expertise.json](examples/projection/expertise.json) file
in your current directory. It contains 512-dimensional embeddings for the three
sentences and three search phrases, generated with Apple's English
sentence model (revision 1). You can use the file on any platform.

```sh
s3graph tx ./demo-db --vectors expertise.json projection create urn:expertise \
  --graph https://example.org/people \
  --ontology https://example.org/vocabulary --ontology-version "$vocabulary" \
  --model apple.nl.sentence.en.r1 --id build-expertise
```

<details>
<summary>Generate embeddings locally and search with your own words</summary>

On macOS with the English sentence model installed, save
[model.swift](examples/projection/model.swift) in the same directory.
Compile the local provider and create a separate projection using the live model.

```sh
swiftc -O model.swift -o ./embed
s3graph tx ./demo-db --embedder ./embed projection create urn:live \
  --graph https://example.org/people \
  --ontology https://example.org/vocabulary --ontology-version "$vocabulary" \
  --model apple.nl.sentence.en.r1 --id build-live

s3graph tx ./demo-db --embedder ./embed projection search urn:live \
  'Who can help with a slow database?' --top-k 1
```

For other models, implement the [local provider interface](TRIPLE_PROJECTIONS.md#rust-and-local-models).
Use the same model and preprocessing for indexing and search.

</details>

### Search

Search for `renewable energy`. Neither word appears in the graph, but
Mira's work on solar panels and wind turbines ranks first by cosine similarity.

```sh
s3graph tx ./demo-db --vectors expertise.json projection search urn:expertise \
  'renewable energy' --top-k 1
```

Try any of the three phrases in the sample file. Each row shows the top hit.

| Search phrase | Person | `schema:knowsAbout` |
| --- | --- | --- |
| `renewable energy` | Mira | solar panels and wind turbines |
| `database performance` | Alex | database indexing |
| `cardiovascular medicine` | Sam | heart surgery |

To search from the dashboard, stop the first server with Ctrl+C and
restart it with the same vector file.

```sh
s3graph serve ./demo-db --vectors expertise.json
```

Run this in the [SPARQL editor](http://127.0.0.1:7878/#editor) with
**Latest** selected. The local `vec:search` service binds the original
subject, object and similarity score.

```sparql
PREFIX vec: <urn:s3graph:vector:>
SELECT ?person ?topic ?score WHERE {
  SERVICE vec:search {
    ?hit vec:projection <urn:expertise> ;
         vec:query "renewable energy" ;
         vec:topK 1 ;
         vec:subject ?person ;
         vec:object ?topic ;
         vec:score ?score .
  }
}
```

The sample file supports only the exact texts above. For arbitrary queries
or changed facts, [connect an embedding model](#use-your-own-graph-or-model).

## Combine vector search with graph patterns

**Find a trip to work.** Pera and Mira both work for Acme. Pera went to
the bakery on Monday and to the office on Tuesday. Which trip best matches
“Pera went to work”?

Here is part of the [travel graph](examples/projection/commute.ru).

```turtle
@prefix ex:     <https://example.org/> .
@prefix schema: <https://schema.org/> .
@prefix xsd:    <http://www.w3.org/2001/XMLSchema#> .

ex:pera a schema:Person ; schema:worksFor ex:acme .
ex:acme a schema:Organization ; schema:location ex:acmeOffice .

ex:peraTuesday a ex:Trip ;
    ex:traveller ex:pera ;
    ex:destination ex:acmeOffice ;
    ex:date "2026-06-02"^^xsd:date .
```

### Create a projection and search it

Run these commands from the [repository](https://github.com/lupuszr/s3graph)
root to access the example files. This example uses
Swift and Apple's English sentence embedding (revision 1) on macOS. For other
platforms, see [precomputed vectors and local models](#use-your-own-graph-or-model).

```sh
bin=s3graph
demo=$(mktemp -d)
db="$demo/graphs"
"$bin" tx "$db" update --id seed examples/projection/commute.ru

swiftc -O examples/projection/model.swift -o "$demo/embed"
"$bin" tx "$db" --embedder "$demo/embed" projection create urn:trips \
  --graph urn:travel --ontology urn:travel-schema --ontology-version 1 \
  --model apple.nl.sentence.en.r1 --id build

"$bin" tx "$db" --embedder "$demo/embed" projection search urn:trips \
  'Pera went to work' --top-k 10
```

`urn:trips` is the **projection name**. It indexes `urn:travel` using the
ontology in `urn:travel-schema` at version 1. The ontology connects each
trip to its traveller's employer through `ex:traveller` and `schema:worksFor`.
For `ex:peraTuesday ex:destination ex:acmeOffice`, s3graph embeds this text.

> Pera went to Acme HQ. Pera works for Acme.

### Combine vector hits with SPARQL

The bakery visit ranks second in the raw vector search. The [SPARQL query](examples/projection/commute.rq)
checks that the destination is a location of the traveller's employer.
That removes the bakery visit and keeps both office trips.

```sh
"$bin" tx "$db" --embedder "$demo/embed" query examples/projection/commute.rq
"$bin" serve "$db" --embedder "$demo/embed" --bind 127.0.0.1:7879
```

Open the [dashboard](http://127.0.0.1:7879/), paste the same query into
the SPARQL editor and click **Run query**.

```sparql
PREFIX ex:     <https://example.org/>
PREFIX schema: <https://schema.org/>
PREFIX rdfs:   <http://www.w3.org/2000/01/rdf-schema#>
PREFIX vec:    <urn:s3graph:vector:>

SELECT ?name ?date ?office ?score WHERE {
  SERVICE vec:search {
    ?hit vec:projection <urn:trips> ;
         vec:query "Pera went to work" ;
         vec:topK 10 ;
         vec:subject ?trip ;
         vec:predicate ?property ;
         vec:object ?place ;
         vec:graph ?g ;
         vec:score ?score .
  }
  FILTER(?property = ex:destination)
  GRAPH ?g {
    ?trip ex:traveller ?person ; ex:date ?date .
    ?person rdfs:label ?name ; schema:worksFor ?employer .
    ?employer schema:location ?place .
    ?place rdfs:label ?office .
  }
}
ORDER BY DESC(?score) ?name
```

The example model returns these rows, ordered by cosine similarity.

| Traveller | Date | Office | Score |
| --- | --- | --- | ---: |
| Pera | 2026-06-02 | Acme HQ | 0.5973 |
| Mira | 2026-06-02 | Acme HQ | 0.4812 |

Change only `vec:query` to `"Mira went to work"` and Mira ranks first.
The graph checks stay the same. They verify the destination. The purpose of
the trip remains unknown.

Here SPARQL filters the ten closest triples **after** ranking. To restrict
the candidates **before** selecting the top ten, put
[`FILTER EXISTS` inside the service](TRIPLE_PROJECTIONS.md#rank-within-an-rdf-set).

### Use your own graph or model

Choose a named source graph, an ontology graph and a retained version
containing that ontology. Preview the text for each triple without running
a model by substituting your graph IRIs and version in this command.

```sh
"$bin" tx "$db" projection contexts --graph urn:travel \
  --ontology urn:travel-schema --ontology-version 1
```

- **New questions.** Pass a [trusted local executable](TRIPLE_PROJECTIONS.md#rust-and-local-models)
  to `--embedder`. Use the model ID it reports for `--model` during creation.
- **Precomputed vectors.** Skip the Swift step and replace `--embedder "$demo/embed"`
  with `--vectors vectors.json` in the commands above. The [JSON file](TRIPLE_PROJECTIONS.md#rust-and-local-models)
  must include each distinct `text` from the preview and every exact query
  string. Set `--model` to the file's model ID.
- **Updates.** Create or refresh projections through the CLI or Rust API.
  Repeat `projection create` with a fresh `--id` to persist changes. Vector
  hits and SPARQL joins read the [same snapshot](TRIPLE_PROJECTIONS.md#visibility-and-recovery).
  The first search loads the projection into memory. Ordinary SPARQL queries
  skip the vector index.

### Where to go next

| I want to… | Start here |
| --- | --- |
| Load my own RDF | [Stream an N-Quads file](#load-an-n-quads-file) or [build a snapshot from N-Triples](#see-how-an-answer-changes) |
| Connect an application | Use the [SPARQL endpoint](#http-server) or [embed s3graph in Rust](#rust-api) |
| Store graphs in a bucket | [Configure S3](#using-s3) and [save a version](#time-travel-over-http) |
| Filter vector hits by graph relationships | [Combine vector search with SPARQL](#combine-vector-hits-with-sparql) |
| Rank multi-hop evidence for a question | [Try experimental QSRAG with a local encoder](QSRAG.md) |
| Undo a change | [Compare and restore a retained version](#transactions) |

## HTTP server

For writes you may need to retry, send an `Idempotency-Key` header.
Reuse that key with the same request body and route after a lost response.
Use a fresh key for each new operation. [Retry behavior](HTTP.md#publication-and-retry)

| Endpoint | Use |
| --- | --- |
| `/sparql` | Connect a SPARQL client for queries and updates |
| `/query` | Stream results from `SELECT`, `ASK`, `CONSTRUCT` or `DESCRIBE` |
| `/update` | Post SPARQL Update, N-Quads or an [atomic batch](HTTP.md#atomic-workflow-saves) |
| `/api/revisions` · `/api/restore-graph` | [List revisions and restore one graph](HTTP.md#graph-revisions) |
| `/api/snapshot` | Save a numbered version of the current database |
| `/api/diff` · `/api/restore` | [Review changes and restore a version](HTTP.md#compare-and-restore) |
| `/metrics` · `/health` | Collect Prometheus metrics or check server liveness |

[HTTP reference](HTTP.md#send-a-request) · [Streaming uploads](HTTP.md#streaming-uploads) · [Cancellation](HTTP.md#streaming-and-cancellation) · [Build from source](#build-from-source)

### Load an N-Quads file

With the server running, upload `data.nq` as one transaction. A malformed
line rejects the whole upload. Use a new key for each different file.

```sh
url=http://127.0.0.1:7878
curl -fsSi -X POST "$url/update" -T data.nq \
  -H 'Content-Type: application/n-quads' \
  -H 'Idempotency-Key: import-001'
```

In the dashboard, select a row under **Changes by graph** to load a query
for that graph. If a line has no graph name, its triple goes into the
**default graph**. Query it with `SELECT * WHERE { ?s ?p ?o } LIMIT 25`.
`GRAPH ?g` visits named graphs only. See [upload limits](#limits).

### Time travel over HTTP

On either backend, use a numbered snapshot to revisit all graphs together.
With `--graph-history`, automatic history is scoped to graphs. Without it,
local HTTP writes create numbered snapshots and S3 writes return receipts.
The example reads the default graph from an explicit snapshot.

```sh
version=$(curl -fsS -X POST "$url/api/snapshot")
curl -fsSG "$url/query?version=$version" \
  -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 25'
```

Use `at=2026-12-24T12:00:00Z` instead of `version` to select the last
retained snapshot at or before that time. On S3, changes between numbered
snapshots cannot be selected individually by timestamp.

[Restore](HTTP.md#compare-and-restore) creates a new version of the
**entire database**. If another write changes the database after your
comparison, the server rejects the restore so you can review the new diff.

## Architecture

Every query reads one immutable set of graph versions. If a writer
changes a graph during a query, the query keeps its original segments.
Unchanged graphs can share their catalog pages across versions.

### How a query reaches S3

1. **Choose the data.** The reader resolves a graph cut and reads each relevant [persistent B+ tree](TRANSACTIONS.md#persistent-catalog-pack).
   Graph and predicate summaries let it skip unrelated parts of the catalog
   for [selective queries](TRANSACTIONS.md#selective-snapshots-and-shared-metadata).
   For a bound subject or object, a [paged interleaved Bloom filter](FORMAT.md#paged-interleaved-bloom-filters)
   can rule out sections before the first RDF read.
2. **Plan the joins.** [Hypergraph](HYPERGRAPH.md) chooses a join order for
   eligible `SELECT` patterns. Other queries use the [adaptive planner](ADAPTIVE.md)
   or the general SPARQL evaluator.
3. **Fetch the ranges.** Each segment belongs to one graph. Several segments
   can share an object. The reader chooses a [sorted index](FORMAT.md#triple-pages)
   (SPO, POS or OSP), combines nearby byte ranges and verifies bounds and digests.
   Concurrent queries can [share immutable buffers](HTTP.md#sharing-immutable-reads).
4. **Resolve RDF terms.** A segment contains one or more sections, each
   with its own dictionary. The reader decodes [individual Zstd frames](FORMAT.md#independent-dictionary-frames)
   as needed and compares RDF terms across dictionaries.

### Read strategies

New readers use partition-aware Bloom filter probes, indexed aggregates,
cost-based join planning and physical I/O estimates by default. Each strategy
applies only to eligible queries. For example, a join can switch from repeated
lookups to a single index scan when the bound keys would require more reads.
Existing snapshots keep their current index layout.

`query`, `tx … query` and `serve` accept the same `--optimize` option.
Omit it for the default. An explicit list selects only those strategies.
`io-joins` includes `joins`. Both join strategies require the default
`lateral` build feature.

```sh
s3graph query ./indexed ./question.rq
s3graph query ./indexed ./question.rq --optimize none
s3graph query ./indexed ./question.rq --optimize partitions,aggregates
```

In Rust, use `ReadOptimizations::NONE` as the base for a custom subset.
[Configuration and RustFS measurements](benches/native/READ_DEFAULTS.md)

### How a commit becomes visible

A single-graph INSERT DATA can publish one immutable object. A simple
delete masks the occurrences it saw, so a later insert survives. More
complex writes append graph versions. A cross-graph update publishes
its changes together through a conditional change to an 80-byte gate.
[Group commit](HTTP.md#group-commit) lets independent requests share
the queue. Use [a batch](HTTP.md#atomic-workflow-saves) for atomicity.

[Binary format](FORMAT.md) · [Isolation and recovery](TRANSACTIONS.md#visibility-and-conflicts) · [Retention and garbage collection](TRANSACTIONS.md#compaction-and-gc)

## Transactions

Use the CLI to query any **retained version**. Choose
`--version N` for an exact bookmark or `--at` with an RFC 3339 timestamp for
the last bookmark at or before that instant. Omit both for the latest version.

### See how an answer changes

A standalone **snapshot** is a read-only export. Import it into a **database**
to track changes over time. Run the following commands from the
[repository](https://github.com/lupuszr/s3graph) root in one shell.

```sh
demo=$(mktemp -d)
s3graph build "$demo/snapshot" \
  urn:factory=examples/domain.nt urn:factory=examples/range.nt
s3graph tx "$demo/db" import --id seed "$demo/snapshot"
```

The two files describe the [domain](examples/domain.nt) and [range](examples/range.nt)
of the same property. [This query](examples/join.rq) requires both statements
to appear in the same graph.

```sparql
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?graph ?property ?range WHERE {
  GRAPH ?graph {
    ?property rdfs:domain <urn:Part> .
    ?property rdfs:range ?range .
  }
}
```

[Move the domain](examples/transfer.ru) to `urn:archive` in one transaction.
Compare the original answer with the latest one, then restore version 1.

```sh
s3graph tx "$demo/db" update --id move-domain examples/transfer.ru
s3graph tx "$demo/db" query --version 1 examples/join.rq
s3graph tx "$demo/db" query examples/join.rq
s3graph tx "$demo/db" diff 1 2

s3graph tx "$demo/db" restore --id restore-1 1
s3graph tx "$demo/db" diff 1 3
s3graph tx "$demo/db" query examples/join.rq
```

| Version | What changed | Query result |
| --- | --- | --- |
| **1** · Import | Both statements belong to `urn:factory` | One row with `urn:property:quantity` and `xsd:integer` |
| **2** · Move | Only the range remains in `urn:factory` | No rows |
| **3** · Restore | Both statements are back in `urn:factory` | The original row |

The first diff shows one removal and one addition. The second is empty.
[Restore](TRANSACTIONS.md#time-travel) creates a new commit, so you can
still inspect version 2 until garbage collection retires it.

<details>
<summary>Read by timestamp, inspect a snapshot or open the dashboard</summary>

Use `jq` to get the timestamp of the first commit.

```sh
stamp=$(s3graph tx "$demo/db" status --version 1 | jq -r .timestamp)
s3graph tx "$demo/db" query --at "$stamp" examples/join.rq
```

The CLI streams JSON to stdout and storage counters to stderr. Check the
exit status before accepting a streamed response.

### Compact a local snapshot

Pack the two original segments into one object without rewriting their RDF indexes.

```sh
s3graph query "$demo/snapshot" examples/join.rq
s3graph compact "$demo/snapshot" "$demo/packed"
s3graph inspect "$demo/packed" --segment 1
```

For versioned data, see [incremental maintenance](TRANSACTIONS.md#compaction-and-gc).
Stop the quick-start server before running `s3graph serve "$demo/db"` on the same port.

</details>

## Using S3

Use an existing bucket with consistent GET and LIST operations and
[conditional PUTs](TRANSACTIONS.md#s3-conditional-writes). Give each
database a dedicated prefix ending in `/`. Graphs in one database can
share objects, so keep them under the same access policy.

<a name="s3-reads"></a>

### Start the server on S3

Supply `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` through the environment.
Replace the endpoint, region and bucket below with your provider's values.
The client uses HTTPS and path-style SigV4. Set `AWS_CA_BUNDLE` for a private CA.
If a server is already using port 7878, stop it with Ctrl+C first.

```sh
export AWS_ENDPOINT_URL_S3=https://s3.example.org
export AWS_DEFAULT_REGION=us-east-1
export BUCKET=my-bucket
s3graph serve graphs/ --bucket "$BUCKET"
```

This opens `s3://my-bucket/graphs/`. Switching from local disk leaves the
original data in `./demo-db`. Try the [write](#write) and [read](#read)
requests against the S3 server. Before updating the graph, [save a snapshot](#time-travel-over-http)
and use its version number for historical reads.

By default, s3graph sends the ETag from GET verbatim in `If-Match`.
For a gateway that requires bare ETags, set `S3GRAPH_S3_IF_MATCH=unquoted`
in the writer's environment before starting it. Use this only with atomic
conditional PUTs. [Hetzner](https://docs.hetzner.com/storage/object-storage/supported-actions/)
does not support them on versioned buckets. See [S3 conditional writes](TRANSACTIONS.md#s3-conditional-writes)
for the compatibility limits and conflict handling.

Historical reads create temporary pins to protect retained versions.
Keep the database prefix out of bucket expiry rules. For automatic
[snapshot retention](TRANSACTIONS.md#expire-numbered-snapshots-online),
set `--gc-keep` on one server. [Physical cleanup](TRANSACTIONS.md#reclaim-physical-storage-offline)
requires stopping all clients.

<details>
<summary>Import a local snapshot into a new S3 database</summary>

After building the [example snapshot](#see-how-an-answer-changes), use
a fresh prefix and run the import once before starting the server.

```sh
s3graph tx factory/ --bucket "$BUCKET" import --id seed "$demo/snapshot"
s3graph serve factory/ --bucket "$BUCKET" --bind 127.0.0.1:7880
```

</details>

<details>
<summary>Query a standalone snapshot with read-only credentials</summary>

New builds with at least eight nonempty inputs include `ibf.bin`. To index an
older local snapshot, create a new directory on the same filesystem. This
shares the immutable RDF files through hard links, so keep both copies
read-only.

```sh
s3graph reindex-ibf "$demo/snapshot" "$demo/indexed"
```

Upload the indexed snapshot's `.bin` files (including `ibf.bin`) and
`catalog.z` to a new immutable prefix. Keep the matching `pin.json` locally.
Set `SNAPSHOT_PREFIX` to the remote prefix including its trailing slash.
The reader fetches individual [IBF pages](benches/native/PERSISTENT_IBF.md)
on demand and caches them alongside RDF pages.

```sh
s3graph query "$demo/indexed" examples/join.rq \
  --bucket "$BUCKET" --prefix "$SNAPSHOT_PREFIX"
```

</details>

## Rust API

The package is `s3graph-db`. Import it as `s3graph` in your application.

```toml
[dependencies]
anyhow = "1"
s3graph = { package = "s3graph-db", version = "0.4" }
```

### Streaming results

Write a named graph, then stream a query against the exact version returned
by the commit. Later writes can proceed while the stream is open.

```rust
use s3graph::tx::GraphDatabase;

fn main() -> anyhow::Result<()> {
    let db = GraphDatabase::local("work/rust-example")?;
    let commit = db.update(
        "part-42",
        r#"INSERT DATA { GRAPH <urn:factory> {
            <urn:part:42> <urn:property:quantity> "12"
        } }"#,
    )?;
    let query = db.query(
        Some(commit.version), None,
        "SELECT ?qty WHERE {
            GRAPH <urn:factory> { <urn:part:42> <urn:property:quantity> ?qty }
        }",
        false,
    )?;
    query.execute_stream()?.write_json(std::io::stdout().lock())
}
```

Pass `None` for the latest version. The final `false` keeps the default
graph separate. Reuse the `GraphDatabase` handle to share verified metadata and
storage connections. Joins, sorting and aggregation can require work before
the first row arrives.

[API reference](https://docs.rs/s3graph-db/latest/s3graph/) · [Rust transactions](TRANSACTIONS.md#rust-api) · [Streaming parser](vendor/spargebra-zero-copy-stream/STREAMING.md) · [Planner extensions](vendor/spareval-planner/PLANNER.md)

## Benchmarks

[Continuous engine benchmarks](benches/native/SUITE.md) cover 60 workloads
across reads, writes, concurrent servers, transactions and maintenance.
[GitHub Actions](.github/workflows/engine.yml) compares release builds on each
PR and schedules larger RustFS, MinIO and LUBM runs.

### Concurrent writes on S3

Four server processes handled 16 clients writing to different subjects
in one graph. Independent inserts needed one PUT each. Sequential
updates that read before writing spent more time discovering changes.

| 256 requests | Previous engine | Graph transactions | PUTs before → after |
| --- | ---: | ---: | ---: |
| Parallel inserts | 26.03 s | **0.91 s** | 2,334 → 256 |
| Parallel deletes | 29.73 s | **6.69 s** | 1,422 → 256 |
| Sequential mixed updates | **25.31 s** | 46.58 s | 630 → 546 |

Medians of three trials on local HTTPS MinIO with 25 ms added per storage
request. Times include write acknowledgements. The graph engine records
S3 snapshots separately, outside these timings. See the [full comparison](evidence/graph-mvcc/README.md)
for the tested commits, readback times, memory and correctness checks.

<details>
<summary>Earlier engine measurements · streaming uploads and object layout</summary>

### HTTP uploads on RustFS

Eight clients each sent a 50.58 MB `INSERT DATA` request to a different
graph. Streaming reduced combined peak RSS by **64%** and finished the batch
**13% sooner**, using **33% more CPU time**. A single upload of the same
size took 11% longer.

| Eight concurrent writes | Buffered | Streaming |
| --- | ---: | ---: |
| Peak RSS, s3graph | 752.6 MiB | **192.0 MiB** |
| Peak RSS, s3graph + RustFS | 875.1 MiB | **311.7 MiB** |
| Time to last response | 2.73 s | **2.38 s** |
| CPU time, s3graph + RustFS | **3.19 s** | 4.26 s |
| Retained object payload | **16.23 MB** | 19.15 MB |

These are two-run means on a 16 GiB Apple M3 with local HTTPS RustFS.
Combined RSS measures the simultaneous peak across both processes.
The test checked all 80,400 triples in each graph after the timed writes.

[50 HTTP workloads and parallel uploads](evidence/http-stream/README.md) · [Raw metrics](evidence/http-stream/summary.json) · [Reproduce](benches/full/README.md#http-upload-memory)

### One predicate across 544 named graphs

How much does the object layout matter? A `GRAPH ?g` query for
`https://schema.org/name` over 2,523,009 quads returned the same **1,645 rows**
in every layout.

| Local MinIO layout | RDF objects | Total GETs | Open + first query |
| --- | ---: | ---: | ---: |
| One object per graph | 544 | 356 | 65.8 ms |
| 64 KiB packing target | 259 | 185 | **55.6 ms** |
| 8 MiB packing target | 4 | **164** | 88.6 ms |

The 64 KiB layout was fastest here. The 8 MiB layout made fewer requests.
These are medians of three runs with a fresh reader and an existing
connection pool. GETs include both metadata and RDF. Repeating the query
on the same reader required zero GETs in all three layouts.

[Packing and range requests](DKG_PACK.md#packing-and-range-requests) · [Predicate routing](PREDICATES.md) · [Dictionary frames](FRAMES.md) · [Join benchmarks](HYPERGRAPH.md)

</details>

## Limits

- **Graphs.** An unscoped pattern reads the default graph. `GRAPH ?g` visits
  named graphs. Use `--union` to read their union with the default graph.
  Remote `SERVICE`, `LOAD` and blank graph names are unsupported.
- **Writes.** Each operation accepts up to 250,000 candidate changes before
  deduplication. Serialized terms must be shorter than 65,535 bytes.
  Large direct N-Quads and `INSERT DATA` requests can use temporary disk.
  General updates still need the full body. [Streaming uploads](HTTP.md#streaming-uploads)
- **S3 inserts.** An independent insert can publish one encoded object up
  to 1 GiB. `S3GRAPH_MAX_CHUNK_BYTES` sets the [encoded payload buffer](TRANSACTIONS.md#independent-insert-data-receipts)
  (32 MiB by default). The process also uses memory for indexes and parsing.
- **Reads.** Results have no default row or byte ceiling. The dashboard preview
  has a separate 64 MiB limit. A reader budget interval allows 32,768 reads,
  128 MiB transferred and 512 MiB decoded. The server defaults to a 30-second
  query deadline. [Memory controls](HTTP.md#reducing-read-memory)

## Build from source

From the repository root, build and start the server with Cargo. The examples
were tested on Rust 1.93.

```sh
cargo run --release --locked -- serve work/graphs
```

To use the local build in the [version history example](#see-how-an-answer-changes),
run `export PATH="$PWD/target/release:$PATH"` in the example shell.

## Next tasks

Reduce the GETs needed to open and query the latest version. Extend the
[concurrency tests](benches/CONCURRENCY.md) with 16 readers and four writers,
compaction, garbage collection and recovery after interrupted commits.

<details>
<summary>Workload recording, replay and agent-assisted query planner improvements</summary>

- [ ] **Record a workload.** Add opt-in `s3graph workload record --duration 24h`.
  Capture query text and parameters locally, snapshot versions, request timing,
  concurrency, plans and outcomes. Measure recording overhead and exclude credentials.
- [ ] **Attribute costs.** Trace estimated and actual rows per join. Separate
  logical reads, cache hits and physical S3 requests. Count shared GETs once.
- [ ] **Find bottlenecks.** Add `workload analyze` to group queries by shape,
  identify skew across parameter values and rank patterns by cumulative cost
  and tail latency.
- [ ] **Replay against history.** Add `workload replay` to compare baseline and
  candidate builds on the same retained snapshots. Preserve the request schedule,
  separate cold and warm runs and flag missing versions or nondeterministic queries.
- [ ] **Check correctness and cost.** Compare RDF answers including multiplicity
  and specified ordering. Report p50/p95/p99 latency, peak RSS, CPU, GETs, PUTs,
  bytes and estimated storage costs per query family and across the workload.
- [ ] **Calibrate the planner.** Measure backend latency and throughput, then
  test changes to cost estimates and join thresholds independently.
- [ ] **Prototype planner extensions.** Have an agent propose reusable rules,
  operators or indexes for costly patterns. Include a reproducer and a comparison
  against the unchanged planner for each proposal.
- [ ] **Build a regression suite.** Validate changes on a separate, unseen
  workload before review. Keep repeatable cases and support opt-in sharing
  of anonymized profiles without query text or RDF values.

</details>

<details>
<summary>Graph projections, vector search, RDF Zipper, binary storage and native SPARQL services</summary>

- [ ] **Generic projection engine.** Support multiple named, materialized
  projections of one RDF dataset using the same or different ontologies.
  Define each projection by its source graphs, ontology, selection (ontology
  terms, entities, bounded neighborhoods or SPARQL `CONSTRUCT`) and index
  configuration. Distinguish supplied vectors from embeddings derived with
  a versioned model. Track dependencies so a machine update can refresh its
  entity embedding while reusing an unchanged ontology index. Keep projection
  roots consistent with each snapshot through time travel, restore and garbage
  collection. Reuse this lifecycle for full-text, geospatial, columnar,
  inference and graph algorithm projections.
- [ ] **Vector search at scale.** Compare IVF and quantized projections
  with the existing exact cosine search for recall, memory use and S3 requests.
- [ ] **Ontology-first vector search.** Embed classes and predicates using
  labels, definitions, hierarchy and axioms. Map questions to candidate
  concepts, then use SPARQL to find instances in the same snapshot. Compare
  this approach with embedding every entity and with selectively embedding
  instance-specific details. Measure recall, latency, index size and embedding
  cost on the same questions, including cases the ontology alone cannot answer.
- [ ] **RDF Zipper.** Adapt [RdfZipper](https://github.com/lupuszr/RdfZipper)
  to expose bounded, deterministically ordered incoming and outgoing edges
  through `SERVICE zip:moves`. Keep the cursor and trail in the client and
  bind each traversal to one retained snapshot.
- [ ] **Binary storage.** Stream immutable files to object storage, deduplicate
  by content digest and publish their references atomically with RDF changes.
  Support range reads and preserve files reachable from pinned or retained
  versions through restore and garbage collection.
- [ ] **Native service registry.** Register local SPARQL `SERVICE` handlers
  by IRI. Let the planner pass batches of bindings between RDF scans, vector
  search and graph traversal within the same snapshot and query budget.

</details>

[Storage experiments](RESULTS.md) · [Join benchmarks](LUBM10.md) · [Tests and W3C fixtures](benches/README.md#optional-original-files-and-w3c-tests)

## License

s3graph is available under the [MIT license](LICENSE). The bundled Oxigraph
sources retain their original license notices in [vendor](https://github.com/lupuszr/s3graph/tree/main/vendor).
