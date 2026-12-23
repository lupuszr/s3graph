# SPARQL HTTP server

`s3graph serve` opens one transactional database. Its clients share the
database handle, immutable catalog page cache and S3 transport. Each query
pins its own snapshot. The server refreshes HEAD for the next request.
A slow reader can keep an old version alive while writers commit.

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
separate unless the server was started with `--union`. FROM and LOAD
are unsupported. There is no remote SERVICE handler.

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

On a confirmed stale publication of a read-dependent operation, the server
opens a new transaction and evaluates the whole request again with the same
key on the latest snapshot. WHERE results can change. Each retry waits a
random 1 to 64 ms with an exponentially increasing upper bound. The default
allows 16 extra attempts. Exhaustion returns 409. Blind INSERT DATA and
N-Quads appends already reuse staged segments inside the transaction engine
and stop at 16 conflicts. The server does not multiply that retry budget.
Conflicting key reuse, graph precondition failures and uncertain storage
outcomes do not trigger automatic reevaluation.

`X-S3graph-Conflicts` counts lost publication races for this request.
`X-S3graph-Retries` counts full reevaluations. `X-S3graph-Replayed` indicates
that an existing receipt supplied the committed version. Metrics expose
these events separately as `s3graph_cas_conflicts_total`,
`s3graph_update_retries_total` and `s3graph_update_replays_total`.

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
| `--max-update-retries` | 16 | Extra evaluations after confirmed publication conflicts. Zero disables full reevaluation |

The [engine limits](README.md#limits) still apply. Malformed requests
return 400, unsupported result formats 406, excessive payloads 413 and
unsupported input formats 415. Unexpected storage errors return 500
without exposing paths or credentials.

Metrics include active operations, query and update counts, retries
resolved by idempotency key, cancellation, timeouts, emitted rows and
bytes, shared metadata hits and database S3 traffic. Counters are
process-local. A queued byte need not have reached the client.
`/health` does not issue storage requests.

Run `cargo test --locked --test http` for end-to-end tests over loopback.
They exercise concurrent commits, pinned streaming reads, large results,
protocol formats, cancellation, backpressure, atomic errors and retries.
