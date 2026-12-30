# SPARQL HTTP server

`s3graph serve` opens one transactional database. Its clients share the
database handle, immutable catalog page cache and S3 transport. Each query
pins its own snapshot. The server checks HEAD and retention for each request.
A slow reader can keep an old version alive while writers commit.

The standard server uses [Hypergraph](HYPERGRAPH.md) for eligible SELECT
joins. Queries outside its scope retain the Adaptive and general SPARQL
fallbacks. This requires no change to SPARQL clients or stored data.

## Start

```sh
cargo build --release --locked
target/release/s3graph serve --help
target/release/s3graph serve work/http-db
```

The default address is `127.0.0.1:7878`. Set `--bind 127.0.0.1:0` for a
free port. The process prints the actual URL when listening. Use Ctrl-C
or SIGTERM on Unix to stop accepting operations, signal active queries
and drain pending work.

Use a new directory or an existing `s3graph tx` database. Import a
standalone snapshot first with `s3graph tx work/http-db import --id initial work/demo`.
For S3, configure the [S3 environment](README.md#s3-reads), then run

```sh
target/release/s3graph serve graphs/live/ --bucket "$RFC226_BUCKET"
```

The prefix must be dedicated to the database and end with a slash. Reads
create and delete pins. The object store must support conditional writes
and consistent reads. See [transaction guarantees](TRANSACTIONS.md#visibility-and-conflicts).

**No authentication or HTTP TLS is provided.** Every reachable client can
read retained history (including deleted data), restore the database, change
or drop all data and cancel active queries. Keep the listener
on a trusted network. Protect access before exposing it outside loopback.
Updates with a browser Origin header must match the request host. S3
credentials stay with the server.

### Query planning

The server uses all available [read strategies](README.md#read-strategies)
for current and historical SPARQL queries. Use `serve DB --optimize none`
for the previous reader configuration or supply a comma-separated list
such as `--optimize partitions,aggregates`. This setting applies to
query execution. It leaves the transaction format and stored data unchanged.

## Dashboard

Open the server URL in a browser. The [dashboard](http://127.0.0.1:7878/)
and its JavaScript ship in the binary. No separate frontend service or CDN
is required. Choose **Live** or **Last commit** and a 1, 5 or 10 minute
window. The latter works on an idle database. A URL ending in
`/#last-commit` opens this view directly.

- **New objects** counts immutable RDF and catalog objects still present,
  by modification time. **Total storage** also includes HEAD and retained
  history. Temporary reader pins are excluded. This is a current inventory,
  including any uncollected or staged objects. It cannot recover objects
  already collected, count overwrites, or measure network traffic. Copying
  files without preserving modification times changes this chart.
- **RDF quads** compares the visible sets at both ends of the window under
  one pinned HEAD. Repeated triples count once per graph. Each point on the
  line compares adjacent sample boundaries. An add followed by a delete can
  appear in two points while the window total is zero. Changes reversed
  inside a single interval are invisible. The display marks clipped retention
  and missing counts. **Active RDF** sums current segment lengths by graph,
  including dictionaries, indexes and masked rows.
- **Changes by graph** lists each full graph IRI separately. Use the
  search box to filter names. Select a row to load a query with
  `GRAPH <iri> { ?s ?p ?o }`. **Triples**, **Predicates** and **Count**
  use that graph. Choose **All named graphs** for `GRAPH ?g`. The default
  graph uses an unscoped pattern and follows the server's `--union` setting.
  Selecting a different named graph preserves edits after the generated
  graph clause. For a custom query, **Restore query** recovers the draft
  after choosing a new template. Refreshing the table never submits or
  replaces an edited query. **Run query** (Ctrl/Command+Enter) sends a read
  against the selected snapshot. The editor accepts responses up to 64 MiB
  (TSV for SELECT and ASK, N-Triples for graph results). Browse up to 200
  rows per page with **Previous** and **Next**. Large rows can shorten a
  page. Switching pages reuses the same response without rerunning the query.
  Use **Copy curl** to stream larger responses. The preview limit applies
  only to the dashboard.
- **Time travel** controls the SPARQL editor independently of the charts
  and graph list. Choose **Latest**, enter a **Version** number, or enter a
  **Time** with a UTC offset. The result shows the resolved version and
  commit timestamp when available. **Copy curl** keeps the selector.
  **Compare with latest** compares the entire database from that version
  to the current one. The preview shows up to 100 changes, shortening long
  lines. **Restore database** requires a separate confirmation and publishes
  a new version. **Restore query** only recovers text in the editor.
- **Server resources** samples the s3graph process every two seconds and
  retains up to 301 samples in memory. RSS uses MiB. CPU is the percentage
  of one logical core and may exceed 100%. The first reading has no CPU
  delta. Both lines always show live samples. The S3 service and other processes
  are excluded. Skipped triples count individual matches removed before
  encoding. Skipped bytes cover whole encoded segments reused since startup.

The page polls `GET /api/resources` for process samples and
`GET /api/activity/{minutes}` for activity. Append `?end=commit` to anchor
the window to the most recent commit. HTML, resource samples and Prometheus
scrapes do not read storage. An activity refresh uses one operation slot
and can issue LIST, pin and metadata reads. A comparison against a
pre-index snapshot can also read RDF. A busy refresh returns 503.
The page pauses polling while hidden. The server shares reports for 15
seconds and releases idle report caches after about a minute.

The `indexed` field describes graph membership coverage at HEAD. New
databases maintain it automatically. For an older database, see
[one-time initialization and compatibility](ACTIVITY.md#existing-databases).
Covered comparisons read graph counts and changed membership pages under
the same pinned HEAD. The API returns `quads` independently of whether
an older boundary makes `added` and `removed` unavailable.

Comparisons involving unindexed, dated endpoints retain the legacy scan
limits of 500,000 distinct fingerprints, 2 million scanned rows, 500,000
rows per scanned section and 384 MiB of decoded data. A comparison
exceeding the budget or involving an undated boundary sets `partial`.
Treat its change fields as incomplete. The dashboard displays a gap or a
dash. A null `quads` also displays a dash. Existing storage validation
and reader limits still apply.
A list of objects and an RDF snapshot are separate observations. Concurrent
writes and differences between server and object store clocks can affect
their alignment.

## Send a request

The server implements the GET and POST bindings of the
[SPARQL 1.1 Protocol](https://www.w3.org/TR/sparql11-protocol/) for the
query and update operations supported by s3graph.

| Path | Method and input |
| --- | --- |
| `/sparql` | GET with a URL-encoded `query`, or POST using one of the formats below |
| `/query` | Query-only alias for GET and POST |
| `/update` | Update-only alias for POST |
| `/queries/{id}` | DELETE to cancel an active query |
| `/api/diff` | GET changes between retained versions |
| `/api/restore` | POST a conditional restore of the entire database |
| `/health` | GET for HTTP liveness |
| `/metrics` | GET for Prometheus text metrics |

SPARQL POST accepts UTF-8 `application/sparql-query`, `application/sparql-update`, `application/n-quads`
or `application/x-www-form-urlencoded` with one `query` or `update` field.
Use `--data-binary` for direct bodies. The server rejects extra dataset
parameters. Use GRAPH to select named graphs. The query default graph is
separate unless the server was started with `--union`. LOAD is unsupported.
There is no remote SERVICE handler.

Explicit dataset clauses override `--union` for that query. `FROM` merges
the specified local graphs into the query default graph, removing duplicate
triples before joins and projection. `FROM NAMED` controls which graphs are
visible inside GRAPH. Using only one kind leaves the other set empty.
Unknown IRIs contribute no graph. The server never fetches a graph IRI.
These queries use the general evaluator and the same pinned snapshot.
For an unbound `GRAPH ?g`, the reader scans the allowed named graphs
together. It merges nearby ranges in the same object and can fetch
independent ranges in parallel. Each result keeps its graph name.
Repeated `FROM NAMED` clauses select a graph once. Duplicate rows in
`VALUES ?g` still multiply matching solutions.

For a single mandatory `GRAPH ?g` with a basic triple pattern, an outer
`FILTER(STRSTARTS(STR(?g), "urn:site:"))` lets the prepared reader skip
unrelated graph directory ranges and RDF segments. The evaluator still
checks the filter. The reader also handles an inner string-prefix filter
on a subject variable. A branch-local prefix in a UNION or OPTIONAL never
limits the other branches.

```sh
url=http://127.0.0.1:7878
curl -i "$url/update" -H 'Content-Type: application/sparql-update' \
  -H 'Idempotency-Key: example-1' \
  --data-binary 'INSERT DATA { <urn:item> <urn:label> "Hello"@en }'

curl -G "$url/query" --data-urlencode 'query=SELECT ?s ?o WHERE { ?s <urn:label> ?o }'
curl "$url/sparql" --data-urlencode 'query=ASK { ?s <urn:label> ?o }'
curl "$url/query" -H 'Content-Type: application/sparql-query' \
  -H 'Accept: text/tab-separated-values' --data-binary @examples/join.rq
```

SELECT and ASK default to SPARQL Results JSON. Accept also supports
SPARQL Results XML, CSV and TSV. CONSTRUCT and DESCRIBE use N-Triples by
default. Request `text/turtle` or `application/n-quads` for graph results.
Both queries produce one RDF graph. Its N-Triples lines are also valid
[N-Quads](https://www.w3.org/TR/n-quads/) with the graph label omitted.
Use `SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } }` to retrieve source
graph IRIs. CONSTRUCT retains graph deduplication. The protocol serializer receives
typed RDF terms on both query plans. A query returns `X-Query-Id` and
`X-S3graph-Version` in its response headers.

## Time travel

Use one optional selector on `/query` or `/sparql`. Omit both for the
latest commit. The selector goes in the URL for GET and direct POST. A
URL-encoded POST can also put it in the form body.

| Selector | Snapshot |
| --- | --- |
| `version=1` | Exact retained version. Version 0 is the initial empty database. |
| `at=2026-12-24T12:00:00Z` | Last commit at or before this RFC 3339 instant, with microsecond resolution. |

```sh
curl -i "$url/query?version=1" -H 'Content-Type: application/sparql-query' \
  --data-binary 'ASK { ?s <urn:label> ?o }'

curl -iG "$url/sparql" --data-urlencode 'at=2026-12-24T13:00:00+01:00' \
  --data-urlencode 'query=SELECT ?s WHERE { ?s <urn:label> ?o }'
```

Use `--data-urlencode` to preserve the plus sign in an offset.
Timestamps start at the Unix epoch. Before the first dated commit, a
database with complete dated history can return version 0. After the
latest commit, the query selects that commit. The server returns the
actual commit in `X-S3graph-Version` and its UTC time in
`X-S3graph-Timestamp` for dated versions. Reuse the version number for
exact replay. [Timestamp semantics](TRANSACTIONS.md#time-travel)

Malformed, repeated or combined selectors and selectors on SPARQL
Update or N-Quads writes return 400. A version newer than HEAD returns
404. An expired snapshot returns 410. A timestamp lookup that requires
undated history returns 409. Select such a version by number.

## Compare and restore

Compare version 1 with version 2, or omit `to` to resolve the current
HEAD in the same pinned read. The response includes `from`, `to`,
`created_graphs`, `dropped_graphs` and arrays of N-Quads lines in
`added` and `removed`. These changes cover **all graphs**, including
empty graph creation and removal. A diff exceeding the [32 MiB scan
budget](TRANSACTIONS.md#time-travel) returns 422.

```sh
curl -fsS "$url/api/diff?from=1&to=2"
curl -fsS "$url/api/diff?from=1"
```

To restore version 1 after reviewing changes through version 2, use an
empty POST with the reviewed HEAD in `expected` and a fresh idempotency key.

```sh
curl -i -X POST "$url/api/restore?version=1&expected=2" \
  -H 'Idempotency-Key: restore-v1-from-v2'
```

This publishes the entire database as a new commit. The response is
204 with the same receipt headers as an update. A changed HEAD returns
409. Review the diff again before retrying with a new expected version
and key. After a lost response, retry the **identical** request with the
original key. A successful replay returns the original receipt, even
after the target version expires. Restore bypasses group commit and
never automatically rebases over another write.

## N-Quads input

POST a document to `/update` or `/sparql` to append its quads in one commit.
An omitted graph label targets the default graph. A named graph requires
an IRI. Blank node labels in subject or object position identify the same
node throughout one document, including across graphs. A malformed line
or blank graph name rejects the entire document with 400. For clients using
legacy media types, both input and output also accept `text/n-quads` and
`text/x-nquads`.

```sh
curl -i "$url/update" -H 'Content-Type: application/n-quads' \
  -H 'Idempotency-Key: import-1' --data-binary @- <<'EOF'
<urn:item> <urn:name> "Example" <urn:demo> .
<urn:item> <urn:active> "yes" .
EOF
curl "$url/query" -H 'Content-Type: application/sparql-query' \
  -H 'Accept: application/n-quads' \
  --data-binary 'CONSTRUCT { ?s ?p ?o } WHERE { GRAPH <urn:demo> { ?s ?p ?o } }'
```

## Streaming uploads

The server handles direct POSTs of N-Quads and single SPARQL `INSERT DATA`
operations incrementally. This works with both Content-Length and chunked
transfer. Bodies up to 512 KiB use the in-memory parser. A known larger
length starts the worker on the first data frame. With an unknown length
the server holds up to 512 KiB before choosing a path. Two queued slices
of at most 64 KiB each provide backpressure. The worker, transport and
allocator have their own buffers. The upload timeout includes preparation.

The SPARQL worker retains an incomplete UTF-8 or grammar suffix across
reads. It borrows canonical terms from that window and copies each new
term into its graph dictionary. Normalization and the N-Quads parser can
allocate strings. The worker flushes dictionaries and sorted ID rows at
an estimated 8 MiB across the graphs in this request. A graph can span
several sections. This target excludes parser state, blank-node mappings,
transaction membership, compression and the output pack.

Each upload has a private Zstd stream for prepared sections. A second
stream keeps the original bytes for SPARQL grammar fallback or hashing
an unknown-length request. Each holds up to 2 MiB of compressed data in
memory before rolling to a temporary file. Ensure the host temporary
directory can accommodate concurrent uploads. The server releases
scratch storage when it drops the request. A client never needs to send
the document twice during an internal retry.

A query, URL-encoded form, general update, or an unrecognized SPARQL
production still uses a complete in-memory body. This includes compound
operations and a partial SPARQL production still above 256 KiB after a
64 KiB parsing step. The server discards tentative sections before
replaying that source through the full parser. Use direct N-Quads for
large RDF imports and configure `--max-request-bytes` for untrusted
clients. Each request keeps the existing 250,000 candidate limit and
serialized term size limit. Streaming imposes no new total byte limit.

Incomplete or rejected uploads publish nothing. A valid upload enters
the commit queue only after EOF. An internal conflict retry reuses the
prepared dictionaries and sorted rows, and checks membership against
the new snapshot. Receipts use the original operation kind, length and
bytes, so switching transfer encodings preserves idempotency.

See [measurements and limits](evidence/http-stream/README.md).

## Publication and retry

An update is one transaction and returns 204 with `Idempotency-Key`,
`X-S3graph-Version`, `X-S3graph-Replayed`, `X-S3graph-Conflicts` and
`X-S3graph-Retries`.
Send a unique key before a write so a lost response can be resolved by
repeating the exact same operation, body and key. The server generates a key
when omitted. Once submitted, an update can commit after a client disconnects.

With independent writers, on a confirmed stale publication of a read-dependent operation, the server
opens a new transaction and evaluates the whole request again with the same
key on the latest snapshot. WHERE results can change. Each retry waits a
random 1 to 64 ms with an exponentially increasing upper bound. The default
allows 16 extra attempts. Exhaustion returns 409. Blind INSERT DATA and
N-Quads appends already reuse staged segments inside the transaction engine
and stop at 16 conflicts. The server does not multiply that retry budget.
Skipping a duplicate before upload depends on the current snapshot. A
stale publication then follows the read-dependent retry path, so a
concurrent delete cannot hide a requested insertion.
Conflicting key reuse, graph precondition failures and uncertain storage
outcomes do not trigger automatic reevaluation.

`X-S3graph-Conflicts` counts lost publication races for this request.
`X-S3graph-Retries` counts full reevaluations. `X-S3graph-Replayed` indicates
that an existing receipt supplied the committed version. Metrics expose
these events separately as `s3graph_cas_conflicts_total`,
`s3graph_update_retries_total` and `s3graph_update_replays_total`.

## Admission under write bursts

By default, up to 16 requests can run at once. Writes can occupy 12 of
these slots and up to 256 more writes can wait. Reads can use all 16.
The automatic read reserve is a quarter of capacity rounded down, with
a minimum of one and a maximum of four. A single-slot server reserves
nothing. Set `--read-reserve` to override it and leave at least one slot
for writes.

Each control can be disabled independently. To reject excess writes
immediately, share all slots, disable byte accounting and use inline S3
pin registration, run

```sh
s3graph serve work/http-db --read-reserve 0 --write-queue 0 \
  --write-budget-mib 0 --pin-owner=false
```

A POST with the SPARQL query media type or a request to `/query` takes
read capacity. Forms on `/sparql` take write capacity during parsing
because their operation is unknown until the body arrives. Restore takes
a write slot with no body reservation.

The admission queue waits **before** the HTTP handler reads the body.
The queue and upload share `--upload-timeout-secs` (408 on timeout).
When the queue fills, excess writes receive 503. Reads never wait in this
queue. Clients retrying a write should keep the same idempotency key and
body. Waiting connections still cost socket and HTTP buffer space. The
publisher's separate group commit queue only receives complete requests.
It orders ready requests, so concurrent uploads can finish out of arrival
order.

The default 8 MiB write budget controls concurrency. A write reserves
its Content-Length rounded up to KiB, up to the entire budget. Larger
uploads take the whole budget and can stream to completion. An unknown
length reserves the smaller of the budget and the per-request limit.
Only an explicit `--max-request-bytes` imposes a body size limit (413).
Each reservation is acquired in one step so competing uploads cannot
deadlock while requesting more credit. It follows the submitted job
through commit and retries, even if the client disconnects, and stays
with a running parser on cancellation. The budget does not bound RSS.
Parsed RDF, storage buffers, caches, connections and reads also use RAM.

`/metrics` exposes `s3graph_queued_writes` and
`s3graph_write_reserved_bytes` as well as their high-water marks
`s3graph_peak_queued_writes` and `s3graph_peak_write_reserved_bytes`.
A zero budget disables byte accounting. A queued writer may already
hold byte credits while waiting for an operation slot.

## Group commit

The HTTP server uses group commit by default on disk and S3, including
RustFS. It publishes up to eight ready updates per conditional HEAD write.

```sh
target/release/s3graph serve work/http-db
```

A single blocking publisher consumes a FIFO of uploaded updates. It pins
the database and obtains a base for the first ready request, then collects up
to seven more ready requests by default. There is no batching timer.
The limit is capped by `--max-concurrent-requests`. Every queued body holds
an admission permit, even if its client disconnects. Requests waiting for
a slow update can take longer, and each client still needs to bound its
upload size appropriately. Reads continue on independently pinned versions.

The publisher evaluates the group in order. Invalid requests receive their
own errors. Fresh successes receive distinct versions. All successful new
versions become visible with one conditional HEAD write. A successful
response waits for that publication. The HTTP response fields and client
idempotency contract are unchanged. See [transaction semantics](TRANSACTIONS.md#group-commit).

Each server has its own queue. An external writer can still win the CAS.
The server then retries the entire group up to `--max-update-retries` times
on fresh state, including blind appends. An unresolved storage error never
triggers an automatic retry. Clients should keep their original keys and
bodies. Use `--group-commit 1` to serialize updates with a separate
publication per update or `--group-commit 0` for independent writers.

`s3graph_group_commit_limit` reports the effective limit after applying the
concurrency cap. A value of zero means independent writers.
`s3graph_head_puts_total` counts conditional HEAD write attempts, including
failed attempts. `s3graph_cas_conflicts_total` counts lost races per physical
publication. `s3graph_update_retries_total` counts individual requests
re-evaluated, so one lost race can increment it by the group size.
[Benchmark and reproduction](GROUP_COMMIT.md).

## Catalog reads during updates

Clients that wait for one HTTP response before sending the next update
cannot share a group commit. These two independent options reduce catalog
reads across such requests. Both are enabled by default on local and S3
databases.

* `--writer-cache` lets writers reuse verified immutable B+ pages and
  packs across commits. Writers share the database's existing metadata LRU
  (8 MiB by default) with readers. The assembled read view controlled by
  `--catalog-cache-mib` has a separate budget. Every commit group still
  pins its base, verifies new objects and publishes conditionally.
* `--selective-updates` collects the fixed graph names used by the entire
  SPARQL request, including the WHERE input and the delete and insert
  templates. It loads every matching part regardless of predicate. The
  catalog diff touches only loaded keys and new entries. Variable graph
  names, USING, global graph operations, unsupported patterns and sets
  larger than 64 graphs use the full catalog. An unfiltered read later
  in a Rust transaction expands the same pinned snapshot while preserving
  private edits.

To disable either optimization, pass its flag with `=false`. For example,
to disable both on the server, run

```sh
s3graph serve my-prefix --bucket my-bucket --writer-cache=false --selective-updates=false
```

Rust callers can disable both before cloning the handle.

```rust
use s3graph::tx::{Database, WriteOptions};

fn open() -> anyhow::Result<Database> {
    Database::local("work/db")?.with_write_options(WriteOptions {
        shared_cache: false,
        selective: false,
    })
}
```

Each sequential HTTP update still has its own receipt and visibility
boundary. A single SPARQL request with semicolon-separated operations is
also possible when the application needs one atomic change.

## Atomic workflow saves

Send a nonempty JSON array of SPARQL Update strings to `/update` or
`/sparql`. Each document has its own prefixes, base IRI and blank labels.
A later document can read changes from earlier ones. The whole array
commits as one version with one receipt. If an operation fails, no partial
version is published. For an ambiguous response, retry the same documents
in the same order under the same idempotency key.

```sh
curl --fail-with-body http://127.0.0.1:7878/update \
  -H 'Content-Type: application/vnd.s3graph.sparql-batch+json' \
  -H 'Idempotency-Key: workflow-42-save-1' \
  --data-binary '[
    "INSERT DATA { GRAPH <urn:draft> { <urn:flow> <urn:revision> 1 } }",
    "INSERT { GRAPH <urn:live> { ?s ?p ?o } } WHERE { GRAPH <urn:draft> { ?s ?p ?o } }"
  ]'
```

Use batches for small, dependent changes. The JSON body and parsed
operations must fit in memory. Set `--max-request-bytes` to bound the
incoming body. Each operation uses the general update path and its
250,000 candidate limit. Large imports should use the streaming N-Quads
or direct INSERT DATA endpoint. The normal group commit queue can include
an atomic batch as a single request. Twelve sequential HTTP calls still
create twelve separate receipts and intermediate versions.

## S3 publication options

The server and Rust S3 handles enable all four options by default. Existing
clients keep separate receipts for separate requests. Combining documents
into a single atomic batch always requires an explicit client request.

* `--writer-pin-idle-ms` keeps the registration for 5,000 ms after the last
  writer. This can delay remote GC while writes keep arriving. Set it to
  zero to release the registration immediately.
* `--reuse-writer-head` saves one GET when the next commit group can use
  the HEAD and ETag from the previous successful publication. Each group
  still publishes with a conditional PUT. A competing writer can force a
  retry and extra staging work. The server retries confirmed conflicts up
  to `--max-update-retries`. Readers still check HEAD on every query.
  Set `--reuse-writer-head=false` to read HEAD for each group. Either
  `--writer-pin-idle-ms 0` or `--group-commit 0` also bypasses reuse.
* `--put-checksum` signs a SHA-256 checksum for immutable uploads. A missing
  response checksum triggers read-back. On HTTP 501 the writer retries the
  immutable create once without the checksum and reads the object back.
  Conflicting acknowledgements and other rejections block publication.
  Set `--put-checksum=false` if the store does not enforce SHA-256 checksums.
* `--parallel-uploads` overlaps up to eight small pending RDF uploads
  with the catalog write. Each transaction defers at most 8 MiB of encoded
  payload. HEAD still follows successful verification of all dependencies.

To restore serial uploads, full read-back and immediate pin release, run

```sh
s3graph serve my-prefix --bucket my-bucket \
    --writer-pin-idle-ms 0 --put-checksum=false --parallel-uploads=false
```

This leaves [catalog reads during updates](#catalog-reads-during-updates)
at their defaults.

See [S3 publication and recovery](TRANSACTIONS.md#publication-and-recovery)
for isolation, retry and collection behavior.

## Sharing S3 reader pins

The HTTP server enables a 32 MiB shared raw RDF range cache and, on S3,
one second of pin reuse by default. The budget caps retained bytes and
does not reserve 32 MiB at startup. To disable both, run

```sh
target/release/s3graph serve graphs/live/ --bucket "$RFC226_BUCKET" \
    --read-pin-idle-ms 0 --rdf-cache-mib 0
```

Each prepared query reads HEAD and checks retention. Concurrent readers
on a handle can share the registration for the same version. The first
reader of a new version registers a unique pin and verifies HEAD again.
On an unchanged version a cache hit needs just the fresh HEAD read.
A commit can move new requests to a newer pin while old streams keep
their own version. Historical lookups also take a short-lived guard
while resolving the version in the history index.

Only the latest observed version can stay pinned while idle. Its
countdown starts when the final prepared reader releases it. A new
reader on that version cancels the countdown. No active stream expires.
One lazily started thread per enabled S3 handle releases the idle pin.
Graceful shutdown joins the thread. The PUT and eventual DELETE appear
in the server counters, even when the DELETE follows the response.

[GC](TRANSACTIONS.md#compaction-and-gc) can reclaim objects older than
the oldest reader and the configured retention window during continuous
reads. An idle pin can briefly extend that window after a commit.
Writers, history resolution and unversioned clients can still defer GC.

In Rust, `Database::s3` and `s3_with_options` use these same defaults.
Set `db.with_query_pin_idle(std::time::Duration::ZERO)?` before cloning
to disable sharing. Ordinary snapshots own independent version pins.
Local databases keep their file locks. Using `with_read_options` replaces
the raw cache configuration.

[Earlier HTTP measurements](evidence/shared-query-pin/README.md) compare
cache sizes and reuse with the earlier unversioned pin protocol.

## Sharing immutable reads

The HTTP server retains the last [prepared catalog](TRANSACTIONS.md#prepared-catalog-reuse)
that fits `--catalog-cache-mib` (32 by default). This saves directory
assembly and page decoding on a matching version and graph selection.
Every request still validates its snapshot and executes its own query.
Use `--catalog-cache-mib 0` to turn off this layer. The metrics
`s3graph_catalog_cache_hits_total` and `s3graph_catalog_cache_bytes`
report reuse and the current budget charge. This budget is independent of
the raw RDF, decoded RDF and stored metadata caches.

The four controls below are independent. Only the raw range cache is on
by default in this group. The metadata cache,
per-reader decoded page cache and existing query limits keep their defaults.

```sh
target/release/s3graph serve work/http-db --rdf-cache-mib 32 \
    --singleflight --shared-prefetch-pool --no-read-diagnostics
```

Use the same configuration in Rust before sharing the database handle.

```rust
use s3graph::tx::{Database, ReadOptions};

let db = Database::local("work/http-db")?.with_read_options(ReadOptions {
    rdf_cache_bytes: 32 << 20,
    singleflight: true,
    shared_pool: true,
    skip_diagnostics: true,
})?;
```

The RDF LRU stores entire raw range responses after range coalescing.
A key includes the immutable object identifier, byte offset, length and
expected total size. It is scoped to one database handle and its clones.
The first access to each RDF page checks its bounds, stored length and
SHA-256. A successful verification belongs to that immutable response.
A later reader can reuse it only for the same response-relative offset,
stored length and full digest. Slices of a merged response share these
records. Each page still needs its own check, including pages in adjacent
sections whose local offsets coincide. A reader loading a new response
starts with no verified pages, even for an identical range. Failed checks
never populate the table.

Each LRU entry charges its payload, key, range handle, a 64-byte allowance
and space for a bounded table of verification records. The budget includes
the table header and one 40-byte record per 512 bytes of payload rounded
up, capped at 1,024 records. The table allocates storage on first success.
If it fills, additional pages still pass through SHA-256 on every access.
Oversized responses and reads with retention disabled use ordinary
verification. Eviction releases the cache reference. Active readers can
finish with their shared slices. Allocator slack, in-flight data, query
workspaces, decoded pages and thread stacks are outside this budget.

With singleflight, readers requesting the same range during an outstanding
fetch wait for its result. Other ranges proceed independently. A failed or
short fetch is never retained and a later request can retry. A cancelled
waiter can remain blocked until the synchronous read completes. HEAD,
leases, retention checks, membership publication and GC stay outside this
cache. Every snapshot resolves its own graph visibility and deletion masks.
Cached bytes can survive a commit but cannot restore access to retired versions.

The shared pool initializes on the first parallel RDF prefetch (at most
16 workers per database). Sequential reads and single-job prefetches bypass it.
The reduced diagnostics path skips detailed scan, join and cache counters
through a runtime switch. It keeps the planner's execution state, query
budgets, cancellation checks and physical database I/O counters. HTTP row
counts are published when the response producer finishes, including on error.

`Reader::metrics()` counts ranges requested from its store, including shared
hits. Use `Database::io()` or `/metrics` for physical reads. The
`s3graph_rdf_reads_total` and `s3graph_rdf_read_bytes_total` counters include
verification reads of RDF objects. The `s3graph_rdf_cache_hits_total` and
`s3graph_rdf_coalesced_total` counters distinguish retained hits from readers
joining in-flight requests. The gauges `s3graph_rdf_cache_bytes` and
`s3graph_shared_prefetch_ready` show occupancy and pool initialization.
`s3graph_storage_read_bytes_total` includes metadata payloads and
`s3graph_storage_put_bytes_total` counts submitted PUT bodies.

### Reusing query work

The server caches parsed queries, reuses IBF directory checks, streams
SELECT JSON directly and enables TCP_NODELAY on accepted connections by
default. Sharing parsed dictionary roots is opt-in. Each option can be
changed independently. To disable the four defaults for comparison, run

```sh
s3graph serve work/http-db --query-cache-mib 0 --verify-ibf-once=false \
    --fast-json=false --tcp-nodelay=false
```

* `--query-cache-mib` sets a 64 MiB budget by default. The cache grows on
  demand and retains up to eight parsed queries and their graph selections
  in LRU order. Keys include the exact SPARQL text and union mode.
  This retains the request text, including literals, in process memory.
  The charge estimates syntax tree and source size at four times the request
  plus 8 KiB and adds a separate estimate for selection data. Large prefix
  expansions and allocator overhead can increase actual RSS. Oversized entries
  execute without admission. Each execution still clones the syntax tree,
  opens the requested snapshot, checks retention and acquires a pin.
  Neither bindings nor query results are cached.
* `--dictionary-cache-mib` shares parsed dictionary roots across readers.
  Access first obtains the authenticated root page. A hit requires the same
  digest, graph, section bounds and page length. Prefixes, keys and page
  descriptors are shared. Lookup counters and deletion masks remain local.
  The byte budget covers retained entries. Active readers can outlive eviction.
* `--verify-ibf-once` reuses a local Bloom directory's layout and bounds
  check inside the same immutable catalog view. Its per-section state counts
  toward the catalog budget. Each lookup still probes the requested term
  and validates the filter data it reads.
* `--fast-json` writes SELECT bindings directly into the bounded HTTP
  response stream using JSON string escaping. Other result formats,
  ASK and graph responses keep their existing serializers.
* `--tcp-nodelay` lets the server send small chunks without waiting for
  the peer to acknowledge earlier writes. This can reduce response latency
  on persistent HTTP connections. It applies to incoming HTTP sockets only.

Local and S3 database handles use the same query cache and IBF defaults.
The query cache applies to `prepare_query` and `prepare_query_at`. For
example, enable 16 MiB of shared dictionary roots before sharing the handle
and leave the rest at their defaults.

```rust
use s3graph::tx::{Database, ReuseOptions};

let db = Database::local("work/http-db")?.with_reuse_options(ReuseOptions {
    dictionary_bytes: 16 << 20,
    ..ReuseOptions::default()
})?;
```

`Database::reuse_metrics()` reports the two cache charges and cumulative
hits. HTTP exports `s3graph_query_cache_bytes`, `s3graph_query_cache_hits_total`,
`s3graph_dictionary_cache_bytes` and `s3graph_dictionary_cache_hits_total`.
`clear_metadata_cache()` drops retained plans, parsed roots and prepared
catalogs. In-flight readers still own their references. See the
[read benchmark](benches/native/JURIJ.md#read-reuse-matrix) for the
individual cache and serialization measurements.

## Reducing read memory

The server and Rust database enable indexed counts, compact keys and a
32 MiB shared decoded cache by default. The global workspace is opt-in.
To reproduce the previous behavior use `--indexed-counts=false
--compact-seen=false --decoded-cache-mib 0`. A standalone reader keeps
its own local cache and has no database with which to share decoded pages.

These four independent server options also have a Rust API. Configure the
database before opening snapshots or cloning the handle. The settings do
not change the object format, HEAD checks, pins or the write path.

```rust
use s3graph::tx::{Database, MemoryOptions};

let db = Database::local("work/http-db")?.with_memory_options(MemoryOptions {
    indexed_counts: true,
    compact_seen: true,
    decoded_bytes: 32 << 20,
    workspace_bytes: 128 << 20,
})?;
```

* `--indexed-counts` uses a verified activity record from the pinned B+ tree.
  It accepts a single ungrouped `SELECT (COUNT(*) AS ?n)` over three
  different variables in the default graph or one fixed named graph.
  With the default `aggregates` strategy, counting any of the three variables
  also qualifies because each match binds all three.
  A missing named graph has count zero. A union default graph, dataset
  clauses, joins, filters, repeated variables, DISTINCT, grouping,
  unindexed versions and transaction-local reads bypass this shortcut.
  The shortcut bypasses RDF scans. Catalog selection and lease I/O still run.
* `--compact-seen` stores a 64-bit probe and a 16-byte location containing
  a section ordinal and three local IDs. Equal hashes trigger exact graph
  and RDF term comparison against the original dictionary. A collision
  advances the probe. A union default graph intentionally ignores graph ID.
  Without a shared workspace the compact set spills at a logical 32 MiB
  per pattern. With a workspace, reservation pressure triggers the spill.
* `--decoded-cache-mib N` retains verified, unpacked index pages and
  decompressed dictionary frames in a shared LRU. Keys include the
  verified digest, decoder, output length and frame bounds. Concurrent
  readers share one decode while an entry is resident. Borrowed byte
  handles survive eviction. Deletion masks are applied by each reader.
  This cache is separate from the raw range cache. A hit still requires
  verified input and counts toward the reader's materialization limit.
* `--workspace-mib N` shares logical reservations across simultaneous
  readers of this database. This covers retained local page buffers,
  shared decoded entries including outstanding handles, general and
  translated duplicate sets, graph output keys and adaptive join batches.
  Local page caches target at most 1/32 of the workspace apiece. Growing
  sets and batches can reserve while total usage fits in half the workspace,
  leaving room for page reads. Under pressure caches evict or bypass,
  batches flush or probe directly, and sets use anonymous temporary redb
  files. The general scan keeps its in-memory prefix and checks both tiers.
  Cancellation, errors and completion release the query's reservations.
  A full temporary volume can fail the query. No results are silently cut.

Use `/metrics` to inspect `s3graph_indexed_counts_total`,
`s3graph_decoded_hits_total`, `s3graph_workspace_spills_total`,
`s3graph_workspace_spill_rows_total`, `s3graph_workspace_bytes` and
`s3graph_workspace_peak_bytes`. The Rust method `Database::memory_metrics()`
returns the same six values in that order. A spill row is one new key
written to a temporary set, including transferred keys.

Reservations estimate retained allocations and can conservatively charge
the same bytes through local and shared caches. **RSS can exceed this
budget.** Raw and metadata caches, transient page views, term translation,
other evaluator state, HTTP buffers, scratch database caches and transactions,
thread stacks, allocator retention and the storage process consume additional
memory. See the [RustFS measurements](evidence/memory-read/README.md).

## Streaming and cancellation

Supply a unique `X-Query-Id` to cancel even before response headers arrive.
Query IDs and idempotency keys accept 1 to 1,024 ASCII letters, digits
and the characters `-._~`. From a second terminal, send the corresponding
DELETE while the query is active.

```sh
curl -N -G "$url/query" -H 'X-Query-Id: export-1' \
  --data-urlencode 'query=SELECT * WHERE { ?s ?p ?o }'
curl -i -X DELETE "$url/queries/export-1"
```

Each producer runs on a blocking worker and feeds a two-chunk queue with
chunks of at most 16 KiB. A full queue pauses serialization. These limits
cover queued output only. Query operators, reader caches, individual RDF
terms and socket buffers consume additional memory. Queries use an in-memory
UTF-8 request. Form decoding allocates a decoded string. See
[streaming uploads](#streaming-uploads) for write requests.

Cancellation is cooperative. Disconnect, explicit cancellation and a
deadline signal the evaluator and wake blocked producers. A synchronous
parse, individual storage call or evaluator step can finish before the
worker releases its permit and snapshot. DELETE returns 202 when accepted
or 404 for an inactive ID. A cancelled query can return 409 before headers.
A query deadline before headers returns 504. After streaming starts, any
late error aborts the body. Discard incomplete responses even after HTTP 200.

| Option | Default | Scope |
| --- | ---: | --- |
| `--max-concurrent-requests` | 16 | Concurrent uploads and operation workers. Excess work receives 503 unless admitted to the write queue. Health, metrics and cancellation remain accessible |
| `--read-reserve` | auto (4 at 16 slots) | Slots protected from writes, zero disables |
| `--write-queue` | 256 | Additional writes allowed to wait before body parsing, zero disables |
| `--write-budget-mib` | 8 | Shared write admission credits in MiB, zero disables |
| `--pin-owner` | on | Dedicated registration table owners for enabled S3 pin pools. Use `--pin-owner=false` for inline registration |
| `--query-timeout-ms` | 30000 | Query preparation and production, including waits for queue capacity. Zero disables |
| `--upload-timeout-secs` | 90 | Receiving and preparing a request before submission |
| `--max-request-bytes` | 0 | POST body or decoded GET query. Zero disables the HTTP byte limit |
| `--read-pin-idle-ms` | 1000 | Idle lifetime of the latest shared S3 reader pin. Zero disables sharing. |
| `--rdf-cache-mib` | 32 | Shared raw RDF range LRU budget in MiB. Zero disables retention. |
| `--catalog-cache-mib` | 32 | Last reusable prepared catalog in MiB. Zero disables retention. |
| `--query-cache-mib` | 64 | Estimated parsed query and selection budget in MiB. Zero disables retention |
| `--dictionary-cache-mib` | 0 | Shared parsed dictionary root budget in MiB |
| `--verify-ibf-once` | on | Reuse section directory validation in the same immutable catalog |
| `--fast-json` | on | Direct streaming SELECT JSON writer |
| `--tcp-nodelay` | on | Set TCP_NODELAY on each accepted HTTP connection |
| `--singleflight` | off | Join simultaneous identical RDF range requests |
| `--shared-prefetch-pool` | off | Reuse one lazy Rayon pool across readers |
| `--no-read-diagnostics` | off | Skip detailed counters and batch HTTP row metrics |
| `--indexed-counts` | on | Use pinned cardinality for eligible graph counts |
| `--compact-seen` | on | Exact section-local references for duplicate suppression |
| `--decoded-cache-mib` | 32 | Shared decoded RDF cache target in MiB |
| `--workspace-mib` | 0 | Shared logical reservations in MiB, zero keeps local limits |
| `--group-commit` | 8 | Maximum ready writes per publication. 1 serializes writes. 0 enables independent writers. |
| `--reuse-writer-head` | on | Let one S3 commit group reuse the previous HEAD and ETag under the same writer pin. |
| `--insert-filter-mib` | omitted | Use the [persistent membership tree](TRANSACTIONS.md#checking-individual-triples) where indexed. Explicit zero selects segment-only reuse. A positive MiB budget selects the legacy one-graph filter and serializes update application under its cache lock. |
| `--max-update-retries` | 16 | Extra evaluations after confirmed publication conflicts. Zero disables full reevaluation |

The [engine limits](README.md#limits) still apply. Malformed requests
return 400, unsupported result formats 406, excessive payloads 413 and
unsupported input formats 415. Unexpected storage errors return 500
without exposing paths or credentials.

Metrics include active operations, query and update counts, retries
resolved by idempotency key, cancellation, timeouts, emitted rows and
bytes, shared metadata hits and database S3 traffic. Counters are
process-local. The process gauges are `s3graph_process_resident_memory_bytes`
and `s3graph_process_cpu_percent`. The cumulative encoded RDF bytes
skipped through whole-segment reuse are in `s3graph_deduplicated_bytes_total`.
`s3graph_deduplicated_triples_total` counts exact matches filtered before
encoding. The corresponding resource fields are `deduplicated_bytes` and
`deduplicated_triples`.
A queued byte need not have reached the client.
`/health` does not issue storage requests.

Run `cargo test --locked --test http` for end-to-end tests over loopback.
They exercise concurrent commits, pinned streaming reads, large results,
protocol formats, cancellation, backpressure, atomic errors and retries.

## DKG node integration check

Use a dedicated, empty s3graph database per node. The DKG daemon writes a
store identity and can delete scoped data during network resets. Point a
fresh DKG profile at the listener with this store configuration.

```json
{
  "store": {
    "backend": "sparql-http",
    "options": {
      "queryEndpoint": "http://127.0.0.1:7878/query",
      "updateEndpoint": "http://127.0.0.1:7878/update",
      "consistencyProfile": "atomic-update"
    }
  }
}
```

The local check used the DKG 10.2.3 edge daemon at revision
`51f731d8d30c90195684095e7299fe2c89ecc2df`, with a new profile, a mock
chain, no relays and no connected peers. The daemon's SPARQL HTTP adapter
was unchanged. Both a local directory and a private prefix on loopback
MinIO passed the following sequence.

1. Verify the backend and endpoint through `GET /api/status`. Register a
   local author through `POST /api/agent/register` and use the author's
   credentials for the remaining DKG requests.
2. Create two local context graphs with `POST /api/context-graph/create`
   and `register: false`. Write three triples per graph for the same
   subject, one name, one relationship and the related subject's name.
   Give the first subject a different name in each graph.
3. For each graph, call `wm/write`, `wm/finalize` and `swm/share` under
   `/api/knowledge-assets/{name}/`. Check the signed assertion and the
   promoted count. Use `POST /api/query` with the corresponding
   `contextGraphId` and `view` set to `shared-working-memory` to join the
   relationship and names. Verify one exact result per graph and the
   language tags. Confirm the two stored graph IRIs directly in s3graph.
4. Stop both processes. Restart s3graph with the same storage and endpoint,
   then the same DKG profile. Repeat the DKG queries and direct verification.

In the MinIO run, the DKG API accepted connections before its shared memory
catalog authority was ready. The first read returned HTTP 503 with
`CONTEXT_GRAPH_READ_AUTHORITY_UNAVAILABLE`. The test client honored the
three-second `Retry-After` and both reads passed. This client retry is
independent of s3graph's write-conflict retries. The check covers a single
node and local persistence. Peer sync, live-chain publication and RFC-64
adapter certification remain unverified.
