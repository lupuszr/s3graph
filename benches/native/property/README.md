# Comparing property graph traversal with s3graph

[Measurements](../../../evidence/graph-property/README.md) · [HTTP harness](../GRAPH_HTTP.md) · [Fixed-length path controls](PATHS.md)

The Rust clients share [the graph generator and process sampler](../examples/graph_http/common.rs).
The Cypher client calls Neo4j Community and Memgraph via Bolt and links
Kùzu in process. This workspace is separate so the s3graph library and
ordinary benchmarks have no dependency on Bolt or a C++ toolchain.

## Run on an isolated Linux ARM64 host

Use an empty directory on a disposable Linux host with a local filesystem,
rootful Docker, Rust 1.93, a C++20 compiler, OpenSSL headers, curl, Node.js 22+,
Bash, GNU coreutils and util-linux. Run as a regular user with permission to
run Docker and noninteractive sudo inside this disposable environment.
The launcher enters the network namespace of its own container, drops back
to the invoking user for the client, assigns ownership of fresh data
directories and removes only the store and container it created. The
containers use loopback with no external network. No passwords or persistent
services are needed. Do not use a shared database directory.

Build the HTTP client and server and place the binaries listed in
[GRAPH_HTTP.md](../GRAPH_HTTP.md) in the same empty staging directory.
The complete run uses s3graph, graph_http, RustFS, Fluree, graph-node,
graph-indexer and the two HydraDB runtime libraries. Use a new absolute
path for STAGE.

```sh
STAGE=$(mktemp -d)
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked --bin s3graph
cargo build --release --locked --manifest-path benches/native/Cargo.toml --example graph_http
cp "$CARGO_TARGET_DIR/release/s3graph" "$CARGO_TARGET_DIR/release/examples/graph_http" \
  benches/native/graph-http.sh benches/native/property/{property,sweep}.sh \
  benches/native/property/summarize.mjs "$STAGE"
curl -fLsS https://github.com/kuzudb/kuzu/releases/download/v0.11.3/libkuzu-linux-aarch64.tar.gz -o "$STAGE/kuzu.tgz"
(cd "$STAGE" && echo '22a5380fb54f62d13611c2de3a931de73ae39a062a0cd90dcb829ed3d308b824  kuzu.tgz' | sha256sum -c - && tar xf kuzu.tgz)
export KUZU_INCLUDE_DIR="$STAGE" KUZU_LIBRARY_DIR="$STAGE" KUZU_SHARED=1 LD_LIBRARY_PATH="$STAGE"
cargo build --locked --release --manifest-path benches/native/property/Cargo.toml
cargo test --locked --release --manifest-path benches/native/property/Cargo.toml
cp "$CARGO_TARGET_DIR/release/graph-property" "$STAGE/"
docker pull memgraph/memgraph:3.15.0
docker pull neo4j:2026.11.0-community
cd "$STAGE"
for engine in kuzu memgraph neo4j; do bash property.sh "$engine" disk probe; done
# After installing the other binaries above, run the complete suite.
bash sweep.sh
node summarize.mjs results report
```

To run just one case, use one of the following commands from the staging
directory. A new store is created on every invocation.

```sh
bash property.sh neo4j disk write
bash property.sh memgraph disk path 256 1024
MEMGRAPH_SYNC_EACH=1 bash property.sh memgraph disk write
bash property.sh kuzu disk path 10000 1000
GRAPH_HTTP_COUNTERS=1 GRAPH_HTTP_QUERY_TIMEOUT_MS=90000 bash graph-http.sh sg rustfs path 10000 1000
```

## What is timed

- A vertex has an integer ID. All edges have type FOLLOWS. The RDF version
  uses IRIs and one predicate. The property graph versions create vertices
  and relationships. The input contains only new destinations. The benchmark
  checks observable directed edges. It makes no assumptions about retaining
  isolated nodes after deletes.
- The write trace consists of 12 sequential creates, 256 more creates, 256
  creates from eight threads and 128 alternating delete/create pairs.
  Every request commits one edge. The same source is shared across calls.
  Compare all 524 surviving ordered pairs with multiplicity before and after
  a clean process restart. No application-level retries.
- The depth test builds 256 or 10,000 independent chains with a common
  root, each 20 edges long. The respective batch sizes are 1,024 and
  1,000. Every store restarts after loading. Request depths 1, 5, 10 and 20
  in that order, six times each. Compare every returned ID, including
  multiplicity. Use the median of calls two through six at each depth.
  Only the first one-hop call is first after restart. OS caches stay warm.
- All phases omit service startup, readiness checks, index/schema creation
  on an empty store, restart and shutdown. The Neo4j uniqueness constraint,
  Memgraph property index and Kùzu primary key are maintained during
  writes. The separate offline HydraDB indexing step is excluded and its
  indexed edge count is checked. HydraDB uses a quantified one-hop match.
  The new engines use a direct relationship and exact-length expansion
  for larger depths. See [Cypher queries](src/main.rs).
- Each write group measures wall time including submission and acknowledgement.
  Reads include acquiring all rows. Bolt returns decoded integer records.
  Kùzu converts native rows to integers in process. The HTTP client stops
  at the last response byte before JSON decoding. Sorting and equality
  checks are excluded from individual read latency. For each phase the
  sampler reads Linux process RSS about every 10 ms and sums CPU ticks.
  Kùzu includes the Rust client because they share a process. The other
  engines exclude the client. Combined RSS is the maximum simultaneous
  sum of server and RustFS RSS. CPU includes all six calls in a read phase.
  Disk is allocated space after shutdown, including journals, preallocation
  and snapshots. Results do not isolate compressed RDF payload size.

## Engine-specific details

- Bolt auto-commit uses a direct connection pool without driver retries.
  The empty Neo4j store uses a 256 MiB initial and 768 MiB maximum heap
  and a 256 MiB page cache. The data volume includes system files.
- Memgraph runs in its transactional in-memory mode with WAL and an exit
  snapshot. The additional write control sets the WAL flush interval to
  one transaction. The image reports a default interval of 100,000.
- Kùzu 0.11.3 rejects simultaneous write transactions. The eight-thread
  phase therefore queues calls in the client with one active writer.
  Time includes waiting. For bulk load, one transaction creates the new
  vertices, matches the endpoints and creates the edges. A one-statement
  MERGE experiment failed the nine-edge smoke check. The included regression
  test covers shared sources and a chain split across two batches.
- s3graph uses shared inserts with a persistent reverse index. Large s3graph
  runs use a 90 s query deadline. All other s3graph trials use the default.
  Setting `GRAPH_HTTP_COUNTERS=1` records the server counters after the
  restart and again after the 24 reads, outside the timed calls.
  RustFS runs locally over HTTPS with fresh private keys. The small disk and
  object-store controls use separate stores. No storage latency is injected.
- The sweep executes one measured engine at a time. It repeats the smaller
  graph and mutation trace three times. Larger graphs have one run per
  configuration. Validation failures produce a .fail marker and prevent
  inclusion in the aggregate. See trials.jsonl for each individual duration.
