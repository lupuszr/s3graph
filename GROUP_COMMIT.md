# Group commit over local RustFS

[HTTP scheduling](HTTP.md#group-commit) · [Rust API](TRANSACTIONS.md#group-commit) ·
[Runner](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/overlap_concurrency.py) · [Summary](evidence/group-commit/summary.json)

## Paired B+ tree results

**At eight clients group commit delivered 4.76× the throughput of
independent writers.** The median time to confirm 136 transactions fell
from 28.92 to 6.08 seconds. All clients target the same graph.

| Clients | Independent tx/s (range) | Group limit 8 tx/s (range) | Ratio | Independent p95 | Group p95 |
|---:|---:|---:|---:|---:|---:|
| 1 | 7.84 (5.53–9.94) | 8.18 (5.93–9.89) | 1.04× | 256 ms | 228 ms |
| 2 | 4.85 (4.18–7.23) | 13.54 (8.06–14.89) | 2.79× | 1,747 ms | 244 ms |
| 4 | 5.44 (4.84–5.93) | 19.35 (15.57–20.12) | 3.55× | 2,548 ms | 411 ms |
| 8 | 4.70 (4.62–5.18) | 22.38 (20.12–23.26) | 4.76× | 5,038 ms | 662 ms |

The one-client ranges overlap substantially. Both paths published 136
times and had identical median GET and PUT counts there. This sample does
not establish a single-client latency improvement. With two or more
clients every grouped run beat the fastest independent run at that client
count. The results include time spent waiting for other group members.

### Where the gain comes from

Eight clients, same workload. A single publisher with a limit of one
removes local CAS competition. Raising its limit to eight also amortizes
the pin and HEAD operations, keeps verified pages across updates and
allows concurrent INSERT DATA parsing.

| Per trial | Independent | Queue, limit 1 | Queue, limit 8 |
|---|---:|---:|---:|
| Confirmed transactions/s | 4.70 | 9.91 | 22.38 |
| p50, ms | 666 | 725 | 269 |
| p95, ms | 5,038 | 1,187 | 662 |
| CAS conflicts | 465 | 0 | 0 |
| Re-evaluations | 409 | 0 | 0 |
| Conditional HEAD attempts | 601 | 136 | 21 |
| Successful publications | 136 | 136 | 21 |
| GET | 4,925 | 992 | 617 |
| PUT | 2,203 | 493 | 264 |
| DELETE | 548 | 136 | 21 |
| s3graph CPU, s | 14.90 | 3.33 | 3.18 |
| RustFS CPU, s | 8.07 | 1.97 | 0.79 |
| s3graph sampled peak RSS, MiB | 156.0 | 158.0 | 134.6 |
| RustFS sampled peak RSS, MiB | 207.5 | 160.2 | 157.3 |
| Active RDF, MB | 3.31 | 3.31 | 3.31 |
| Stored before GC, MB | 38.10 | 8.66 | 8.58 |

The queue control gave 2.11× the independent throughput. Groups of up
to eight gave another 2.26× over queueing alone. Relative to independent
writers they reduced GETs by 87.5% and PUTs by 88.0%. The median of 21
publications is the minimum for the four waves plus three separate
deletes. All 136 logical versions and receipts remain available. Failed
independent attempts can leave unreachable objects until GC, explaining
why stored bytes diverge much more than active RDF bytes.

### Other membership strategies

Median tx/s with up to eight updates per publication. All three modes
use the same publication algorithm. The 64 MiB RAM filter had a slightly
higher median at eight clients but needed 375 more GETs and 27.2 MiB more sampled
peak s3graph RSS. Its throughput range overlapped the tree's.

| Mode | 1 client | 2 clients | 4 clients | 8 clients | GET at 8 | s3graph RSS at 8, MiB |
|---|---:|---:|---:|---:|---:|---:|
| B+ tree | 8.18 | 13.54 | 19.35 | 22.38 | 617 | 134.6 |
| RAM filter | 9.87 | 14.72 | 18.39 | 23.08 | 992 | 161.8 |
| Whole segments | 8.01 | 10.45 | 14.47 | 16.27 | 4,817 | 133.9 |

At eight clients the earlier independent-writer medians were 4.24 tx/s
for RAM and 6.17 for whole segments. Those controls were collected in a
different session. Use the paired table above to assess the default index.

## Correctness

The 51 timed trials confirmed 6,936 transactions and matched the reference
graph every time. All 36 runs with a group limit of eight and all three
single-entry queue runs recorded zero conflicts and zero retries. The
12 independent controls recorded 2,552 CAS losses, 2,305 server
re-evaluations and 16 HTTP 409 responses, each followed by a retry with the
same key. The driver removed 16,346 objects and verified every prefix empty.
Across all filters the grouped runs published 136, 70, 37 and 21 times for
1, 2, 4 and 8 clients respectively.

### Two independent publishers

[Race driver](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/group_race.py) · [Raw counters and version receipts](evidence/group-commit/race.json)

A separate correctness test ran two s3graph HTTP processes sharing one
private RustFS prefix, each with four clients and a group limit of four.
After one seed, 32 concurrent DELETE/INSERT WHERE increments produced
versions 2 through 33 and exactly one counter with value 32. Four of 13
conditional HEAD writes lost a race. The servers re-evaluated 16 requests.
All updates succeeded without a client retry. A third process reopened
the database and replayed all 32 keys. Every receipt had its original
version and there were zero additional HEAD writes. The driver deleted
99 objects and verified the prefix empty. This test checks correctness
under contention across processes. It is separate from the timing series.

## Method

The server now defaults to groups of up to eight updates. The replay driver
passes each limit explicitly, including `--group-commit 0` for the independent
control and `--group-commit 1` for the single-entry queue.

The [captured graph and request schedule](OVERLAP_CONCURRENCY.md#workload)
are unchanged. Each trial starts a new HTTP server and disposable RustFS
1.1.0 over loopback HTTPS. A single named graph, one HEAD and 136 stable
keys are shared by 1, 2, 4 or 8 closed-loop HTTP clients. A trial submits
310,454,572 bytes of SPARQL, including 1,833,886 candidate insert rows.
Insert waves of 20, 10, 56 and 47 requests are separated by three individual
deletes. Graph verification and cleanup take place after timing.

- [Paired B+ tree trials](evidence/group-commit/tree.jsonl.gz) use the same
  release binary for independent writers and groups of up to eight.
  Each configuration runs three times. The second round reverses both
  the order of client counts and which writer runs first.
- [Queue control](evidence/group-commit/serial.jsonl.gz) runs three times
  with eight clients and a group limit of one. It removes local writer
  competition but still publishes every version separately. This is a
  separate series and the time difference includes parallel parsing and
  reuse of verified page buffers within larger groups.
- [Other filters](evidence/group-commit/filters.jsonl.gz) repeat the grouped
  workloads with a 64 MiB RAM filter or segment-only reuse. For these two
  modes the independent-writer comparison comes from the
  [earlier run](evidence/overlap-concurrency/summary.json). Only the B+
  comparison has a fresh paired control.
- Each successful new operation has a distinct version. Reopening in
  another process must return exactly 203,882 unique rows and the
  [original sorted digest](MEMBERSHIP.md#controls-and-result-validation).
  Every run also checks receipt versions 1–136, the delete boundaries,
  actual peak client concurrency, server counters and an empty prefix
  after cleanup. Failed trials abort the driver.

Throughput counts logical transactions per wall second, including retries
and the three delete barriers. Latencies include upload and all attempts
through acknowledgment. Figures are medians of three per-run values.
Percentiles use nearest rank. Speedups divide the two medians. Counters
cover the 136 updates, excluding setup, verification and cleanup. HEAD PUT
attempts are a subset of all PUTs. RSS is sampled separately for each
process every 50 ms and can miss shorter peaks. CPU includes user and
system time. MB is decimal and MiB is binary.

All timed runs used an Apple M3, macOS 15.5, Rust 1.93.0 and a single
local storage process. OS caches were left intact. The results describe
overlapping writes to one database. They do not predict performance over
a WAN, durability across nodes or a production arrival rate.

## Reproduction

Use the [private capture and RustFS archive](MEMBERSHIP.md#reproduction).
The [Rust driver](benches/native/README.md) requires OpenSSL on PATH.
It generates a private CA, temporary credentials, a fresh bucket and a
random prefix for each trial. No pre-existing service is used.

```sh
set -eu
umask 077
sh benches/native/build.sh
out=$(mktemp -d work/group.XXXXXXXX)
runner="$PWD/target/release/bench-run"
measure() {
    file=$1
    shift
    "$runner" run writes "$out/$file.jsonl" --inputs work/inputs \
        --engines rustfs --rustfs "$RUSTFS_BIN" --rounds 3 "$@"
}
measure tree --profiles tree --clients 8,4,2,1 --groups 8,0
measure serial --profiles tree --clients 8 --groups 1
measure filters --profiles ram,segment --groups 8 --clients 1,2,4,8
"$runner" run race "$out/race.jsonl" --engines rustfs --rustfs "$RUSTFS_BIN"
"$runner" report "$out"/*.jsonl --html "$out/summary.html"
```

Use the [original report code](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches)
for the archived gzip files.
