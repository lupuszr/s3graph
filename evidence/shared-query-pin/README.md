# Sharing S3 reader pins across HTTP requests

[Configuration and GC semantics](../../HTTP.md#sharing-s3-reader-pins) · [Summary](summary.json) · [Earlier controls](../http-ibf/paired/README.md)

The latency tables below predate version-scoped pins. They measure the
initial shared pin implementation. The current defaults are one second
and 16 MiB. A new version now needs a fresh registration and a second
HEAD read. See the [versioned GC checks](#versioned-gc-checks) for the
current behavior.

The shared pin covers protection against sweeping. Each HTTP query still
gets its own view of HEAD and verifies retention. We measured four S3
configurations in the same release binary on an Apple M3 with 16 GiB of
RAM, macOS 15.5 and a dedicated HTTPS RustFS 1.1.0 on loopback. A control
ran both pin settings on disk. Only s3graph was run again. No hard memory
limit was enforced.

## Warm HTTP time

The baseline uses a separate pin for each query and zero shared raw bytes.
The pin-only arm uses a one-second idle interval. Cache-only uses 16 MiB of
raw RDF range cache. Both combines these options. All arms retain the
default 32 MiB decoded-page cache. Cells show the median of three series,
each summarized by its median full pass, in milliseconds. The disk column
uses no extra raw cache. The last column compares both options to baseline.

| Suite | Base | Pin only | Cache only | Both | Disk | Time saved |
|---|---:|---:|---:|---:|---:|---:|
| DKG SWM | 218.15 | 116.86 | 105.52 | 21.95 | 26.59 | 89.9% |
| DKG agents | 1,245.20 | 1,129.26 | 1,136.62 | 1,003.00 | 984.88 | 19.5% |
| LUBM 1 | 772.31 | 240.19 | 761.87 | 85.04 | 88.02 | 89.0% |
| LUBM 10 | 1,891.83 | 1,419.49 | 1,917.84 | 1,107.88 | 1,289.86 | 41.4% |

## Storage traffic

GET counts are per repeated pass. PUT/DELETE counts are complete pairs
for the entire burst, including the first pass and final idle cleanup.
Ranges include all three series. A gap above the idle interval can cause
another registration. Each cached warm request needed exactly one HEAD GET.

| Suite | Base GET | Pin GET | Cache GET | Both GET | Base pairs | Pin pairs | Cache pairs | Both pairs |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| DKG SWM | 159 | 159 | 2 | 2 | 12 | 1 | 12 | 1 |
| DKG agents | 400 | 400 | 4 | 4 | 16 | 1 | 16 | 1–2 |
| LUBM 1 | 162 | 162 | 14 | 14 | 56 | 1 | 56 | 1 |
| LUBM 10 | 1,525 | 1,525 | 14 | 14 | 56 | 1 | 56 | 1 |

## Raw cache size

Only series B and C ran all three budgets with pin sharing enabled.
For each budget we report both series medians in milliseconds and the
mean of their two server-only median peak RSS measurements in MiB. Each
value in the charge column is the actual server gauge after the last pass,
including accounting overhead. Larger budgets did not retain additional
ranges or avoid additional GETs on these suites. The data do not establish
a best size for other working sets.

| Suite | Charged MiB | 16 ms B/C | 32 ms B/C | 64 ms B/C | 16 RSS | 32 RSS | 64 RSS |
|---|---:|---:|---:|---:|---:|---:|---:|
| DKG SWM | 1.26 | 33.07 / 15.69 | 23.01 / 16.45 | 26.24 / 44.13 | 61.3 | 61.7 | 62.5 |
| DKG agents | 2.70 | 1,003.00 / 977.85 | 1,017.24 / 973.78 | 985.79 / 987.70 | 73.4 | 79.5 | 67.0 |
| LUBM 1 | 0.75 | 85.04 / 72.92 | 101.30 / 108.30 | 101.22 / 69.84 | 22.3 | 22.4 | 21.6 |
| LUBM 10 | 8.67 | 901.17 / 1,107.88 | 900.51 / 891.80 | 914.68 / 901.15 | 123.1 | 106.2 | 114.4 |

## Memory and CPU

Total RSS is the sum of separately sampled peak resident sizes for the two
processes at the boundaries and every 50 ms. It can exceed a simultaneous
peak. The shared RustFS process stays up across configurations in a series.
The client is excluded. CPU sums process user and system time.

| Suite | Server MiB base | Server MiB both | Total MiB base | Total MiB both | CPU s base | CPU s both |
|---|---:|---:|---:|---:|---:|---:|
| DKG SWM | 63.3 | 62.0 | 245.8 | 226.5 | 0.183 | 0.029 |
| DKG agents | 75.5 | 76.6 | 207.8 | 207.7 | 1.179 | 1.059 |
| LUBM 1 | 20.9 | 23.1 | 138.7 | 150.2 | 0.334 | 0.091 |
| LUBM 10 | 85.2 | 120.2 | 208.7 | 239.5 | 1.444 | 1.094 |

## Historical peer comparison

The [archived HTTP trials](../http-full/README.md) used local disks for
Oxigraph and Blazegraph. The new s3graph column uses RustFS with both
options. The 544-graph SWM comparison was originally an embedded test,
so those peer timings are omitted. The measurements were made at different
times on a shared computer. They do not establish an engine ranking.

| Suite or query | s3graph ms | Oxigraph ms | Blazegraph ms |
|---|---:|---:|---:|
| DKG agents | 1,003.00 | 725.77 | 282.10 |
| LUBM 1 | 85.04 | 149.02 | 247.24 |
| LUBM 10 | 1,107.88 | 1,239.66 | 494.59 |
| DKG agents full | 742.98 | 631.61 | 215.41 |
| DKG agents count | 1.02 | 30.86 | 15.37 |
| DKG agents by_predicate | 226.45 | 39.22 | 41.43 |
| DKG agents type | 27.97 | 23.17 | 10.01 |
| LUBM 10 q05 | 93.53 | 4.24 | 3.08 |
| LUBM 10 q06 | 217.18 | 132.16 | 62.12 |
| LUBM 10 q08 | 215.83 | 81.42 | 29.78 |
| LUBM 10 q09 | 148.98 | 682.37 | 219.53 |
| LUBM 10 q14 | 154.29 | 103.24 | 42.97 |

## Variation and raw trials

Each cell shows warm milliseconds for series A / B / C. One initial
pass per server warms the reader. Five repeats follow for the two SWM
queries, three for the other suites. Each pass sums request times through
the last byte. Client-side result verification is outside the timer.
Series B reversed the order of the common configurations. Series C used
a third order. Other compilation and CPU workloads overlapped parts of
the run, particularly series A. No samples were removed.

| Suite | Base | Pin only | Cache only | Both | Disk |
|---|---:|---:|---:|---:|---:|
| DKG SWM | 218.1 / 211.5 / 344.1 | 116.9 / 112.1 / 257.7 | 108.8 / 105.5 / 85.6 | 22.0 / 33.1 / 15.7 | 26.6 / 23.6 / 47.5 |
| DKG agents | 1,719.5 / 1,222.0 / 1,245.2 | 1,967.1 / 1,075.4 / 1,129.3 | 2,332.6 / 1,136.6 / 1,132.8 | 1,155.9 / 1,003.0 / 977.8 | 2,556.0 / 984.9 / 980.8 |
| LUBM 1 | 856.9 / 772.3 / 668.4 | 240.2 / 264.3 / 118.2 | 726.3 / 761.9 / 831.4 | 95.4 / 85.0 / 72.9 | 96.0 / 88.0 / 70.5 |
| LUBM 10 | 1,913.2 / 1,891.8 / 1,890.8 | 1,738.4 / 1,399.8 / 1,419.5 | 1,917.8 / 1,541.1 / 2,278.0 | 1,212.1 / 901.2 / 1,107.9 | 1,694.1 / 1,289.9 / 1,269.5 |

| Fixture | Series A | Series B | Series C |
|---|---:|---:|---:|
| DKG SWM | [JSONL](swm-a.jsonl.gz) | [JSONL](swm-b.jsonl.gz) | [JSONL](swm-c.jsonl.gz) |
| DKG agents | [JSONL](agents-a.jsonl.gz) | [JSONL](agents-b.jsonl.gz) | [JSONL](agents-c.jsonl.gz) |
| LUBM 1 | [JSONL](lubm1-a.jsonl.gz) | [JSONL](lubm1-b.jsonl.gz) | [JSONL](lubm1-c.jsonl.gz) |
| LUBM 10 | [JSONL](lubm10-a.jsonl.gz) | [JSONL](lubm10-b.jsonl.gz) | [JSONL](lubm10-c.jsonl.gz) |

## First requests and fixed overhead

The first pass uses a newly started s3graph process. The object store and
OS file cache stay warm. A separate burst after idle cleanup sends six
`SELECT (1 AS ?x) WHERE {}` probes. The probe columns show median latency
over requests two to six, then across series. The probes do no RDF work.

| Suite | First pass base ms | First pass both ms | Probe base ms | Probe both ms | Warm storage bytes base | Warm storage bytes both |
|---|---:|---:|---:|---:|---:|---:|
| DKG SWM | 343.46 | 211.65 | 52.37 | 2.95 | 1,294,179 | 192 |
| DKG agents | 1,705.21 | 1,164.26 | 36.89 | 0.83 | 5,461,758 | 384 |
| LUBM 1 | 773.13 | 193.21 | 36.45 | 0.90 | 1,349,792 | 1,344 |
| LUBM 10 | 1,901.06 | 2,633.60 | 42.29 | 0.47 | 14,916,679 | 1,344 |

The LUBM 10 first pass was slower with both settings. Large repeated
scans also have costs that survive caching. On agents the 203,882-row
response (51,859,807 bytes) took 743 ms on RustFS and 731 ms on disk.
Grouping the same triples by predicate returned 23 rows in 226 ms and
230 ms respectively. With both options enabled each of these warm queries
read only 96 bytes from storage. These timings include query execution,
serialization and HTTP transfer. They do not isolate each CPU cost.

## Validation and reproduction

Measured December 27, 2026 with a working tree based on `26e8d03`.
The s3graph release binary had SHA-256
`33d993622073a4a87b866b47a6c020b73e84c59dfac34cd0b30b47f361cb778e`.
The same binary ran all configurations. Each series loaded one isolated
prefix and a disk control per suite. Each configuration restarted the
HTTP server on that suite's snapshot. The archived
[HTTP client](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/full/suites.py)
sent sequential requests for SPARQL Results JSON. PyOxigraph parsed
responses outside the timer. Byte-identical responses reused a verified
digest. No peer engine ran during the experiment.

All 3,080 workload responses passed row-count and digest checks. The
agents replay and both LUBM suites matched all three archived engines.
The [SWM fixture](../../DKG_PACK.md) used the packed snapshot at v545,
544 named graphs, four RDF objects and 2,523,009 quads. The
[frozen queries](../../benches/dkg_get.rs) returned 101 and 1,645 rows
with matching digests. Another 528 constant probes passed. Each record's
`response` counters stop at the last workload response, `settled` includes
the idle DELETE and `burst` covers the probes with their cleanup.
All isolated prefixes were empty after cleanup.

A separate loopback RustFS check synchronized eight first readers and
observed a single pin PUT. A stalled result stream held v1 past two idle
intervals. A concurrent DELETE committed v2. New and historical queries
saw their respective versions, and GC refused to sweep. After cancellation
and idle release, GC succeeded and a request for v1 returned HTTP 410.
A fresh request registered a new key. Graceful shutdown released a pin
with a 60-second idle setting immediately.

For a comparable run with the current [native Rust client](../../benches/native/README.md),
use a prepared LUBM fixture, a local RustFS executable in `RUSTFS` and a
fresh output path per configuration. Client implementation and fixture
loading can affect timings. The example runs both options together.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --release --bin s3graph
cargo build --locked --release --manifest-path benches/native/Cargo.toml --bin bench-run
scratch=$(mktemp -d)
"$CARGO_TARGET_DIR/release/bench-run" run lubm "$scratch/lubm10.jsonl" \
    --lubm "$PWD/work/lubm/ten" --engines rustfs --rustfs "$RUSTFS" \
    --s3graph "$CARGO_TARGET_DIR/release/s3graph" \
    --clients 1 --groups 8 --rounds 1 --profiles default --warm 3 \
    --server-arg=--read-pin-idle-ms=1000 --server-arg=--rdf-cache-mib=16
```

Set the idle interval to 0 or 1,000 ms and the raw budget to 0 or 16 MiB
for the four combinations. Repeat the shared-pin runs at 32 and 64 MiB.
Use the one-university fixture for LUBM 1. The agents suite needs the
original local input snapshots, which are excluded from this repository.

## Versioned GC checks

On December 27, 2026 a fresh loopback RustFS 1.1.0 prefix ran with the
server defaults. The tested release binary had SHA-256
`ac15efeb64e0df2201fb0f62e8bed80122271bb07087c95a4a650cfdf508abb2`.
These are correctness and traffic checks, separate from the timing trials.

- Eight simultaneous readers registered one version pin. A warm ASK
  used one GET for HEAD, one RDF cache hit, zero PUTs and zero DELETEs.
- A stalled v3 response stayed open for over two idle intervals. A
  concurrent DELETE committed v4. GC with keep=1 removed three objects,
  retained v3 and v4, and a request for v2 returned HTTP 410. After
  cancellation GC advanced to v4 and the request for v3 returned 410.
- With keep=2, five more commits moved the oldest retained version from
  v4 through v8. An unversioned writer pin, malformed content and an
  inconsistent version complement each blocked GC. Shutdown and explicit
  opt-out both released the test server's pins.
- In a separate run six clients issued ASK while a writer alternated
  INSERT and DELETE through v22. Each answer had to agree with the
  parity of its own response version. All 13,102 matched. Of 119 GC
  attempts, 65 completed and 54 encountered a guard or conflict. Those
  65 collections deleted 21 objects. A final collection confirmed v22
  as the retention bound. Both isolated prefixes were empty after cleanup.

The local regression suite exercises the pin bytes, independent readers,
late registration, active streams, concurrent reuse and idle cleanup with
`cargo test --locked --release --lib tx::query_pin`. The transaction and
GET cost benchmarks also check collection with a live remote reader.
