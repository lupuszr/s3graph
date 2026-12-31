# Immutable graph transactions on disk and S3

Local release builds on macOS, 31 December 2026. The reference was built
from `17e93c0`. The subsequent main branch merge added the engine benchmark
driver with no engine changes. The final engine revision is `61a9e12`.
The numbers below measure acknowledgments from the normal server defaults.
On disk each update records a numbered bookmark. On S3 the graph server
acknowledges publication of the edit and **does not create a global
history point per request**. See [time travel](../../TRANSACTIONS.md#time-travel).
Compare the cost of the chosen durability and history semantics with that
difference in mind.

## Remote writes

Loopback HTTPS MinIO with a proxy adding 25 ms per storage request.
The private workload starts from a copy of the same named-graph fixture
for each trial. One save issues 12 separate updates. Each trial contains
three consecutive saves. The longer series cycles those same 36 operations
to 256 requests. Independent inserts use new subjects. Parallel trials
use four server processes, 16 clients and one graph. Each client changes
one distinct subject per request. Delete trials prepopulate the graph.
No explicit checkpoint is in the timed portion.

| Workload | Earlier ms | Graph ms | Time change | GET incl. LIST | PUT | Server RSS MiB |
|---|---:|---:|---:|---:|---:|---:|
| One mixed save, 12 sequential updates | 1,521.9 | 1,720.3 | +13.0% | 34 → 26 | 32 → 25 | 22.0 → 26.5 |
| First save | 2,424.3 | 2,469.1 | +1.9% | 69 → 65 | 33 → 25 | 22.0 → 26.5 |
| Mean of saves 2 and 3 | 1,458.5 | 1,687.3 | +15.7% | 34 → 25.5 | 32 → 25.5 | 22.0 → 26.5 |
| 256 sequential mixed updates | 25,314.6 | 46,578.6 | +84.0% | 391 → 756 | 630 → 546 | 28.5 → 35.1 |
| 256 sequential independent inserts | 16,976.1 | 14,274.4 | -15.9% | 0 → 0 | 768 → 256 | 22.3 → 19.7 |
| 64 parallel inserts | 6,038.1 | 238.1 | -96.1% | 130 → 0 | 510 → 64 | 60.8 → 68.2 |
| 256 parallel inserts | 26,028.2 | 907.9 | -96.5% | 659 → 0 | 2334 → 256 | 71.4 → 80.8 |
| 64 parallel deletes | 5,268.3 | 1,576.0 | -70.1% | 150 → 131 | 288 → 64 | 58.5 → 72.8 |
| 256 parallel deletes | 29,731.0 | 6,687.7 | -77.5% | 707 → 515 | 1422 → 256 | 68.6 → 90.3 |

Values are medians over three trials. The first row takes the median
within each trial first. The repeats row averages the second and third
save within each trial. CPU and peak RSS for a save cover all three saves.
Parallel RSS is the sum of the individual server peaks, which need not
be simultaneous. MinIO is excluded from these resources. The
[aggregate data](minio.json) includes p95 request time in ms, process CPU
seconds, LISTs, transfers in bytes and restart read latency in ms. Each
pair is ordered earlier, graph. Validation after restart compared counts
and answer digests across both builds. Temporary prefixes were emptied.

Independent edits avoid contending on the global HEAD. Read-dependent
edits pay for discovery. The long mixed series went from 391 GETs to
756, including 171 LISTs, even though it used fewer PUTs. It downloaded
6.46 MB versus 2.34 MB. This is a regression. Readback is another tradeoff.
After 256 parallel inserts the first read took 774 → 1,229 ms and the
repeat took 35 → 122 ms. After 256 deletes the first read took 192 →
1,064 ms. These readbacks use a new server and the same 25 ms delay.

## Large independent receipt

This comparison isolates **two graph layouts**, per-page and grouped
Bloom reads, both using the new publication protocol. One sample per
layout loaded 170,951 triples from 1,405,046,304 input bytes. The grouped
layout published one 1,058,788,100-byte object in 29.30 s with 123.16 MiB
peak server RSS. Its catalog cost 43,270 bytes, 685 bytes more than
the other layout. The oversized case returned HTTP 413 with no PUT.
A single upload per layout cannot establish a throughput speedup.

| Three point queries | Per-page ms | Grouped ms | GETs | Bytes |
|---|---:|---:|---:|---:|
| First pass, no added delay | 604.75 | 126.56 | 200 → 32 | 2,125,698 → 2,126,383 |
| Repeat, no added delay | 26.74 | 22.32 | 9 → 9 | 2,577 → 2,577 |
| First pass, 25 ms delay | 6,088.59 | 966.12 | 200 → 32 | 2,125,698 → 2,126,383 |
| Repeat, 25 ms delay | 268.57 | 259.02 | 9 → 9 | 2,577 → 2,577 |

Medians over five fresh servers for each condition. The client checked
the exact RDF values. A fresh server does not flush OS or storage caches.
The load and parallel measurements preceded the last scope optimization,
which targets streamed requests touching more than one graph.

## Read control

Seven paired local HTTP trials for three queries on a 732,253-quad
fixture checked all 84 responses, including the repeats. All matched.
The short query took 90.70 → 82.49 ms on its first execution and
19.70 → 20.26 ms on repeat. The explicit dataset took 174.74 → 162.69 ms
and 46.15 → 45.76 ms. The detail query took 129.42 → 122.30 ms and
33.64 → 34.19 ms. The original workload and answers are private.

## Continuous engine suite

All 60 PR cases completed on each backend. They have 86 separately measured
phases because read cases include first and repeat execution. Each pair
uses separate stores and checks the expected results, including readback
from a fresh process where applicable. The [phase medians](suite.csv)
include the full set of cases, including regressions. Columns ending in
`_rss`, disk, transfer and process I/O fields use bytes. CPU fields use
microseconds. Each S3 method count is separate, including LIST. Empty
fields indicate missing or inapplicable measurements. The combined
resource columns include the storage server when present.

| Storage | Pairs per case | Faster first reads | Faster repeats | Faster write phases | Faster CLI phases | Phases above thresholds |
|---|---:|---:|---:|---:|---:|---:|
| Disk | 5 | 7/26 | 4/26 | 10/32 | 0/2 | 13/86 |
| RustFS, 25 ms | 3 | 24/26 | 1/26 | 26/32 | 0/2 | 35/86 |

The faster counts compare median wall time only, even for small differences.
A threshold failure additionally uses the paired tolerances and resource
rules in the [suite](../../benches/native/SUITE.md). The local disk run
**failed the performance gate**. RustFS used observation mode. Its warnings
are still relevant. Timings are indicative. Some local builds, correctness
tests and benchmark processes overlapped. They were not run on an idle
dedicated host.

* On RustFS the synthetic 12 independent updates took 2,262 → 777 ms.
  The atomic batch took 524 → 131 ms. Neither reproduces the mixed
  application trace above.
* The same RustFS subject query took 190 → 114 ms on its first run and
  28 → 83 ms on repeat. On repeat a single 96-byte GET became two GETs
  and one LIST totaling 918 bytes. A warm RDF cache does not remove
  discovery or validation of the current graph cut.
* Contended increments took 4,877 → 16,947 ms on RustFS and 1,538 →
  5,637 ms on disk. These operations depend on the prior value. They
  cannot use blind independent insertion.

### Reproduction and revision boundaries

Build the reference and candidate servers in release mode. Use the
[driver from this branch](../../benches/native/SUITE.md#run-locally).
The previous driver requires a global version for every S3 write and
fails on the first independent delta. The workflow on the target branch
pins the base driver. This change does not modify the workflow or lower
the performance thresholds.

```sh
cargo build --release --locked --manifest-path benches/native/Cargo.toml --bin bench-run
driver=benches/native/target/release/bench-run
"$driver" suite --profile pr --storage disk --base "$BASE" --candidate "$NEW" \
  --samples disk.jsonl
"$driver" rustfs-job -- --profile pr --storage rustfs --s3-bin "$RUSTFS" \
  --latency-ms 25 --rounds 3 --observe --base "$BASE" --candidate "$NEW" \
  --samples rustfs.jsonl
```

Set the three variables to absolute executable paths. Adjust the driver
path if using a shared Cargo target directory. The disk run used the final
engine. The 60-case RustFS run used the graph engine just before the
streamed multi-graph scope fix. A separate three-pair run with the final
engine repeated `insert/graphs`, `update/graphs` and `layout/lookup`
with `--operation insert/graphs,update/graphs,layout/lookup`. The CSV keeps
these as `rustfs-scope` rows. They are excluded from the 60-case totals.
The two RustFS runs removed 360 and 18 isolated trial buckets respectively.
The suite is public and reproducible. The application-specific trace,
its input and query log are intentionally omitted.
