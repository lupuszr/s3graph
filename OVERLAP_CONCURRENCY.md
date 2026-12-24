# Concurrent writes to one graph over HTTP

[Single writer through the Rust API](MEMBERSHIP.md) ·
[Replay](benches/overlap_concurrency.py) ·
[Raw trials](evidence/overlap-concurrency/rustfs.jsonl.gz) ·
[Summary](evidence/overlap-concurrency/summary.json)

## Results on a single local RustFS instance

**One client gave the highest median throughput with the default B+ tree.**
Moving from one to eight clients reduced throughput by 50.8% and raised p95
from 145 ms to 5.48 s. The one-client tree trials varied from 6.60 to
10.07 tx/s. Even the fastest eight-client run reached only 5.17 tx/s.
The tree and RAM filter had overlapping ranges for one and two clients.
At eight clients the tree was faster than the RAM filter but slower than
whole-segment reuse. This measures one highly overlapping graph sharing
one HEAD. Independent databases, remote S3 and multi-node deployments
were outside the test.

The table shows three trials per combination on an Apple M3, macOS 15.5,
Rust 1.93.0. Each column is a median except the throughput range and the
last column, which sums **HTTP 409 responses across all three trials**.
Each row counts the same 136 logical transactions per trial.

| Mode | Clients | tx/s | tx/s range | p50 ms | p95 ms | p99 ms | CAS losses | Re-evaluations | 409 total |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| B+ tree | 1 | 9.99 | 6.60–10.07 | 94 | 145 | 180 | 0 | 0 | 0 |
| B+ tree | 2 | 7.33 | 6.76–7.35 | 153 | 912 | 2,303 | 106 | 101 | 0 |
| B+ tree | 4 | 5.77 | 5.76–5.79 | 327 | 2,146 | 2,806 | 255 | 234 | 0 |
| B+ tree | 8 | 4.91 | 4.51–5.17 | 671 | 5,482 | 11,512 | 460 | 405 | 18 |
| RAM | 1 | 9.91 | 8.57–10.02 | 93 | 153 | 192 | 0 | 0 | 0 |
| RAM | 2 | 7.53 | 6.97–7.61 | 140 | 1,141 | 1,385 | 110 | 110 | 0 |
| RAM | 4 | 6.17 | 5.83–6.32 | 300 | 1,958 | 3,386 | 221 | 221 | 0 |
| RAM | 8 | 4.24 | 4.18–4.27 | 1,104 | 6,022 | 7,183 | 480 | 476 | 8 |
| Segment | 1 | 8.19 | 7.04–8.55 | 110 | 178 | 283 | 0 | 0 | 0 |
| Segment | 2 | 8.78 | 7.78–8.81 | 199 | 440 | 945 | 114 | 35 | 0 |
| Segment | 4 | 7.96 | 7.73–8.27 | 389 | 1,195 | 2,517 | 244 | 70 | 1 |
| Segment | 8 | 6.17 | 6.06–6.37 | 661 | 4,869 | 7,900 | 598 | 125 | 30 |

Eight B+ clients had a median of 7.11 outstanding operations including
client backoff. The server lost 460 conditional writes per 136 commits
and re-evaluated updates 405 times. Six requests per run still reached
HTTP 409 and succeeded on resubmission. The median s3graph CPU time for
the workload rose from 3.33 to 14.69 seconds. The shared RAM filter has
an [application mutex](src/server/mod.rs) but the B+ path has none. Both
still race on the same [HEAD publication](src/tx/mod.rs) and may invoke
[update retries](src/server/update.rs).

### Storage and memory

Counts below are per run. RSS is in binary MiB and storage in decimal MB.
DELETE counts storage requests such as releasing transaction pins. The
logical workload contains only three SPARQL deletes.

| Mode | Clients | GET | PUT | DELETE | s3graph MiB | RustFS MiB | Active MB | Stored MB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| B+ tree | 1 | 992 | 493 | 136 | 88.3 | 157.4 | 3.31 | 8.66 |
| B+ tree | 2 | 1,893 | 913 | 237 | 103.4 | 167.1 | 3.31 | 15.89 |
| B+ tree | 4 | 3,056 | 1,458 | 370 | 130.0 | 181.9 | 3.31 | 23.89 |
| B+ tree | 8 | 4,950 | 2,219 | 547 | 163.2 | 201.8 | 3.31 | 35.00 |
| RAM | 1 | 1,782 | 493 | 136 | 106.9 | 167.8 | 3.31 | 8.66 |
| RAM | 2 | 3,421 | 896 | 246 | 113.8 | 178.0 | 3.31 | 16.66 |
| RAM | 4 | 4,378 | 1,309 | 357 | 148.5 | 194.9 | 3.31 | 23.51 |
| RAM | 8 | 7,942 | 2,262 | 616 | 196.3 | 224.2 | 3.31 | 43.10 |
| Segment | 1 | 6,146 | 519 | 136 | 94.9 | 199.1 | 15.54 | 21.36 |
| Segment | 2 | 12,449 | 802 | 171 | 107.8 | 215.4 | 15.54 | 26.54 |
| Segment | 4 | 18,572 | 1,126 | 206 | 157.3 | 250.4 | 15.54 | 32.87 |
| Segment | 8 | 51,532 | 1,951 | 271 | 208.1 | 266.5 | 15.54 | 51.60 |

At eight clients, whole-segment reuse delivered 6.17 tx/s but required
51,532 GETs versus 4,950 for the B+ tree. The tree used more PUTs
(2,219 versus 1,951). Its active RDF occupied 3.31 MB versus 15.54 MB.
These are local timings with no WAN latency or per-request pricing.

The serial B+ trials had 203,905 physical rows including 23 masked rows.
With eight clients they had 203,915, 204,171 and 204,028 physical rows.
A blind append can reuse its staged data when rebasing. The rebase path
checks for whole-segment identity, so concurrent partial overlaps can
survive physically. The final query still returned each visible row once.
The increase from 8.66 to 35.00 MB stored before GC is much larger than
the change in active RDF. The stored measurement includes objects prepared
for failed attempts. It does not measure how much a later GC would reclaim.

### Validation

All 36 trials reached version 136 and produced the same 203,882 unique
quads and [reference digest](MEMBERSHIP.md#controls-and-result-validation).
The 4,896 committed transactions required 4,953 HTTP submissions. There
were 57 HTTP 409 responses affecting 46 distinct operations. All eventually
succeeded. No other HTTP errors, rejections or replay receipts occurred.
Each temporary prefix was verified empty after cleanup, with 20,314
objects removed in total. No live database or storage service was used.

## Workload

One s3graph HTTP server, one database HEAD and one named graph. Each trial
starts new s3graph and RustFS processes, a new empty bucket, a new prefix
and a private CA. The HTTP clients run on the same machine as both servers.
s3graph accesses RustFS 1.1.0 via HTTPS on loopback. All three modes maintain
the same activity index. The only server option that changes is
`--insert-filter-mib` (absent for the default B+ tree, 64 for the shared
RAM filter, 0 for whole-segment reuse).

The workload uses the [same pinned capture](MEMBERSHIP.md#controls-and-result-validation)
of the `agents` graph at v251. Its 310,454,572 bytes of reconstructed SPARQL
contain 1,833,886 candidate insert rows and 23 deletions. Many rows overlap.
There are four waves of 20, 10, 56 and 47 INSERT DATA requests. Clients
take the next request from a shared queue in file order as soon as they
receive a response. Each wave drains before a single DELETE DATA request,
except the last wave, which ends the run. Inserts in a wave commute for
this capture. Parallel execution can change commit order and physical layout.

Each client uses one persistent HTTP connection, one outstanding operation
at a time and no think time. Inputs are preloaded and connections checked
before timing. Throughput is 136 acknowledged transactions divided by wall
seconds from dispatch to the last acknowledgment, including HTTP upload,
DELETE barriers, contention and retries. Request latency begins at dispatch
on a free connection. It includes retries but excludes time in the input
queue. This closed-loop test does not measure queueing under a fixed external
arrival rate. Percentiles use the nearest rank within each run. Each table
entry is a median of per-run statistics. We reverse the client-count order
on the second pass and rotate the mode order at each concurrency.

Only an explicit HTTP 409 triggers another submission with the same
idempotency key and body, up to eight additional attempts with 5–80 ms
backoff. The server uses its default limit of 16 re-evaluations. The client
rejects other failures, replay receipts and gaps or duplicates in versions
1–136. A separate verifier reopens the database after server shutdown,
streams the entire graph with SPARQL, rejects duplicates and checks the
sorted row digest against the captured graph. Verification, startup and
cleanup are outside the timer. Each trial lists and deletes only its own
prefix and verifies that it is empty before tearing down the private bucket.

## Counter definitions

- CAS conflicts count conditional HEAD writes that lost a publication race.
  A transaction can lose more than once. Blind appends can reuse staged
  objects after a race. Read-dependent changes require re-evaluation.
  The server retry counter covers these re-evaluations and overlaps with
  the CAS counter. A 409 counts a conflict returned to the HTTP client.
- GET and PUT are differences in the server's storage operation counters.
  They include transaction pins, dependency checks and failed conditional
  writes. Network-level retries below the storage API are not instrumented.
- RSS is the highest sample taken every 50 ms per process during the timed
  interval. Shorter peaks can be missed. The load generator is excluded.
  CPU time is user plus system time per process.
- Active RDF counts the bytes of the graph's live segments. Stored bytes
  include HEAD, data and version objects still present in the prefix,
  including unreferenced objects from lost races before any garbage collection.

## Reproduction

Use the private `inputs/` directory from the [capture procedure](OVERLAP.md#reproduction)
and the [pinned RustFS executable](MEMBERSHIP.md#reproduction). Python needs
psutil and boto3, and OpenSSL must be on PATH. The driver launches only its
own loopback services. The storage helper discards ambient AWS settings.

```sh
set -eu
umask 077
cargo build --release --locked --bin s3graph --example overlap
out=$(mktemp -d work/concurrent.XXXXXXXX)
python3 benches/overlap_concurrency.py work/inputs "$out/rustfs.jsonl" \
    --rustfs "$RUSTFS_BIN" --rounds 3
gzip -n "$out/rustfs.jsonl"
python3 benches/summarize_concurrency.py "$out/rustfs.jsonl.gz" > "$out/summary.json"
```

The last command also works directly on the archived evidence without
credentials, servers or the private inputs. Omit `--rustfs` for a separate
filesystem diagnostic. The archived runs here use RustFS only.
