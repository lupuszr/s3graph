# SPARQL HTTP server

`s3graph serve` opens one transactional database. Its clients share the
database handle, immutable catalog page cache and S3 transport. Each query
pins its own snapshot. The server refreshes HEAD for the next request.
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
read, change or drop all data and cancel active queries. Keep the listener
on a trusted network. Protect access before exposing it outside loopback.
Updates with a browser Origin header must match the request host. S3
credentials stay with the server.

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
  against the latest snapshot. The editor accepts responses up to 64 MiB
  (TSV for SELECT and ASK, N-Triples for graph results). Browse up to 200
  rows per page with **Previous** and **Next**. Large rows can shorten a
  page. Switching pages reuses the same response without rerunning the query.
  Use **Copy curl** to stream larger responses. The preview limit applies
  only to the dashboard.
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
| `/health` | GET for HTTP liveness |
| `/metrics` | GET for Prometheus text metrics |

POST accepts UTF-8 `application/sparql-query`, `application/sparql-update`, `application/n-quads`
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

## Group commit

The HTTP server uses group commit by default on disk and S3, including
RustFS. It publishes up to eight ready updates per conditional HEAD write.

```sh
target/release/s3graph serve work/http-db
```

A single blocking publisher consumes a FIFO of uploaded updates. It pins
the database and reads HEAD for the first ready request, then collects up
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
terms and socket buffers consume additional memory. The server receives
the request body in memory before parsing it. Direct POST uses the body
bytes as UTF-8 input. Form decoding allocates a decoded string.

Cancellation is cooperative. Disconnect, explicit cancellation and a
deadline signal the evaluator and wake blocked producers. A synchronous
parse, individual storage call or evaluator step can finish before the
worker releases its permit and snapshot. DELETE returns 202 when accepted
or 404 for an inactive ID. A cancelled query can return 409 before headers.
A query deadline before headers returns 504. After streaming starts, any
late error aborts the body. Discard incomplete responses even after HTTP 200.

| Option | Default | Scope |
| --- | ---: | --- |
| `--max-concurrent-requests` | 16 | Concurrent uploads and operation workers. Excess work receives 503. Health, metrics and cancellation remain accessible |
| `--query-timeout-ms` | 30000 | Query preparation and production, including waits for queue capacity. Zero disables |
| `--upload-timeout-secs` | 90 | Receiving a request body before execution |
| `--max-request-bytes` | 0 | POST body or decoded GET query. Zero disables the HTTP byte limit |
| `--group-commit` | 8 | Maximum ready writes per publication. 1 serializes writes. 0 enables independent writers. |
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
