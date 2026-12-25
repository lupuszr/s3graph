# Transaction membership and HTTP process memory

> Historical reproduction commands below use the [archived benchmark checkout](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028). For new runs use the [Rust runner](../../benches/native/README.md).

[All 50 cases and three restarts](results.md) · [Samples and inventories](summary.json) · [Original HTTP comparison](../compare50/README.md) · [Implementation](../../ACTIVITY.md)

The largest change was in imports that used to spill expanded membership
keys to disk. With the same 50.58 MB SPARQL request, application RSS fell
from 238.6 to 120.3 MiB and time to the HTTP response fell from 2.12 s to
0.49 s. The LUBM 10 load fell from 29.01 s to 7.84 s. Concurrent DKG
writes used less RSS but were slower on average.

## Two complete trials per release

Each cell gives the arithmetic mean for commit `e7e9137` followed by the
mean for the new release build. The whole deployment includes a dedicated
local RustFS process sampled at the same time as s3graph.

| HTTP operation | s3graph RSS, MiB | Deployment RSS, MiB | Deployment CPU, ms | Elapsed, ms |
|---|---:|---:|---:|---:|
| 136 DKG writes with 8 clients | 144.9 → 127.6 | 298.1 → 253.1 | 3,780 → 3,647 | 6,013 → 6,689 |
| LUBM 10, 2,160,529 triples in 13 requests | 235.5 → 193.1 | 373.3 → 340.7 | 15,783 → 5,788 | 29,014 → 7,842 |
| 80,400 triples, 1 graph, 6.92 MB | 66.1 → 38.9 | 201.4 → 164.9 | 164 → 156 | 237 → 279 |
| 80,400 triples, 100 graphs, 6.92 MB | 47.5 → 35.1 | 185.1 → 160.9 | 153 → 130 | 233 → 202 |
| 100 copies of 804 triples | 59.1 → 45.2 | 200.2 → 189.6 | 201 → 177 | 259 → 255 |
| 80,400 triples with long literals | 238.6 → 120.3 | 352.1 → 260.8 | 1,054 → 413 | 2,116 → 494 |

Over the 50 primary cases the new release had lower application peak RSS
in 45, lower simultaneous deployment RSS in 43 and lower deployment
physical footprint in 25. Elapsed time fell in 24. For the 14 write-only
cases, 13 had lower application RSS, 14 had lower combined RSS and 6 were
faster. These are correlated observations. A smaller load affects every
subsequent query sharing that server. At a fresh application restart the
RSS on LUBM Q8 went from 47.2 to 51.5 MiB. No read planner changed.

### Why the large writes changed

The transaction takes ownership of the existing SPO rows and stores one
dictionary per private section. A second batch looking at that graph
can probe the earlier section with a small fingerprint and row number.
Exact byte comparison handles collisions. Most requests in this suite
only stage one batch per graph and do not build that extra index.
Membership publication merges sorted keys incrementally and emits B+
parents as the children fill. This tests the combined implementation.
The timings cannot isolate the contribution of hashing or compression.

The previous writer expanded every triple into a byte key before commit.
Repeated words and per-entry overhead could exceed the 32 MiB staging
target even for a graph that fits easily as local IDs. The s3graph process
write counter during LUBM fell from 1,161 MiB to zero. It fell from 234 MiB
to zero for the long literal case. RustFS still wrote the durable data.
The macOS counters include background activity and can miss delayed writes.

LUBM needed 64 GETs and 65 PUTs, down from 76 and 77. The long literal case
needed 4 GETs and 5 PUTs, down from 5 and 6. For LUBM the final RustFS
payload grew slightly from 31.74 MB to 32.00 MB with the new page boundaries.
The membership leaf format, checksums and immutable segment format stay
unchanged. Incoming HTTP bodies, a transaction-owned term arena and
transient encoded page keys still consume memory. The parser can borrow
canonical input. The full write path still makes copies.

### Replays and variability

The full DKG trials each skipped 1,629,981 duplicate triples. Three more
trials per release alternated build order and verified the 203,882-triple
export on a fresh store. Across five runs per build the median elapsed
time went from 6.01 to 6.25 s. Median application RSS went from 141.6 to
128.4 MiB. Median combined RSS went from 294.4 to 276.6 MiB. Median
combined macOS physical footprint rose from 103.9 to 112.6 MiB. The two
memory metrics measure different things. The replay does not establish
a throughput improvement.

Two additional runs of the synthetic update and single-graph suites
per build checked two volatile cases. With four samples per release,
the 6.92 MB single-graph insert median fell from 246 to 206 ms and
application RSS from 65.6 to 37.1 MiB. The eight concurrent inserts
with 50% overlap went from 291 to 355 ms, a 22% regression, while
application RSS fell from 26.0 to 23.3 MiB. One 1,067 ms observation
inflates the two-trial average in the main table. The four timings for
the new release were 1,067, 268, 331 and 378 ms. The server skipped
4,000 duplicates and made 22 GETs and 19 PUTs in both primary runs.
With these sample sizes the cause of the latency variation is unresolved.

### Method

Both local release executables used the default server options on the
same Mac and isolated RustFS 1.1.0 instances over loopback HTTPS. Two
full runs of the original executable preceded two full runs of the new
one. A development run between them was excluded. Test numbers and the
order within each fixture match the [lifecycle driver](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/full/lifecycle.py).
The second trial of each build waits 30 seconds after DKG reads before
restarting the application. Each server process is sampled at the request
boundaries and about every 10 ms. Spikes between samples can be missed.
Neither the OS page cache nor background activity was controlled.

All full trials agreed with the saved PyOxigraph 0.5.14 HTTP adapter
on the measured answers, including mutation readbacks and full export
digests. Oxigraph numbers in the summary come from that earlier run.
Including RustFS, the new deployment had lower RSS in 33 of 50 cases
and lower elapsed time in 13. The embedded comparison includes RocksDB
and its response adapter. Relative performance depends on deployment
and fixture order. No distributed storage was measured.

### Validation

The release test suite passed 194 tests. The two opt-in activity stress
tests also passed, including GC after spill and overlapping physical rows
above the scan budget. The W3C harness passed 265 executions (68 cases on
each of three query configurations and 61 update cases). Formatting,
Clippy with all targets and features, and a build check without default
features passed. All 46 recorded RustFS stores reported zero test objects
left after cleanup. The eight pilot stores also passed cleanup.

## Reproduce

Use the same host, private input symlink, pinned RustFS executable, dynamic
libraries and environment as the [lifecycle comparison](../../benches/full/README.md#live-process-comparison-with-oxigraph).
Prepare a new `$out` directory as described there. Keep the updated driver
for both releases. Put the release binary built from `e7e9137` at
`$out/before` and the current release at `$out/after`. All traffic targets
disposable local stores. The run numbers identify the binary.

```sh
set -eu
umask 077
run_lifecycle() {
    build=$1
    trial=$2
    shift 2
    cp "$out/$build" "$out/s3graph"
    python3 benches/full/lifecycle.py "$out" --engines rustfs --round "$trial" "$@"
}
run_lifecycle before 3
run_lifecycle before 4 --idle
run_lifecycle after 1
run_lifecycle after 2 --idle
for trial in 5 6 7 8 9 10
do
    case "$trial" in
        5|8|9) build=after ;;
        *) build=before ;;
    esac
    run_lifecycle "$build" "$trial" --suites replay
done
for trial in 11 12 13 14
do
    case "$trial" in
        11|14) build=before ;;
        *) build=after ;;
    esac
    run_lifecycle "$build" "$trial" --suites updates single
done
python3 benches/full/membership_report.py "$out" "$out/report"
```

To validate the archived samples offline, run the report with
`evidence/membership-ids` as input and a fresh output directory. The
reference defaults to `evidence/compare50`. The JSONL files include
measurements, answer hashes and cleanup counts. They omit request bodies,
RDF terms and server credentials.
