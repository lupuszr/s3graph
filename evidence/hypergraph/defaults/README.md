# Should Hypergraph be the default?

> Historical reproduction commands below use the [archived benchmark checkout](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028). For new runs use the [Rust runner](../../../benches/native/README.md).

**Keep Adaptive as the default for now.** The current Hypergraph implementation
cut total time and peak client RSS on both local S3 stores. It also read more
bytes in every full 14-query S3 layout. On the eight-section LUBM(10) graph,
one selective query alone grew from 94 to 858 GETs. The default decision
uses the per-query risks and the original traffic thresholds as well as
the suite totals. There is no change to the runtime policy in this study.

Both arms used one release binary. The default arm ran without an override.
The audit checks that it actually used Adaptive on the joins. The other arm
requested `--planner hypergraph` with compact local IDs in a single section
and [query-local ID translation](../translation/README.md) across sections.
Q6 and Q14 are single patterns delegated to the same stock evaluator.

## Loopback S3, all 14 queries

Each cell shows Adaptive → Hypergraph. The times are medians of per-round
sums of isolated queries through the last row, excluding open. Paired speedup
is the median of per-round ratios. It can differ from the ratio of the two
medians. RSS is the maximum client process high-water mark across workers.
The standalone catalog is fetched once per worker outside query accounting.

| Store | Universities / sections | Pairs | First ms | Repeat ms | Paired speedup, first / repeat | Peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [MinIO](minio/1-stream/) | 1 / 1 | 5 | 265.0 → 189.3 | 102.5 → 49.3 | 1.33× / 2.07× | 27.0 → 18.5 |
| [RustFS](rustfs/1-stream/) | 1 / 1 | 5 | 176.3 → 115.0 | 99.8 → 48.2 | 1.53× / 2.07× | 25.8 → 18.3 |
| [MinIO](minio/1-8-stream/) | 1 / 8 | 5 | 784.2 → 663.1 | 212.1 → 112.4 | 1.18× / 2.00× | 70.3 → 34.7 |
| [RustFS](rustfs/1-8-stream/) | 1 / 8 | 5 | 1,307.3 → 1,101.8 | 258.9 → 126.1 | 1.19× / 1.96× | 69.7 → 34.1 |
| [MinIO](minio/1-32-stream/) | 1 / 32 | 5 | 1,451.1 → 1,234.9 | 305.1 → 130.9 | 1.17× / 2.26× | 65.0 → 36.8 |
| [RustFS](rustfs/1-32-stream/) | 1 / 32 | 5 | 971.3 → 789.0 | 330.8 → 140.0 | 1.23× / 2.33× | 64.0 → 34.4 |
| [MinIO](minio/10-stream/) | 10 / 1 | 5 | 3,578.9 → 826.3 | 2,809.4 → 353.2 | 4.24× / 8.09× | 64.3 → 41.4 |
| [RustFS](rustfs/10-stream/) | 10 / 1 | 5 | 3,177.6 → 642.8 | 2,791.9 → 349.8 | 4.88× / 7.98× | 65.0 → 43.6 |
| [MinIO](minio/10-8-stream/) | 10 / 8 | 3 | 23,758.3 → 6,340.9 | 12,669.3 → 1,433.2 | 2.89× / 8.72× | 236.1 → 140.0 |
| [RustFS](rustfs/10-8-stream/) | 10 / 8 | 3 | 17,152.7 → 3,956.8 | 13,436.3 → 1,360.1 | 4.34× / 9.34× | 243.7 → 142.5 |

Time to first row (TTFR) is summed over the same nonempty queries per
round, then summarized by the median. There are 13 such queries on LUBM(1)
because Q2 returns no rows there. Empty answers still count toward total
time to EOF. Both backends had the same GET and byte counts on these inputs.
All repeated S3 queries had zero additional GETs. MB means decimal megabytes.

| Universities / sections | GETs | Change | MB | Change | MinIO TTFR ms | RustFS TTFR ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 / 1 | 182 → 169 | -7.1% | 1.390 → 1.692 | +21.7% | 172.5 → 124.4 | 103.4 → 62.4 |
| 1 / 8 | 1,287 → 1,300 | +1.0% | 8.301 → 10.104 | +21.7% | 503.6 → 448.9 | 771.2 → 774.4 |
| 1 / 32 | 3,711 → 3,618 | -2.5% | 21.491 → 23.982 | +11.6% | 979.9 → 835.2 | 599.5 → 484.7 |
| 10 / 1 | 860 → 621 | -27.8% | 11.107 → 12.745 | +14.7% | 3,001.5 → 359.1 | 2,696.1 → 260.9 |
| 10 / 8 | 6,206 → 4,295 | -30.8% | 70.940 → 81.202 | +14.5% | 21,092.0 → 4,181.1 | 15,366.9 → 2,401.4 |

### Why selective queries still matter

Q4 requests the name, email and phone number of professors in one department.
On LUBM(10) across eight sections Adaptive starts from 41 department members,
checks their type and probes properties for 34 professors. Hypergraph
estimates 2,442 solutions, uses broad hash joins for phone and email and
translates 212,867 distinct terms. The two plans both return exactly 34 rows.
The hypergraph plan calls the dataset only 45 times instead of 144, yet
consumes 218,615 input matches instead of 177. Counting calls alone would
favor the slower plan.

With a single section, Q5 and Q7 scan large type sets. On Q7 the hash plan
receives 99,641 matches, compared with 142 for Adaptive. The
[estimator](../../../src/planner/graph.rs) uses average counts per distinct
value and does not know the frequency of each class or department.
The [search](../../../src/planner/search.rs) prices sequential remote probes
and grouped range reads differently. Exact bounds for a selective starting
pattern and a choice of probe versus full scan after observing its actual
cardinality are worth testing. No router or new heuristic was measured here.

Ten universities, first pass. Full per-query results including repeat,
TTFR, plan IDs, scan counters and logical decoding are in the raw logs.

| Sections | Query | MinIO ms | RustFS ms | GETs | MB | Dataset matches |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Q1 | 10.95 → 11.50 | 5.61 → 5.42 | 12 → 12 | 0.127 → 0.127 | 8 → 8 |
| 1 | Q2 | 429.63 → 51.16 | 350.03 → 35.97 | 173 → 28 | 1.773 → 1.290 | 310,655 → 168,322 |
| 1 | Q3 | 6.59 → 6.83 | 4.61 → 4.63 | 10 → 10 | 0.116 → 0.116 | 12 → 12 |
| 1 | Q4 | 18.76 → 28.98 | 10.83 → 15.17 | 26 → 30 | 0.170 → 0.875 | 177 → 5,858 |
| 1 | Q5 | 15.93 → 45.69 | 13.76 → 28.37 | 16 → 52 | 0.173 → 0.851 | 1,438 → 107,128 |
| 1 | Q6 | 158.44 → 160.14 | 141.16 → 145.66 | 44 → 44 | 0.817 → 0.817 | 99,566 → 99,566 |
| 1 | Q7 | 11.90 → 36.59 | 7.45 → 26.57 | 16 → 52 | 0.168 → 0.868 | 142 → 99,641 |
| 1 | Q8 | 382.13 → 130.88 | 332.23 → 96.22 | 187 → 160 | 2.113 → 2.122 | 214,559 → 214,733 |
| 1 | Q9 | 2,174.01 → 98.21 | 2,118.25 → 92.11 | 97 → 29 | 2.513 → 1.846 | 3,205,150 → 461,307 |
| 1 | Q10 | 10.34 → 10.09 | 4.75 → 5.11 | 11 → 11 | 0.125 → 0.125 | 8 → 8 |
| 1 | Q11 | 48.52 → 24.65 | 25.68 → 15.07 | 60 → 36 | 0.581 → 0.791 | 463 → 3,066 |
| 1 | Q12 | 65.62 → 39.04 | 49.71 → 22.77 | 105 → 62 | 1.009 → 1.265 | 809 → 1,157 |
| 1 | Q13 | 34.54 → 39.71 | 26.29 → 31.63 | 68 → 60 | 0.620 → 0.849 | 66 → 106,442 |
| 1 | Q14 | 125.78 → 113.18 | 114.69 → 115.24 | 35 → 35 | 0.802 → 0.802 | 75,547 → 75,547 |
| 8 | Q1 | 56.89 → 92.48 | 29.34 → 65.95 | 69 → 69 | 0.681 → 5.761 | 8 → 24,023 |
| 8 | Q2 | 2,752.33 → 708.30 | 2,007.56 → 434.52 | 2,250 → 882 | 18.506 → 8.023 | 365,156 → 168,322 |
| 8 | Q3 | 52.41 → 41.95 | 28.63 → 35.84 | 66 → 66 | 0.683 → 0.683 | 12 → 12 |
| 8 | Q4 | 74.81 → 742.23 | 49.48 → 602.20 | 94 → 858 | 0.821 → 8.296 | 177 → 218,615 |
| 8 | Q5 | 109.44 → 193.09 | 71.20 → 171.05 | 76 → 108 | 0.733 → 5.910 | 1,438 → 107,128 |
| 8 | Q6 | 374.25 → 327.79 | 400.91 → 329.50 | 88 → 88 | 5.812 → 5.812 | 99,566 → 99,566 |
| 8 | Q7 | 56.46 → 256.55 | 46.27 → 165.11 | 85 → 140 | 0.739 → 6.073 | 142 → 99,704 |
| 8 | Q8 | 1,472.17 → 688.30 | 1,247.36 → 537.54 | 946 → 619 | 9.614 → 7.275 | 122,783 → 214,733 |
| 8 | Q9 | 10,749.35 → 549.76 | 12,572.04 → 493.35 | 870 → 125 | 16.292 → 7.220 | 461,319 → 461,307 |
| 8 | Q10 | 49.76 → 157.83 | 31.04 → 127.41 | 69 → 101 | 0.681 → 5.893 | 8 → 99,570 |
| 8 | Q11 | 266.42 → 224.74 | 160.99 → 128.17 | 422 → 444 | 2.960 → 2.672 | 463 → 3,066 |
| 8 | Q12 | 367.11 → 376.08 | 249.62 → 198.79 | 576 → 540 | 3.653 → 5.870 | 809 → 7,460 |
| 8 | Q13 | 287.85 → 198.66 | 189.05 → 178.06 | 523 → 183 | 4.014 → 5.962 | 66 → 106,442 |
| 8 | Q14 | 258.23 → 260.26 | 276.28 → 247.84 | 72 → 72 | 5.752 → 5.752 | 75,547 → 75,547 |

### Sensitivity to Q9 and query selection

The original S3 set is Q1, Q2, Q4, Q8, Q9, Q11 and Q12. We also sum
the other 13 queries after excluding only Q9 from the full suite. Both
subsets reuse measured isolated trials. The original seven alone can hide
transfer regressions in the extra queries, particularly Q5 and Q7.

| Store | Universities / sections | Original seven ms | Original seven TTFR ms | GET change | Byte change | All except Q9 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| MinIO | 1 / 1 | 171.3 → 99.8 | 119.6 → 69.5 | -17.6% | +13.2% | 222.0 → 171.2 |
| RustFS | 1 / 1 | 122.1 → 63.9 | 78.7 → 38.2 | -17.6% | +13.2% | 139.3 → 104.4 |
| MinIO | 1 / 8 | 508.8 → 402.2 | 369.7 → 317.5 | -1.8% | +11.2% | 654.0 → 579.8 |
| RustFS | 1 / 8 | 792.1 → 661.8 | 518.0 → 548.2 | -1.8% | +11.2% | 1,098.9 → 969.5 |
| MinIO | 1 / 32 | 884.3 → 694.4 | 668.0 → 540.4 | -8.9% | +6.8% | 1,255.5 → 1,071.4 |
| RustFS | 1 / 32 | 603.3 → 411.6 | 450.0 → 301.6 | -8.9% | +6.8% | 848.6 → 721.4 |
| MinIO | 10 / 1 | 3,178.2 → 407.5 | 2,937.0 → 311.1 | -45.9% | +0.4% | 1,323.1 → 727.1 |
| RustFS | 10 / 1 | 2,873.0 → 284.0 | 2,657.4 → 213.5 | -45.9% | +0.4% | 1,067.9 → 555.5 |
| MinIO | 10 / 8 | 21,149.6 → 4,900.3 | 20,165.4 → 3,985.6 | -32.3% | -14.1% | 7,627.3 → 5,859.4 |
| RustFS | 10 / 8 | 16,178.5 → 2,720.8 | 15,221.2 → 2,273.7 | -32.3% | -14.1% | 4,580.7 → 3,463.4 |

## Disk, shared reader

One process runs each two-pass session. Query order rotates across rounds.
The 13-query control runs a separate session that never sees Q9. The
bootstrap interval resamples whole paired rounds 10,000 times with seed
7301 and is only shown with 20 rounds. These sessions use materialized
results as in the original disk benchmark.

| Universities | Workload | First ms | Repeat ms | Repeat speedup | 95% interval | Repeat wins | Peak MiB |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | [14 queries](disk/1-session/) | 107.1 → 54.8 | 103.5 → 48.6 | 2.13× | 2.12–2.14 | 20/20 | 27.2 → 20.2 |
| 10 | [14 queries](disk/10-session/) | 1,912.4 → 438.2 | 1,896.9 → 376.0 | 4.99× | 4.92–5.07 | 20/20 | 85.0 → 83.3 |
| 10 | [13 queries](disk/10-without9/) | 734.5 → 318.1 | 681.7 → 289.3 | 2.39× | – | 5/5 | 63.8 → 51.5 |

The shared-reader totals pass the disk criteria. On the small graph, Q11
and Q12 still exceeded both 15% and 0.2 ms slowdown on repeat. Q11 took
0.50 → 1.25 ms and Q12 took 0.88 → 1.12 ms. The new plan used 240 and
242 dataset calls instead of two and four, respectively, to yield the same
input matches. No large-graph query crossed both thresholds in either
shared-reader pass.

Eight-section disk checks use the **isolated streaming** protocol. They
are separate from the shared-reader results.

| Universities | Pairs | First ms | Repeat ms | Peak MiB |
| ---: | ---: | ---: | ---: | ---: |
| [1](disk/1-8-stream/) | 5 | 263.1 → 178.2 | 193.2 → 107.6 | 58.7 → 22.9 |
| [10](disk/10-8-stream/) | 1 | 12,538.0 → 1,988.2 | 12,680.4 → 1,428.1 | 216.0 → 131.8 |

## Acceptance and reproducibility

- All **5,412** measured executions matched the SQLite answer columns,
  row counts and SHA-256 of the sorted binding bag including multiplicities.
  The [audit](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/lubm/default_report.py) additionally checks the
  selected planner, fallback reason, bindings, per-worker exit code and budget.
  Every requested Hypergraph join used compact bindings. No query was rewritten.
- The planner-only regression performed 100 searches for each of the 12
  joins on all five layouts, with zero dataset calls, range reads or cached
  data bytes. The largest per-query p95 search was 6.58 µs for 2–4 patterns
  and 91.08 µs for 5–6 patterns. The [6,000 samples](planning/) store
  `[round, query, search_ns]` for each layout. Each p95 uses the 95th
  observation in sorted order. Parsing and execution are outside this check.
- The original comparison criteria call for at least 1.5×
  on the large repeated disk run with the lower 95% bound above one, and
  at most 5% slowdown on the first pass, smaller scale and no-Q9 checks.
  The S3 target is at least 10% shorter time to EOF, at most 5% longer
  TTFR and at most 10% growth in aggregate GETs or bytes per workload.
  The full S3 suite misses the byte criterion in every layout (+11.6%
  to +21.7%). Even the original seven exceed it on the smaller one- and
  eight-section inputs. The latter also missed the TTFR threshold on RustFS
  by a small margin. The decision does not depend on that timing difference.
- The supervisor enforced 256 MiB RSS and 120 seconds per client worker.
  These limits belong to the harness. RSS includes all retained answers,
  allocator and cache memory, and excludes the storage service. We take
  the higher of sampled RSS and the OS high-water mark. Some individual
  selective queries need more memory even when the maximum for the suite
  falls. The estimator does not enforce a runtime cap on hash builds.
- All tests ran on the same Apple Silicon host. MinIO used HTTPS on
  127.0.0.1 port 9000 and temporary RustFS 1.1.0 used a separate loopback
  TLS port. RustFS ran first, followed by MinIO and disk. One early MinIO
  setup failed its free-space check before query execution. After cleanup
  all five layouts ran on each server. Staging used isolated unversioned
  prefixes, read-back verification, deletion and an empty-prefix check.
  Client counters exclude staging and the one catalog GET at open.
  OS and storage caches were not flushed. The repeat retains page caches
  but rebuilds the query-local ID table. This is a local storage comparison.
  Distributed performance and generalization beyond LUBM remain open.
- Runs reused the pinned [one](../../lubm/answers.json) and
  [ten](../../lubm/ten/answers.json) university inputs (173,606 and 2,160,529
  triples) in one default graph. Each additional section has its own object
  and dictionary. Layouts with multiple sections use round-robin lines.
  Runs rotate query order and alternate engines. Query timers include parsing,
  planning, evaluation and row collection. They exclude process startup,
  open, serialization and answer verification. All timings are descriptive
  for this machine. There are only three S3 pairs for the largest layout.

### Verify the archived trials

Each measurement directory includes a manifest and raw gzip-compressed JSONL.
The same binary SHA-256 appears under both engine names in every manifest.
Run from the repository root with Python 3.9 or later.

```sh
H="$PWD/benches/lubm"
for dir in evidence/hypergraph/defaults/*/*/runs.jsonl.gz; do
  dir="$(dirname "$dir")"
  case "$(basename "$dir")" in
    10-*) oracle=evidence/lubm/ten/answers.json ;;
    *) oracle=evidence/lubm/answers.json ;;
  esac
  python3 "$H/default_report.py" "$dir/runs.jsonl.gz" "$oracle" || exit 1
done
```

The report prints paired arrays in Adaptive, Hypergraph order. On disk
`session` and `without9` have shared caches. Their per-query counters
depend on rotation. In `stream` each query has its own fresh worker.

### Repeat the experiment

Follow the [fixture instructions](../../../benches/lubm/README.md) and
[planner setup](../../../HYPERGRAPH.md#reproduction). Set LUBM1 and
LUBM10 to the two generated workspaces with one-section snapshots and
the reference files. Use absolute paths. Set up a disposable unversioned
loopback S3 bucket and local TLS trust as in the planner guide.

```sh
set -eu
H="$PWD/benches/lubm"
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked
cargo build --release --locked --manifest-path "$H/Cargo.toml" --features trace --bin sg-lubm
BIN="$CARGO_TARGET_DIR/release/sg-lubm"
CLI="$CARGO_TARGET_DIR/release/s3graph"
OUT="$(mktemp -d)"
ln -s "$LUBM1" "$OUT/1"
ln -s "$LUBM10" "$OUT/10"
for n in 8 32; do
  python3 "$H/sections.py" "$CLI" "$LUBM1" "$OUT/1-$n" "$n"
done
python3 "$H/sections.py" "$CLI" "$LUBM10" "$OUT/10-8" 8

run_remote_suite() {
  for layout in 1 10 1-8 1-32 10-8; do
    trials=5
    if [ "$layout" = 10-8 ]; then trials=3; fi
    (cd "$OUT/$layout" && python3 "$H/remote_planner.py" "$BIN" "$OUT/$1-$layout" \
      --trials "$trials" --engines s3graph hypergraph)
  done
}
# Call once per local endpoint with the corresponding environment.
run_remote_suite rustfs
# Switch to the local MinIO environment before running the next command.
# run_remote_suite minio

run_disk_suite() {
  (cd "$OUT/$1" && python3 "$H/planner_matrix.py" "$BIN" "$OUT/disk-$1-$3" \
    --trials "$2" --series "$3" --engines s3graph hypergraph)
}
run_disk_suite 1 20 session
run_disk_suite 10 20 session
run_disk_suite 10 5 without9
run_disk_suite 1-8 5 stream
run_disk_suite 10-8 1 stream
for layout in 1 10 1-8 1-32 10-8; do
  HG_LUBM="$OUT/$layout" cargo test --release --locked --test planner_cost \
    planning_only -- --ignored --nocapture
done
```
