# HTTP benchmarks

The [Rust runner](../native/README.md) launches fresh loopback servers,
uses persistent HTTP/1.1 connections, consumes the full responses and
verifies typed RDF bindings outside the timers. The Oxigraph control uses
the Rust API directly, a persistent RocksDB store and streaming SELECT
serialization. The [Blazegraph adapter](BlazeHttp.java) runs as a separate
JVM. Historical [HTTP evidence](../../evidence/http-full/README.md) used
PyOxigraph and different client code. Its [original replication instructions](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/full/README.md)
remain pinned with that code.

## Reproduce

Use a quiet machine and a new output directory. The default engine is s3graph
on disk. Add `--engines disk,oxigraph,blazegraph` after building the controls.
Set BLAZE_JAR to the [pinned jar](../lubm/README.md#prerequisites) with a
JDK 21 on PATH. For RustFS, provide a local executable and openssl.
RustFS runs on a separate ephemeral HTTPS port with a fresh data directory,
certificate, account and bucket. The runner checks the inventory and removes
its objects and bucket before stopping the child. Never point this harness at
a shared database. The HTTP path accepts no external S3 endpoint.

```sh
export CARGO_TARGET_DIR="$PWD/target"
export BENCH_RUN="$PWD/target/release/bench-run"
sh benches/native/build.sh --oxigraph
mkdir -p work
out=$(mktemp -d "$PWD/work/http.XXXXXXXX")
"$BENCH_RUN" run smoke "$out/smoke.jsonl" --engines disk,oxigraph,blazegraph
"$BENCH_RUN" run counter "$out/count.jsonl" --clients 1,8 --operations 136 \
  --engines rustfs,oxigraph-serial,blazegraph --rustfs "$RUSTFS_BIN"
"$BENCH_RUN" run race "$out/race.jsonl" --engines rustfs --rustfs "$RUSTFS_BIN"
"$BENCH_RUN" report "$out"/*.jsonl --html "$out/summary.html" > "$out/medians.json"
```

The counter is a dependent DELETE/INSERT WHERE. The unlocked `oxigraph`
arm tests its own scheduling. `oxigraph-serial` wraps updates in a mutex.
A wrong final value invalidates a trial. `--trace` on the counter records
individual increments sequentially. The race requires competing publications
by two s3graph servers, four clients per server, 32 changes and receipt
replays after restart without another HEAD write.

The private agents input is the 136 ordered .ru requests from the
[overlap experiment](../../OVERLAP.md). The runner verifies their aggregate
digest and puts a barrier on both sides of each DELETE. The DKG input is
the [544 snapshot directory](../../DKG_GET.md#reproduction). No credentials,
private files or request data are included. Use the [LUBM recipe](../lubm/README.md)
to generate the other fixtures.

```sh
"$BENCH_RUN" run writes "$out/writes.jsonl" --inputs "$INPUTS" --engines rustfs \
  --rustfs "$RUSTFS_BIN" --groups 0,1,8 --profiles tree,segment,ram --clients 1,2,4,8 --rounds 3
"$BENCH_RUN" run agents "$out/reads.jsonl" --inputs "$INPUTS" \
  --engines rustfs,oxigraph,blazegraph --rustfs "$RUSTFS_BIN"
"$BENCH_RUN" run lubm "$out/lubm.jsonl" --lubm "$LUBM" --engines disk,oxigraph,blazegraph
"$BENCH_RUN" run scale "$out/scale.jsonl" --dkg "$DKG_INPUT" \
  --engines rustfs,oxigraph,blazegraph --rustfs "$RUSTFS_BIN"
```

`writes` times replay and verifies the full graph after reopening. `agents`
also runs the graph count, counts by predicate and type projection.
`scale` covers the 804-row base request, 80,400 distinct triples in one or
100 graphs, 100 replicas of one graph and long literals. Restrict with
`--cases base,single,split,replicas,large`. It checks the request digest
and export, name and aggregate answers on both passes.

## Measurement boundaries

Request time includes the HTTP body, retries and full response. Throughput
uses the batch wall clock. p50, p95 and p99 use the nearest rank within
each batch. Medians in reports are across trials. An engine restart clears
its process cache. The local object server and OS page cache can remain warm.
Oxigraph parses SPARQL Update from a full UTF-8 string. Its N-Quads loader
consumes frames on demand. SELECT uses a 64 KiB writer with two queued chunks.
The Rust client retains responses for validation. The resource totals exclude
the client, compilation, fixture preparation and result verification.

## CPU, memory and storage

The runner records per-process CPU and disk I/O deltas plus RSS at the
start, every 10 ms and at the end. Short peaks can be missed. Combined RSS
uses simultaneous samples from the database and RustFS. macOS also records
physical footprint. Linux uses sysinfo with platform-specific counter
granularity. Disk inventories after close and reopen separate file length,
allocated blocks, S3 payload and RocksDB SST/log allocation. `--optimize`
runs an explicit Oxigraph optimize and verifies the same queries again.
Raw JSONL keeps this phase separate. Allocation can include shared blocks.

## Exact-range cache simulation

```sh
"$BENCH_RUN" ranges evidence/http-full/ranges.jsonl.gz --mib 0,1,4,8,16,32,64
```

For a new capture use [ranges.patch](ranges.patch) on a disposable build,
pass that server with `--s3graph`, add `--trace` to a RustFS agents or
LUBM run, redirect stderr to a local file, and pass that file to `ranges`.
The simulation charges 128 bytes per range in addition to its payload.
These are modeled misses, separate from measured GETs.

## Independent HTTP read controls

```sh
"$BENCH_RUN" run fanout "$out/fanout.jsonl" --engines rustfs --rustfs "$RUSTFS_BIN" \
  --clients 1,8 --profiles base,cache,flight,pool,lean,transport --rounds 3
```

Use the same controls with `agents` and `lubm`. Multiple clients issue the
same count or Q8 concurrently. A single client runs the full query set.
Profiles select a 16 MiB range cache, singleflight, shared prefetch pool or
reduced diagnostics. `transport` enables all four. These six profiles
explicitly disable indexed counts, compact deduplication and decoded caching.
`default` leaves the current reader defaults in effect. Each arm gets a
fresh store. The order rotates across rounds. This differs from historical
experiments that reused one store across multiple configurations.

## Read memory experiment

```sh
"$BENCH_RUN" run agents "$out/memory.jsonl" --inputs "$INPUTS" --clients 1,8 \
  --profiles memory-base,count,compact,decoded,budget,all --server-arg=--query-timeout-ms=150000
"$BENCH_RUN" run agents "$out/workspace.jsonl" --inputs "$INPUTS" --clients 8 --scan \
  --profiles workspace-0,workspace-128,workspace-256,workspace-512
"$BENCH_RUN" run spill "$out/spill.jsonl"
"$BENCH_RUN" run lubm "$out/cache.jsonl" --lubm "$LUBM10" --warm 1 --clients 1,8 \
  --profiles cache-only-32,cache-only-8,cache-only-0
```

The memory profiles share the four transport switches. The isolated controls
are indexed counts, compact deduplication, a 32 MiB decoded cache, and a
128 MiB workspace. The workspace sweep forces a scan with COUNT(?s).
`spill` keeps two overlapping sections, bypasses indexed counts, and checks
250,001 distinct matches, spill counters and reservations. A workspace
budget constrains managed query allocations only. For RustFS add
`--engines rustfs --rustfs "$RUSTFS_BIN"`.

## Live-process comparison with Oxigraph

```sh
"$BENCH_RUN" run lifecycle "$out/lifecycle.jsonl" --inputs "$INPUTS" \
  --dkg "$DKG_INPUT" --lubm "$LUBM10" --engines rustfs,oxigraph \
  --rustfs "$RUSTFS_BIN" --rounds 2 --idle
"$BENCH_RUN" run updates "$out/updates.jsonl" --engines disk,oxigraph
```

The numbered sequence covers agents (1–10), LUBM(10) (11–25), five
INSERT/export pairs (26–35) and synthetic mutations and queries (36–50).
Cases 102, 106 and 119 check restarts. `--idle` samples the live agents
process after 1, 5, 15 and 30 seconds. `updates` runs 36–50 independently
without external input. For multiple builds, keep one result file per binary
and compare separate summaries. The runner checks reference bindings
including multiplicity and unbound values.

## HTTP upload memory

```sh
"$BENCH_RUN" run uploads "$out/uploads.jsonl" --engines rustfs,oxigraph \
  --dkg "$DKG_INPUT" --rustfs "$RUSTFS_BIN"
```

Eight clients each send the long-literal request to a different named
graph. The driver exports every graph after the timed batch and verifies
its bindings against the original fixture after mapping the graph name back.
Allow memory for client payloads and verification, in addition to the
measured server processes.
