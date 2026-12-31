# Continuous engine benchmarks

[Engine benchmarks](../../.github/workflows/engine.yml) compares two release
servers on the same runner. The suite runs synthetic HTTP requests against
disposable stores. It also exercises the maintenance CLI. It needs no private
fixture, cloud credentials, shared bucket or production endpoint.

## Reading a result

Start with the job summary. Each row is one operation and phase. Times are
medians for the base and candidate in milliseconds. The other columns show
the candidate's median application RSS, application CPU time, allocated
storage and S3 GET / PUT counts. The result column names any metrics outside
tolerance. A dash means a metric was unavailable.

Download the `engine-<sha>-<attempt>` artifact for both sides of every pair.
It contains the revisions, profile and one JSONL file per configuration.
The first record lists both binary digests, server flags, sizes, operation names
and run parameters. Subsequent records have a case, phase, pair number, side and
sample. Files are flushed after every record and retained for up to 90 days.

| Trigger | Default fixture size | Coverage |
| --- | ---: | --- |
| Every pull request, merge group, push to `check/**` | 128 | All 60 cases on both stores. Five pairs on disk and three on RustFS with 25 ms per storage request |
| Push to main | 1,024 | PR coverage plus larger concurrency tests on disk and RustFS, 20 MiB streams on disk and rolling history |
| Monday through Saturday at 02:17 UTC | 4,096 | All 60 cases on disk, RustFS and MinIO, strategy sweeps, injected delays and layout probes |
| Sunday at 02:17 UTC | 16,384 | Nightly coverage plus larger layouts, longer concurrency runs and an independent LUBM job |

Each PR runs 360 RustFS trials (60 cases × 3 pairs × 2 builds) on one
disposable RustFS process. Every trial gets a new bucket, prefix and working
directory. The RustFS step still runs if the disk comparison fails after a
successful build.
Manual runs expose all four profiles. Fixture size controls the number of
subjects for scalable requests. Fixed-size cases keep their own sizes.
The PR base supplies the driver, workload and thresholds after the initial
bootstrap. Main uses the preceding revision. A scheduled run on the default
branch uses its first parent. The driver alternates base first and candidate
first between pairs, using a fresh database for each side of each case.

On pushes to main, [the history collector](ci-history.mjs) looks for a previous
push artifact from this repository. It keeps up to 180 main observations,
including CPU, RSS, disk and I/O. It shows latency against the preceding run,
the most recent observation at least 30 days old, the latest version tag if
measured and the best earlier value under the same configuration. Historical
timings span different hosts and are informational. A missing artifact starts
a new series. Increment the JSONL schema when changing workload semantics.

## Coverage

| Group | Cases |
| --- | --- |
| `insert` | One triple, 32 triples, bulk, 100 graphs, duplicate data, 60 KiB literal |
| `update` | Subject equality filter, selective WHERE, full rewrite, move across graphs |
| `delete` | DELETE DATA, DELETE WHERE, CLEAR and DROP with empty graph identity checks |
| `select` | S, P, O, SP and PO lookups, full scan and ordered LIMIT |
| `join` | Star, chain, cycle, OPTIONAL, UNION with duplicates and a cross-graph join |
| `aggregate` | COUNT, DISTINCT, GROUP BY and ORDER BY |
| `named` | Fixed GRAPH, variable GRAPH, FROM and FROM NAMED |
| `tx` | Atomic batch, retry, conflicting receipt and reading an earlier change in the same transaction |
| `workflow` | The same 12 synthetic inserts in 12 serial HTTP requests and in one atomic batch |
| `concurrent` | Readers, disjoint graphs, one hot graph, 90/10 and 50/50 reads/writes, counter updates, independent servers writing new graphs |
| `multi` | Multiple server processes sharing one store. Readers, persistent graph assignment per process, a contended graph, 90/10 and 50/50 mixes |
| `maintenance` | Compaction, garbage collection, guarded restore and historical read |
| `stream` | N-Quads upload and complete SELECT download |
| `layout` | Selective GRAPH lookup after independent graph cardinality checks |

The [case generator](src/suite/cases.rs) defines all requests and expected
RDF bindings. It checks the entire result multiset, including unbound values,
duplicates and explicit ordering where requested. Successful writes must return
the expected receipt keys and exactly one valid receipt header. The driver
checks contiguous numbered versions on disk. On S3 it also accepts unique
high-bit delta IDs and graph-local stream ordinals. Retries must match the
original receipt, including its kind. For unnumbered S3 writes the maintenance
fixture explicitly bookmarks each historical snapshot during setup.
Readback uses a fresh
process after the measured servers close. Retry, conflict, compaction and GC
have additional assertions. An incorrect response, exhausted retry, failed
worker or failed cleanup always fails the run, including with `--observe`.

Concurrent requests run in synchronized waves. In `multi/owners` the driver
routes a graph to a fixed process throughout the trial. This tests the access
pattern even on servers with no ownership feature. In mixed trials readers
query a stable default graph while writers append to named graphs. The final
named graphs are verified. These are throughput and correctness probes, not a
proof of isolation under arbitrary process crashes.

## Storage and strategies

[The CI matrix](ci.sh) selects representative combinations to keep PRs small.
Normal runs use server defaults. Nightly disk runs compare cache budgets of
0, 16, 32, 64 and 256 MiB for immutable RDF ranges. Other arms cover
`no-reuse`, `singleflight`, `no-optimizations`, `no-io-joins`, `serial`,
`independent` and `no-write-cache`. Each arm compares revisions under identical
flags. The nightly and weekly summaries also compare each candidate strategy
with the same revision's defaults in [matched cohorts](ci-strategies.mjs).
The matching keys include the binary digest, storage, delay, operation, phase,
data layout and load parameters. The artifact includes `strategies.json` with
the medians and source filenames. A missing reference or ambiguous match fails
the comparison.

### Storage lifetime

The engine job starts one RustFS process for its regular suite groups. It
creates a private TLS authority and credentials once. The runner keeps the
process alive between trials to avoid repeated startup and shutdown costs.
Every side of every pair still opens a new s3graph process, a separate working
directory for local files such as the WAL and a new request observer. Readers
and writers inside a multi-process trial intentionally share that trial's data.

Before each trial the runner verifies an empty, randomly named bucket.
After verification it lists the bucket, rejects unexpected keys, deletes the
trial's objects, checks for an empty listing and deletes the bucket. A failed
cleanup aborts the job. The runner rejects duplicate bucket names and multiple
RustFS starts in shared mode. It stops its own process when the job finishes.
The Actions summary reports storage process starts, cleaned buckets and total
elapsed time including setup and teardown.

The JSONL header records `storage_lifetime` as `job` or `trial`. History and
strategy comparisons keep these populations separate. Scheduled jobs also
run a small isolated RustFS control for bulk insert, streaming and concurrent
graph writes. The MinIO and weekly LUBM reference jobs retain their previous
storage lifetimes.

RustFS and MinIO run on ephemeral loopback ports.
The [local observer](s3-observer.mjs) counts requests without recording keys,
headers or RDF. It adds 0, 5, 25 or 100 ms per forwarded request
during measurement. These are controlled delays on a local object store.
The observer adds its own overhead. No paid or external object store is used.

Additional S3 modes are probed from both binaries' `serve --help`.
The matrix records skips for unavailable features. It recognizes inline HEAD,
packed checkpoint, delta objects, graph log, graph writers and local or async
WAL. It avoids a multi-process run with single-publisher modes. WAL request
latency ends at acknowledgement. An explicit flush must then report no backlog
or errors. Its time is recorded separately in `wal_flush_us`. A local or async
acknowledgement has different durability from a remote commit.

Layout probes vary independently of fixture size.

| Layout | Triples | Graphs | Uploads |
| --- | ---: | ---: | ---: |
| tiny | 1,000 | 1 | 1 |
| small | 100,000 | 1 | 1 |
| fragmented | 100,000 | 10,000 | 1 |
| medium and deterministic Zipf | 1,000,000 | 100 | 10 |
| large | 10,000,000 | 1,000 | 100 |
| history | 1,000,000 | 1 | 1,000 |

The weekly [reference job](ci-reference.sh) generates public LUBM(1) and
LUBM(10) data, checks 14 oracle answers per scale and runs three HTTP rounds
each on disk-backed s3graph, Oxigraph and Blazegraph. Separate samples cover
stock, adaptive and hypergraph planning, then four interleaved pairs with
section filters off and on over RustFS. The `lubm-*` artifact contains these
measurements. Open `overview-1.html` or `overview-10.html` in the downloaded
artifact to compare HTTP and planner runs. Each scale has its own summary and
a separate RustFS filter trace. The [large named-graph test](JURIJ.md) remains a separate check.

## Timing, resources and thresholds

The per-operation timer excludes data generation, server startup, seeding and readback.
`first` is a query against a newly opened server. `repeat` reuses the same
server and connection. The host page cache is never cleared. Write timings
include client retries. Maintenance CLI timing includes process startup.
HTTP samples contain elapsed time, requests per second, per-request p50, p95
and p99, and median time to first response body byte for SELECT. A percentile
from a single request is that request's own time. The driver collects complete
bodies to check answers and is excluded from server memory.

Resources include RSS at start and end, peak sampled RSS, CPU time, disk I/O
and macOS physical footprint. Sampling every 10 ms can miss brief peaks.
`servers` aggregates multiple engine processes at each sampling instant.
`combined` also includes object storage. The proxy and client are excluded.
Short CLI runs report timing and storage without process samples. Disk metrics
cover logical and allocated bytes after the trial. S3 inventory covers payloads.

When `storage_lifetime` is `job`, RustFS memory includes retained cache and
allocator state from earlier cases. Use the isolated control to measure fresh
storage RSS. Shared trials measure the active bucket directory
(`disk.scope = "bucket"`), excluding global RustFS metadata and delayed
reclamation. Isolated runs measure the full storage directory. Compare payload
bytes from `disk.s3.payload` across modes.

The `io` object contains server counter deltas. The `wire` object reports HTTP
methods, LIST separately, and body bytes during measurement including WAL
flush. Background work outside this interval can add more requests. Ratios
divide the transferred body bytes by the request or response body size.

For the default disk suite, a regression must cross **both** thresholds in the
medians and in at least five sevenths of individual pairs, meaning four out
of five on PRs.

| Metric | Relative increase | Absolute increase |
| --- | ---: | ---: |
| Elapsed time | 15% | 5 ms |
| Application peak RSS | 10% | 8 MiB |
| Allocated disk | 10% | 256 KiB |
| RDF reads, GET or PUT | 10% | 2 requests |

S3 and extended runs use `--observe` while collecting host variance. They flag
performance changes in the summary and enforce correctness. The workflow
defines a GitHub check. Requiring that check for merge is a repository setting.

## Run locally

Use a source checkout with Rust, a C toolchain, Node.js and OpenSSL. Build the
release driver and run a self-comparison before comparing another revision.
Every output path must be new.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --release --bin s3graph
cargo build --locked --release --manifest-path benches/native/Cargo.toml --bin bench-run
dir=$(mktemp -d)
cp target/release/s3graph "$dir/base"
target/release/bench-run suite --base "$dir/base" --candidate target/release/s3graph \
  --samples "$dir/disk.jsonl"
```

To compare storage lifetimes, supply a local RustFS executable and run these
commands sequentially. Both use the PR profile with all 60 cases. The printed
wall time includes the entire runner invocation after argument parsing. To
include shell startup, use the shell's `time` command.

```sh
set -- --base "$dir/base" --candidate target/release/s3graph \
  --storage rustfs --s3-bin /path/to/rustfs --latency-ms 25 --rounds 3 --observe
target/release/bench-run suite "$@" --samples "$dir/fresh.jsonl"
target/release/bench-run rustfs-job -- "$@" --samples "$dir/shared.jsonl"
```

For multiple groups in a single RustFS process, append `--` followed by another
complete set of suite arguments using the same executable and a new output path.
Use `suite` with `--storage minio --s3-bin /path/to/minio` for MinIO. Select a full group
or a comma-separated list of case names with `--operation`. An odd number of
pairs is required. For a quick functional check use `--observe --rounds 1`.
