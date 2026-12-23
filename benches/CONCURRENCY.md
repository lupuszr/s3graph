# Concurrent clients

This Rust benchmark ports Blazegraph's [quad operation mix](https://github.com/blazegraph/database/blob/master/bigdata-sails-test/src/test/java/com/bigdata/rdf/sail/webapp/StressTestConcurrentRestApiRequests.java#L433-L532)
and [client profiles](https://github.com/blazegraph/database/blob/master/bigdata-sails-test/src/test/java/com/bigdata/rdf/sail/webapp/StressTestConcurrentRestApiRequests.java#L555-L623)
to the s3graph transaction and query APIs. Each client draws both reads and
writes. Each namespace is a separate database with its own HEAD, default
graph and named graphs. The benchmark exercises native clients in one
process. HTTP SPARQL parsing, Java futures and Blazegraph server performance
are outside its scope.

## Run

```sh
cargo test --locked --test concurrency
cargo bench --locked --bench concurrency -- smoke
cargo bench --locked --bench concurrency -- smoke --backend minio
cargo bench --locked --bench concurrency -- smoke --backend rustfs
cargo bench --locked --bench concurrency -- 24h --backend minio --trials 0 >run.jsonl 2>run.log
```

Choose one backend per run. Disk uses disposable directories. For S3, use
the [private environment setup](README.md#local-minio-matrix) and an
unversioned local bucket. MinIO requires `https://127.0.0.1:9000` with
`S3GRAPH_RUSTFS` unset. RustFS requires `S3GRAPH_RUSTFS=1` and HTTPS on
127.0.0.1 with a separate port of at least 1024. The runner checks the
endpoint before any request. Each namespace uses a fresh 128-bit nonce
under `bench/rfc226/<nonce>/s3graph/`. It checks for an empty prefix before
use, refuses unexpected keys during deletion and verifies an empty listing
after cleanup. Keep stderr private for recovery.

| Profile | Time limit | Trial cap | Cancellation interval |
| --- | ---: | ---: | ---: |
| `smoke` | 10 s | 4,000 | 1 s |
| `10m` | 10 min | 1,048,576 | 5 s |
| `2h` | 2 h | 1,048,576 | 5 s |
| `24h` | 24 h | 1,048,576 | 5 s |

The first limit reached stops new trials. Use `--trials 0` for the full
duration. Verification and cleanup take additional time. Defaults are
`--clients 16 --namespaces 20 --seed 226 --report-secs 60 --rss-mib 256`.
The namespace count is a floor. Creation can outpace destruction, so a
long run can accumulate many databases and objects. Reserve space for
data and logs. Use `--seconds` or `--cancel-ms` to override the clock.
Zero disables scheduled cancellation for the latter option. A seed fixes
the operation and data generator per trial. Thread scheduling, the live
namespace set and conflict order vary.

## Workload

| Operation | Weight per operation | Native behavior |
| --- | ---: | --- |
| SELECT, ASK, CONSTRUCT | 100 | Count, test or return FOAF names with union reads |
| Load | 100 | Insert the 11 statements of the [TriG fixture](https://github.com/blazegraph/database/blob/master/bigdata-sails-test/src/test/java/com/bigdata/rdf/sail/webapp/dataset-update.trig) in one transaction |
| CopyDefault, CopyNamed | 100 | Copy names to RDFS labels in the default graph or their original named graph using INSERT WHERE |
| Insert1k, Delete1k | 20 | Insert 1,000 generated triples or select up to 1,000 quads for deletion |
| Insert10k, Delete10k | 1 | Use a batch size of 10,000 |
| DropAll | 1 | Execute DROP ALL on one database |
| Describe, Create, Properties, Destroy | 5, 3, 20, 1 respectively | Check the registry, add a database, read the snapshot graph count or retire an idle database above the floor |

The 15 weights sum to 672. Bulk inserts use three UUID-based IRIs per
triple in the default graph. The original [quad delete](https://github.com/blazegraph/database/blob/master/bigdata-sails-test/src/test/java/com/bigdata/rdf/sail/webapp/StressTestConcurrentRestApiRequests.java#L1582-L1621)
selects from named graphs, then submits a separate deletion. This fixture
has at most nine named quads, including derived labels. A Delete10k
operation can therefore remove zero to nine quads. The two steps can race
with other writers. The report distinguishes selected targets from quads
still present at commit. Registry and properties checks stand in for
Blazegraph's repository administration calls.

## Correctness and interruption

Ordinary writers and readers share access to a namespace. A stale
transaction is retried with its request ID and the same input. INSERT
WHERE is evaluated again. Every successful publication must have one
unique, contiguous version. Reads are checked against their pinned
version, even if another thread completed a newer write first.

At 128 recorded events per namespace, the next successful client takes
exclusive access there and replays the journal in version order. The
model checks query results, named quads and graph existence exactly.
For the default graph it checks the row count and XOR of per-triple
SHA-256 digests. This probabilistic check keeps model storage independent
of bulk data size. After writes, maintenance compacts the database, runs
GC keeping two versions and reads back both snapshots. Other namespaces
continue running. Every retired database gets a final verification and
pin check. A mismatch, unexpected error, leaked pin, missing trial,
incomplete cleanup or exceeded RSS budget fails the run.

The [local GC regression](../src/tx/backend.rs) holds a duplicate file
descriptor across lease destruction. GC must refuse access while a second
reader is active and succeed once both leases are gone.

The controller selects an active trial at each interval. Cancellation is
cooperative during data generation, query consumption and before commit.
An in-flight publication can finish successfully. On Unix, SIGINT or
SIGTERM stops scheduling, drains clients, checks and cleans the databases,
then exits with failure. A hard kill can leave prefixes behind. Use the
logged nonces to inspect only that run's prefixes. Crash injection around
HEAD publication belongs to the separate transaction tests.

## Output

Stdout is JSONL with a configuration record, cumulative progress and a
final report. Check exit status and `verified`. Progress can lag during
validation. The final report separates timed work from `finalization_ms`.

- `ok` includes successful administrative no-ops. `destroyed` counts actual
  removals. Each operation records completions and cumulative microseconds,
  including retries and any checkpoint work on the calling client.
- `interrupt_requests` counts cancellation attempts that found a ticket.
  `interrupted` counts accepted cancellations and `unfinished` counts other
  stops such as a deadline. Successful runs account for all `launched` trials.
- `cas_conflicts` includes conflicts resolved inside commit.
  `transaction_retries` counts conflicts returned to the client.
  `deleted_quads` counts DELETE effects at replay and excludes DROP ALL.
- `db_*` covers database I/O including maintenance and validation. Direct
  administrative inventory and cleanup requests are excluded.
  `objects_at_retirement` and `bytes_at_retirement` sum pre-cleanup inventories.
- Peak RSS uses getrusage for the Rust process. The budget is a watchdog
  and can be overshot. Use `--rss-mib 0` to disable it. Peak physical
  footprint is available on macOS. Server memory is separate.

## Verification on 2026-12-23

The [recorded runs](../evidence/concurrency-smoke.jsonl) include the
configuration, progress and final report for each case. These are short
functional checks on a Mac. They do not establish 24-hour stability.

- The three `smoke` runs on disk, loopback MinIO and loopback RustFS
  covered all 15 operation types in aggregate. Of 3,248 launched trials,
  3,215 completed, 13 accepted cancellation and 20 stopped at the deadline.
  There were 581 publication conflicts, 405 client retries and no incorrect
  answers or unaccounted trials. All 73 namespaces were cleaned.
- The `single-catalog` disk run used the command below to force contention.
  All 300 trials completed with 382 publication conflicts and two maintenance
  checks including reads of the retained version.
- Two negative controls deliberately produced `verified=false`. Sending
  SIGINT after 1.8 seconds on MinIO with four clients, two namespaces
  and one-second reporting cleaned both prefixes. The disk watchdog
  control used two clients, one namespace and `--rss-mib 1` to force a
  budget failure. Both commands returned a nonzero exit status.

```sh
cargo bench --locked --bench concurrency -- 24h --seconds 60 --trials 300 --clients 4 --namespaces 1 --cancel-ms 0
```
