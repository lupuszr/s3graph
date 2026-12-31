# Comparing s3graph, HydraDB and Fluree over HTTP

[Results and raw samples](../../evidence/graph-http/README.md)

This Linux benchmark compares directed relationships with integer IDs.
It is separate from the RDF parity suites. HydraDB uses its typed Cypher
endpoint. s3graph and Fluree receive SPARQL. No private graph or data
conversion is involved.

## Reproduce

Use a disposable Linux host with four CPUs, Bash, curl with AWS SigV4
support, OpenSSL and GNU coreutils. The runner expects free loopback ports
17687, 18443, 19090 and 19900. Run suites sequentially. Use the same
filesystem for all executables and new data directories.

From the project root, build both Rust binaries.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked --bin s3graph
cargo build --release --locked --manifest-path benches/native/Cargo.toml --example graph_http
cargo test --release --locked --manifest-path benches/native/Cargo.toml --example graph_http
mkdir -p work/graph-http
cp "$CARGO_TARGET_DIR/release/s3graph" "$CARGO_TARGET_DIR/release/examples/graph_http" \
  benches/native/graph-http.sh work/graph-http/
cd work/graph-http
```

Put the unmodified `graph-node` and `graph-indexer` executables from the
[HydraDB 0.6.0 release](https://github.com/hydra-db/hydradb/releases/tag/v0.6.0)
in that directory, along with their runtime libraries. For example,
on a Linux arm64 host with Docker:

```sh
image=ghcr.io/hydra-db/hydradb@sha256:dad3ed19f3dd4ceb8d2e304a6e2bcc23259faef107aabbfd04c0d93b9caf5ae7
id=$(docker create --network none "$image")
for exe in graph-node graph-indexer; do docker cp "$id:/usr/local/bin/$exe" .; done
for lib in libgraphblas.so.7 libgomp.so.1; do docker cp -L "$id:/usr/lib/aarch64-linux-gnu/$lib" .; done
docker rm "$id"
```

For the object-store runs place the [RustFS 1.1.0](https://github.com/rustfs/rustfs/releases/tag/1.1.0)
binary at `./rustfs`. For the optional local control put the
[Fluree 5.0.3 CLI](https://github.com/fluree/db/releases/tag/v5.0.3)
at `./fluree`. The script uses an isolated store per invocation, starts
a private server, and cleans up that store on exit. No account or existing
object-store credentials are needed. The benchmark server binds only
to loopback. HydraDB usage reporting is disabled.

```sh
bash graph-http.sh hydra rustfs probe
bash graph-http.sh sg rustfs probe
for engine in hydra sg; do
  bash graph-http.sh "$engine" rustfs write > "$engine-writes.jsonl"
  bash graph-http.sh "$engine" rustfs path 256 1024 > "$engine-path.jsonl"
  bash graph-http.sh "$engine" rustfs path 10000 1000 > "$engine-large.jsonl"
done
for engine in fluree sg hydra; do
  bash graph-http.sh "$engine" disk write > "$engine-disk.jsonl"
  bash graph-http.sh "$engine" disk path 256 1024 > "$engine-disk-path.jsonl"
done
```

Repeat on fresh stores and vary engine order. The optional sixth argument
`ram` after width and batch replaces s3graph's persistent reverse index
with the in-memory variant. The default for this script is `persistent`.
Each invocation must finish successfully before its results can be used.
An HTTP error, missing acknowledgement, truncated stream, incomplete
index publication, or mismatched endpoint multiset fails the run.

## Semantics and timing

* One relationship type, one graph and no properties. Vertex 7 becomes
  `<urn:v:7>` in the RDF graph `<urn:edges>`. The input has no duplicate
  edges. Every target is new and is reached by one unique path. A node
  retained in the property graph after edge deletion is outside the
  verification domain. There is no claim of SPARQL compatibility or
  cross-graph transaction equivalence.
* The write trace starts on an empty database. One client creates 12 edges,
  then 256 more. Eight clients share 256 further distinct edge creates.
  One client alternately deletes an existing edge and adds a new one 128
  times. All edges have the same source. Each mutation is separately
  acknowledged. After all 780 calls the client checks all 524 ordered pairs
  with multiplicities, closes the server, restarts it and checks again.
  There are no application retries. The eight threads share a connection pool.
* The traversal uses the [layered shape](https://github.com/hydra-db/benchmark/blob/main/bench/src/main.rs)
  of HydraDB's published harness. Each of `width` disjoint chains extends
  from vertex 1 to depth 20. Vertex IDs are depth times 1,000,000 plus the
  one-based chain number. Batch import uses Cypher UNWIND CREATE or SPARQL
  INSERT DATA. HydraDB's indexer runs after import and must publish an
  index of the exact edge count. Its runtime and memory are outside the
  HTTP measurement. No indexer runs during queries. The database process
  restarts, retaining any local data caches. The client requests exactly
  N hops (Cypher `*N..N` vs N SPARQL sequence terms). This differs from
  HydraDB's in-process range-of-depths workload. At each depth the client
  validates the entire sorted multiset against generated IDs on six
  requests. Only the first one-hop call is the first read after restart.
  The following five requests per depth measure repetitions on the same
  connection pool. HydraDB streams typed NDJSON. The other two serve
  SPARQL Results JSON.
* Request latency spans HTTP execution through the last response byte.
  Validation is outside individual latency but inside the reported phase
  window. Write timings use the whole group, including thread startup and
  receipt checks. Inputs are prepared before timing. CPU ticks and RSS
  come from Linux procfs over each group. RSS is sampled about every 10 ms.
  The first PID is the database and the second, if present, is RustFS.
  The combined peak uses simultaneous samples. Storage is allocated bytes
  after normal shutdown, including RustFS metadata on object storage.
  These checks do not establish identical crash or power-loss guarantees.

## Direct-edge control

For a single hop the default traversal uses `[:FOLLOWS*1..1]`. HydraDB
can also run a plain directed edge match, `[:FOLLOWS]`. The following
controls issue the direct form first, then the quantified form on the same
freshly populated database. Both requests must return every expected ID.
The one-hop SPARQL case already uses one predicate. The SPARQL control reads the direct predicate once per request. The order of queries
can favor the second form.

```sh
bash graph-http.sh sg rustfs direct 256 1024
bash graph-http.sh sg rustfs direct 10000 1000
bash graph-http.sh hydra rustfs direct 256 1024
bash graph-http.sh hydra rustfs direct 10000 1000
```
