# Bound-value estimates and runtime join choices

> Historical reproduction commands below use the [archived benchmark checkout](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028). For new runs use the [Rust runner](../../../benches/native/README.md).

**Both changes reduce the previous Hypergraph transfer on every S3 layout.**
On the 2,160,529-triple graph spread across eight dictionaries the first
pass went from 4.39 to 3.76 s on MinIO and from 3.32 to 2.72 s on RustFS.
Query bytes fell from 81.20 to 51.32 MB on both. Request count barely
changed overall (4,295 to 4,299). Runtime selection alone had the best
first-pass totals here, 3.45 and 2.63 s with 3,778 GETs and 49.06 MB.
On the same graph in one object the two changes saved 2.61 MB, with
little change to the MinIO median (815 to 814 ms).

**The main win was Q4.** On eight sections the new estimate went from
2,442 to 40 rows for 34 actual professors. Estimated rows are still
an approximation. The new plan read 177 input matches instead of 218,615,
using 94 GETs and 0.821 MB instead of 858 GETs and 8.296 MB.
MinIO took 59.3 ms with both changes, compared with 614.7 ms on the prior
planner and 57.5 ms with Adaptive.

**Keep Adaptive as the default for this change.** The new Hypergraph mode
meets the aggregate S3 targets on all ten store/layout combinations.
Relative to Adaptive, first-pass time fell by 18.9–80.9%, TTFR fell by
16.2–91.7%, and bytes fell by 1.4–27.7%. The largest GET increase was
1.0%. This clears the earlier transfer objection. There are still
per-query risks and the same fixtures informed the heuristics.

- The new estimates chose a different tree for Q9 across eight sections.
  It took 475 GETs versus 125 with the old model, still below Adaptive's
  870. The estimate is one row for 2,540 actual results. The cycle guard
  prevents a runtime change of operator, but does not change this join
  order. Q8 also grew from 619 GETs to 778.
- On MinIO with one university and one section Q4 took 31.34 ms versus
  21.68 ms on Adaptive. With 32 sections even the identical Q6 stock path
  varied by more than 15% between the arms. Small differences in timing
  are not evidence of a change in work. The full one-section small MinIO
  suite shows a lower median time for Both than Prior H, but the median
  of paired speedups was only 0.97×.
- The default evaluation compares full workloads, time to first result,
  bytes, requests and individual regressions. It does not claim universal
  speedups, and the old benchmarks remain specific to their recorded builds.

On disk the one-section LUBM(10) repeat improved from 371.7 ms with
prior H to 350.9 ms with both, versus 1,849.0 ms on Adaptive. The paired
speedup over Adaptive was 5.26× (95% bootstrap interval 5.08–5.33×,
20/20 wins). Without Q9 in either pass, the medians were 298.6, 265.5
and 677.2 ms respectively. That separate five-pair control shows the
result does not depend solely on the triangle. The one-section small
repeat ran in 41.8 ms versus 46.1 ms on prior H and 96.1 ms on Adaptive.

### Additional checks

The release suites passed 149 tests with the normal feature set and
131 without default features. Four extra planner cost tests passed,
including the earlier snapshot with no value hints. The W3C regression
runs passed 68 query cases per policy and 61 updates. All 68 delegated
in Hypergraph mode. They cover fallback compatibility. The LUBM answers,
exhaustive cycle comparison and skewed-value test exercise the new
operators directly. Both directions of switching occurred in disk runs.
On the S3 suite the observed changes went from hash to bound probes.

All 6,000 planning-only calls left reader and cache counters at zero.
The largest per-query p95 search was 18.92 µs for two to four patterns
and 235.88 µs for five to six. The earlier series reported 6.58 and
91.08 µs. Those timings come from separate runs without a matched
control. They do not isolate the cause of the increase.

All **13,530** measured answers in the main matrix matched their references.
The exploratory RustFS series contributed another 3,220 verified executions.
Adaptive is the standard reader. Prior H is the Hypergraph control with
the previous model and static join choices. Stats enables bound-value
counts and distinct-count estimates. Runtime enables execution-time
selection with the previous estimates. Both is the new Hypergraph mode.

## All 14 queries

Each layout is labeled by universities / sections. Entries are times in
milliseconds, first pass / repeat. Each pass of the no-Q9 control contains 13 queries.
The other disk sessions share a reader. Remaining rows use isolated streams.

| Store and layout | Rounds | Adaptive | Prior H | Stats | Runtime | Both |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [MinIO 10 / 8](minio/10-8-stream/) | 3 | 15,915.9 / 12,165.1 | 4,392.8 / 1,256.1 | 3,901.0 / 975.1 | 3,445.3 / 1,044.1 | 3,758.6 / 1,026.1 |
| [MinIO 10 / 1](minio/10-stream/) | 5 | 3,579.3 / 2,913.9 | 815.3 / 366.2 | 765.9 / 348.4 | 820.5 / 359.4 | 814.2 / 352.5 |
| [MinIO 1 / 1](minio/1-stream/) | 5 | 490.3 / 138.8 | 379.2 / 65.0 | 386.0 / 62.5 | 378.5 / 51.4 | 359.1 / 56.1 |
| [MinIO 1 / 8](minio/1-8-stream/) | 5 | 738.8 / 208.1 | 669.2 / 103.5 | 680.3 / 105.1 | 598.6 / 84.8 | 576.2 / 81.8 |
| [MinIO 1 / 32](minio/1-32-stream/) | 5 | 1,605.4 / 309.1 | 1,565.2 / 134.4 | 1,481.4 / 136.1 | 1,265.5 / 135.9 | 1,288.3 / 139.5 |
| [RustFS 10 / 8](rustfs/10-8-stream/) | 3 | 14,206.9 / 11,615.4 | 3,319.3 / 1,194.7 | 2,852.6 / 951.7 | 2,631.5 / 964.7 | 2,718.8 / 960.6 |
| [RustFS 10 / 1](rustfs/10-stream/) | 5 | 3,140.3 / 2,757.5 | 619.7 / 336.3 | 578.2 / 318.2 | 610.6 / 329.7 | 602.4 / 318.9 |
| [RustFS 1 / 1](rustfs/1-stream/) | 5 | 178.6 / 98.0 | 117.3 / 47.1 | 114.0 / 46.4 | 108.6 / 43.1 | 110.3 / 42.8 |
| [RustFS 1 / 8](rustfs/1-8-stream/) | 5 | 526.2 / 192.1 | 437.4 / 100.2 | 457.2 / 101.8 | 381.3 / 81.5 | 382.2 / 79.4 |
| [RustFS 1 / 32](rustfs/1-32-stream/) | 5 | 847.5 / 284.8 | 709.7 / 127.4 | 751.6 / 131.6 | 664.2 / 131.0 | 687.6 / 134.0 |
| [Disk 10 / 8](disk/10-8-stream/) | 1 | 12,748.6 / 12,298.3 | 2,026.1 / 1,476.1 | 1,842.6 / 1,381.1 | 1,973.5 / 1,561.5 | 2,066.1 / 1,468.4 |
| [Disk 1 / 8](disk/1-8-stream/) | 5 | 255.5 / 200.4 | 176.9 / 106.8 | 162.8 / 104.2 | 139.9 / 81.4 | 144.7 / 86.9 |
| [Disk 10 / 1 session](disk/10-session/) | 20 | 1,899.3 / 1,849.0 | 434.5 / 371.7 | 420.6 / 354.2 | 440.9 / 373.9 | 425.4 / 350.9 |
| [Disk 10 / 1 no Q9](disk/10-without9/) | 5 | 689.5 / 677.2 | 326.1 / 298.6 | 291.7 / 267.2 | 314.3 / 284.6 | 288.1 / 265.5 |
| [Disk 1 / 1 session](disk/1-session/) | 20 | 100.0 / 96.1 | 51.7 / 46.1 | 49.0 / 43.5 | 44.7 / 41.6 | 47.1 / 41.8 |

### First-pass S3 traffic

GET count / decimal MB for all 14 queries. All counts exclude the one
catalog GET per worker at open. Data bytes include the indexes,
dictionaries and any gaps read during coalescing.

| Store and layout | Adaptive | Prior H | Stats | Runtime | Both |
| --- | ---: | ---: | ---: | ---: | ---: |
| [MinIO 10 / 8](minio/10-8-stream/) | 6,206 / 70.940 | 4,295 / 81.202 | 4,411 / 66.927 | 3,778 / 49.063 | 4,299 / 51.321 |
| [MinIO 10 / 1](minio/10-stream/) | 860 / 11.107 | 621 / 12.745 | 593 / 11.828 | 615 / 9.926 | 591 / 10.136 |
| [MinIO 1 / 1](minio/1-stream/) | 182 / 1.390 | 169 / 1.692 | 161 / 1.574 | 158 / 1.314 | 161 / 1.371 |
| [MinIO 1 / 8](minio/1-8-stream/) | 1,287 / 8.301 | 1,300 / 10.104 | 1,397 / 10.211 | 1,213 / 7.867 | 1,249 / 7.742 |
| [MinIO 1 / 32](minio/1-32-stream/) | 3,711 / 21.491 | 3,618 / 23.982 | 3,924 / 24.163 | 3,499 / 20.255 | 3,749 / 19.354 |
| [RustFS 10 / 8](rustfs/10-8-stream/) | 6,206 / 70.940 | 4,295 / 81.202 | 4,411 / 66.927 | 3,778 / 49.063 | 4,299 / 51.321 |
| [RustFS 10 / 1](rustfs/10-stream/) | 860 / 11.107 | 621 / 12.745 | 593 / 11.828 | 615 / 9.926 | 591 / 10.136 |
| [RustFS 1 / 1](rustfs/1-stream/) | 182 / 1.390 | 169 / 1.692 | 161 / 1.574 | 158 / 1.314 | 161 / 1.371 |
| [RustFS 1 / 8](rustfs/1-8-stream/) | 1,287 / 8.301 | 1,300 / 10.104 | 1,397 / 10.211 | 1,213 / 7.867 | 1,249 / 7.742 |
| [RustFS 1 / 32](rustfs/1-32-stream/) | 3,711 / 21.491 | 3,618 / 23.982 | 3,924 / 24.163 | 3,499 / 20.255 | 3,749 / 19.354 |

### Peak worker RSS in MiB

| Store and layout | Adaptive | Prior H | Stats | Runtime | Both |
| --- | ---: | ---: | ---: | ---: | ---: |
| [MinIO 10 / 8](minio/10-8-stream/) | 241.4 | 145.7 | 136.1 | 138.5 | 139.1 |
| [MinIO 10 / 1](minio/10-stream/) | 61.3 | 42.4 | 40.4 | 40.6 | 42.9 |
| [MinIO 1 / 1](minio/1-stream/) | 30.7 | 18.5 | 18.9 | 18.8 | 19.7 |
| [MinIO 1 / 8](minio/1-8-stream/) | 61.2 | 34.2 | 31.5 | 33.9 | 31.4 |
| [MinIO 1 / 32](minio/1-32-stream/) | 67.7 | 38.4 | 37.8 | 37.9 | 38.3 |
| [RustFS 10 / 8](rustfs/10-8-stream/) | 237.2 | 138.0 | 139.0 | 139.6 | 141.4 |
| [RustFS 10 / 1](rustfs/10-stream/) | 60.1 | 40.8 | 41.8 | 39.9 | 40.9 |
| [RustFS 1 / 1](rustfs/1-stream/) | 25.4 | 18.4 | 18.2 | 18.1 | 17.9 |
| [RustFS 1 / 8](rustfs/1-8-stream/) | 60.9 | 34.2 | 32.3 | 32.9 | 33.4 |
| [RustFS 1 / 32](rustfs/1-32-stream/) | 67.4 | 35.8 | 37.3 | 35.9 | 37.0 |
| [Disk 10 / 8](disk/10-8-stream/) | 215.3 | 134.0 | 132.6 | 137.0 | 133.5 |
| [Disk 1 / 8](disk/1-8-stream/) | 56.1 | 27.8 | 28.5 | 27.7 | 27.9 |
| [Disk 10 / 1 session](disk/10-session/) | 88.3 | 79.1 | 82.5 | 81.3 | 83.1 |
| [Disk 10 / 1 no Q9](disk/10-without9/) | 59.8 | 51.7 | 58.4 | 52.8 | 52.9 |
| [Disk 1 / 1 session](disk/1-session/) | 26.3 | 20.4 | 19.6 | 18.2 | 20.3 |

### Time to first row in ms, first pass

| Store and layout | Adaptive | Prior H | Stats | Runtime | Both |
| --- | ---: | ---: | ---: | ---: | ---: |
| [MinIO 10 / 8](minio/10-8-stream/) | 14,013.9 | 2,670.3 | 2,228.2 | 2,115.9 | 2,259.4 |
| [MinIO 10 / 1](minio/10-stream/) | 3,003.5 | 360.3 | 350.8 | 366.6 | 335.9 |
| [MinIO 1 / 1](minio/1-stream/) | 345.3 | 285.8 | 274.7 | 266.2 | 251.0 |
| [MinIO 1 / 8](minio/1-8-stream/) | 488.2 | 452.7 | 416.8 | 417.7 | 399.3 |
| [MinIO 1 / 32](minio/1-32-stream/) | 1,110.0 | 1,043.2 | 973.7 | 893.1 | 883.2 |
| [RustFS 10 / 8](rustfs/10-8-stream/) | 12,697.0 | 1,853.6 | 1,625.5 | 1,542.1 | 1,612.0 |
| [RustFS 10 / 1](rustfs/10-stream/) | 2,666.5 | 242.2 | 234.2 | 258.7 | 259.4 |
| [RustFS 1 / 1](rustfs/1-stream/) | 106.8 | 66.5 | 63.2 | 61.8 | 62.0 |
| [RustFS 1 / 8](rustfs/1-8-stream/) | 324.1 | 277.6 | 270.7 | 254.2 | 248.8 |
| [RustFS 1 / 32](rustfs/1-32-stream/) | 532.4 | 452.6 | 472.1 | 439.8 | 446.0 |

### Comparison with Adaptive

Deltas use ratios of medians for the full suite. Negative means lower.
The last two columns compare the original seven-query subset separately.
TTFR and time to EOF use the first pass.

| Store and layout | EOF | TTFR | GETs | Bytes | 7 GETs | 7 bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [MinIO 10 / 8](minio/10-8-stream/) | -76.4% | -83.9% | -30.7% | -27.7% | -36.5% | -37.4% |
| [MinIO 10 / 1](minio/10-stream/) | -77.3% | -88.8% | -31.3% | -8.7% | -40.6% | -11.7% |
| [MinIO 1 / 1](minio/1-stream/) | -26.8% | -27.3% | -11.5% | -1.4% | -18.5% | -2.2% |
| [MinIO 1 / 8](minio/1-8-stream/) | -22.0% | -18.2% | -3.0% | -6.7% | -2.7% | -3.0% |
| [MinIO 1 / 32](minio/1-32-stream/) | -19.7% | -20.4% | +1.0% | -9.9% | +2.3% | -1.3% |
| [RustFS 10 / 8](rustfs/10-8-stream/) | -80.9% | -87.3% | -30.7% | -27.7% | -36.5% | -37.4% |
| [RustFS 10 / 1](rustfs/10-stream/) | -80.8% | -90.3% | -31.3% | -8.7% | -40.6% | -11.7% |
| [RustFS 1 / 1](rustfs/1-stream/) | -38.2% | -41.9% | -11.5% | -1.4% | -18.5% | -2.2% |
| [RustFS 1 / 8](rustfs/1-8-stream/) | -27.4% | -23.3% | -3.0% | -6.7% | -2.7% | -3.0% |
| [RustFS 1 / 32](rustfs/1-32-stream/) | -18.9% | -16.2% | +1.0% | -9.9% | +2.3% | -1.3% |

### Observed join decisions

Median sums across the first pass. Hits count section/constant pairs
that had a stored hint. Checks include operators kept by the cycle guard.
A hash-to-probe change can increase dataset calls while reducing total I/O.

| Store and layout | Hits | Checks | Hash → probe | Probe → hash | Prior H matches | Both matches |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [MinIO 10 / 8](minio/10-8-stream/) | 128 | 29 | 7 | 0 | 1,685,495 | 1,025,027 |
| [MinIO 10 / 1](minio/10-stream/) | 16 | 28 | 5 | 0 | 1,342,795 | 1,025,041 |
| [MinIO 1 / 1](minio/1-stream/) | 20 | 27 | 7 | 0 | 154,398 | 88,558 |
| [MinIO 1 / 8](minio/1-8-stream/) | 154 | 28 | 9 | 0 | 154,398 | 88,544 |
| [MinIO 1 / 32](minio/1-32-stream/) | 532 | 28 | 9 | 0 | 155,377 | 96,874 |
| [RustFS 10 / 8](rustfs/10-8-stream/) | 128 | 29 | 7 | 0 | 1,685,495 | 1,025,027 |
| [RustFS 10 / 1](rustfs/10-stream/) | 16 | 28 | 5 | 0 | 1,342,795 | 1,025,041 |
| [RustFS 1 / 1](rustfs/1-stream/) | 20 | 27 | 7 | 0 | 154,398 | 88,558 |
| [RustFS 1 / 8](rustfs/1-8-stream/) | 154 | 28 | 9 | 0 | 154,398 | 88,544 |
| [RustFS 1 / 32](rustfs/1-32-stream/) | 532 | 28 | 9 | 0 | 155,377 | 96,874 |
| [Disk 10 / 8](disk/10-8-stream/) | 128 | 28 | 2 | 0 | 997,117 | 881,614 |
| [Disk 1 / 8](disk/1-8-stream/) | 154 | 27 | 1 | 2 | 113,584 | 80,976 |
| [Disk 10 / 1 session](disk/10-session/) | 16 | 28 | 0 | 1 | 779,420 | 880,642 |
| [Disk 10 / 1 no Q9](disk/10-without9/) | 13 | 24 | 0 | 1 | 437,374 | 538,596 |
| [Disk 1 / 1 session](disk/1-session/) | 20 | 27 | 0 | 2 | 78,798 | 80,962 |

## Where plans changed

The next tables show the ten-university, eight-section workload.
Each cell is median first-pass ms / GETs. The final column shows
the actual row count. Q6 and Q14 are controls.

### MinIO

| Query | Adaptive | Prior H | Stats | Runtime | Both | Rows |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Q01 | 52.6 / 69 | 70.2 / 69 | 87.1 / 69 | 42.5 / 69 | 45.1 / 69 | 4 |
| Q02 | 2,342.1 / 2,250 | 588.6 / 882 | 552.4 / 883 | 545.7 / 882 | 565.9 / 883 | 28 |
| Q03 | 36.3 / 66 | 38.9 / 66 | 50.3 / 66 | 37.8 / 66 | 37.1 / 66 | 6 |
| Q04 | 57.5 / 94 | 614.7 / 858 | 116.5 / 126 | 65.5 / 106 | 59.3 / 94 | 34 |
| Q05 | 84.1 / 76 | 207.0 / 108 | 185.5 / 108 | 89.4 / 76 | 93.8 / 76 | 719 |
| Q06 | 369.4 / 88 | 424.4 / 88 | 421.0 / 88 | 348.7 / 88 | 383.8 / 88 | 99,566 |
| Q07 | 52.4 / 85 | 180.4 / 140 | 66.8 / 86 | 53.3 / 85 | 65.5 / 86 | 67 |
| Q08 | 1,501.0 / 946 | 558.3 / 619 | 635.3 / 862 | 539.9 / 619 | 647.0 / 778 | 7,790 |
| Q09 | 10,271.4 / 870 | 527.7 / 125 | 665.4 / 475 | 538.1 / 125 | 663.2 / 475 | 2,540 |
| Q10 | 40.6 / 69 | 141.7 / 101 | 48.0 / 69 | 38.0 / 69 | 40.8 / 69 | 4 |
| Q11 | 224.7 / 422 | 204.0 / 444 | 196.7 / 444 | 225.0 / 422 | 197.9 / 444 | 224 |
| Q12 | 397.3 / 576 | 274.8 / 540 | 267.3 / 540 | 323.5 / 576 | 328.9 / 576 | 15 |
| Q13 | 271.0 / 523 | 189.5 / 183 | 266.2 / 523 | 265.1 / 523 | 268.1 / 523 | 33 |
| Q14 | 294.5 / 72 | 286.0 / 72 | 294.9 / 72 | 262.0 / 72 | 297.6 / 72 | 75,547 |

### RustFS

| Query | Adaptive | Prior H | Stats | Runtime | Both | Rows |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Q01 | 27.0 / 69 | 60.4 / 69 | 62.0 / 69 | 27.2 / 69 | 27.0 / 69 | 4 |
| Q02 | 1,858.1 / 2,250 | 414.7 / 882 | 427.0 / 883 | 414.7 / 882 | 421.3 / 883 | 28 |
| Q03 | 26.4 / 66 | 25.6 / 66 | 26.4 / 66 | 25.6 / 66 | 25.5 / 66 | 6 |
| Q04 | 44.6 / 94 | 486.3 / 858 | 83.1 / 126 | 46.6 / 106 | 42.7 / 94 | 34 |
| Q05 | 72.9 / 76 | 149.3 / 108 | 146.8 / 108 | 64.0 / 76 | 64.4 / 76 | 719 |
| Q06 | 280.8 / 88 | 291.9 / 88 | 281.4 / 88 | 323.4 / 88 | 304.3 / 88 | 99,566 |
| Q07 | 37.3 / 85 | 147.0 / 140 | 36.9 / 86 | 38.7 / 85 | 37.2 / 86 | 67 |
| Q08 | 1,127.6 / 946 | 426.8 / 619 | 515.0 / 862 | 443.9 / 619 | 497.2 / 778 | 7,790 |
| Q09 | 9,882.0 / 870 | 430.7 / 125 | 512.3 / 475 | 408.6 / 125 | 502.3 / 475 | 2,540 |
| Q10 | 27.0 / 69 | 126.9 / 101 | 26.7 / 69 | 26.2 / 69 | 26.9 / 69 | 4 |
| Q11 | 164.3 / 422 | 135.4 / 444 | 134.0 / 444 | 158.1 / 422 | 134.9 / 444 | 224 |
| Q12 | 247.6 / 576 | 194.5 / 540 | 197.2 / 540 | 240.5 / 576 | 238.6 / 576 | 15 |
| Q13 | 187.3 / 523 | 166.1 / 183 | 191.5 / 523 | 187.3 / 523 | 187.5 / 523 | 33 |
| Q14 | 225.3 / 72 | 223.6 / 72 | 227.7 / 72 | 226.6 / 72 | 223.2 / 72 | 75,547 |

### Guard for remote cycles

The first, unguarded RustFS series exposed scattered subject lookups after
closing a cycle. The final run preserves the planned remote hash scan in
that case. The table compares counts across separate runs on identical
objects. The guard does not change the planned order. The initial RustFS
measurements informed the implementation and are exploratory.

| Layout | Q2 GETs before | Q2 GETs after | Q9 GETs before | Q9 GETs after |
| --- | ---: | ---: | ---: | ---: |
| 10 / 8 | 1163 | 883 | 475 | 475 |
| 10 / 1 | 93 | 28 | 29 | 29 |
| 1 / 1 | 8 | 8 | 63 | 12 |
| 1 / 8 | 105 | 105 | 178 | 106 |
| 1 / 32 | 242 | 242 | 323 | 323 |

### Catalog cost

Stored bytes, including compression when selected. All five arms read
the new catalog. The prior column comes from the previous study.

| Universities / sections | Prior | With hints | Extra bytes | RDF object bytes |
| --- | ---: | ---: | ---: | ---: |
| 1 / 1 | 1,198 | 3,811 | 2,613 | 1,635,528 |
| 1 / 8 | 4,421 | 7,447 | 3,026 | 2,537,840 |
| 1 / 32 | 12,209 | 18,049 | 5,840 | 3,166,206 |
| 10 / 1 | 1,236 | 3,881 | 2,645 | 21,452,909 |
| 10 / 8 | 4,542 | 12,712 | 8,170 | 29,447,541 |

## What changed

The [writer](../../../src/cardinality.rs) keeps counts of frequent bound
subjects and objects per predicate and section. It consumes the two
existing sorted passes and resolves selected term fingerprints during
dictionary encoding. The [binary extension](../../../FORMAT.md#bound-value-statistics)
is optional and read directly from borrowed bytes. Old catalogs remain
readable. New readers can always use the old average on a miss. An old
reader that does not know the new flag will reject a catalog with hints.
A snapshot must be rebuilt to populate missing hints.

The estimates arm uses those counts and estimates one distinct value per
row on the free side of a bound pattern. A column that is unique within
each section is estimated disjoint across sections. That assumption can
be wrong. A masked triple can still contribute to the statistics and two
sections can share a triple. Scans verify RDF identity and live masks.

The runtime arm compares the observed size of the left input with the
estimated work for the right scan. It can switch between a hash join
and bound lookups before touching the right side. It moves at most 1,025
compact rows per eligible operator into a lookahead buffer. It never
restarts a scan, discards a binding, or uses an estimate to skip a result.
A new hash build requires all left rows to fit within 1,024 entries.
Previously planned builds keep their original memory behavior. The
[planner notes](../../../HYPERGRAPH.md#implementation-and-boundaries)
give the threshold, cycle guard and scope restrictions.

## Measurements and verification

All five arms used the same release worker, object bytes, catalog, answer
policy and cache settings within a layout. The four Hypergraph arms used
compact IDs, with translation when dictionaries differed. The two
single-pattern queries Q6 and Q14 used the stock executor throughout.
The larger catalog is present even in the controls, where its new hints
are ignored. The catalog comparison separately reports the change in open
bytes. No RDF object changed relative to the earlier two-arm study. Rebuilding
the ten-university eight-section fixture with the final CLI reproduced
the complete catalog and all eight data objects byte for byte.

Each S3 query ran twice in its own process against local TLS endpoints.
MinIO used 127.0.0.1 port 9000. RustFS 1.1.0 ran on a separate loopback
port in temporary storage. Remote staging used an isolated prefix per
layout, verified uploaded content, deleted the staged objects and checked
that the prefix was empty. No external S3 endpoint was used. These tests
do not model a WAN, multiple nodes, write contention or service memory.

The disk sessions rotate all queries on one reader. The separate
without-Q9 sessions omit Q9 from both passes including cache warmup.
The isolated disk streams use the same grouping as S3. Timers start
before query execution and include parsing, planning, evaluation and
collection through the final row. They exclude worker startup, reader
open, JSON serialization and verification. First pass means a fresh
reader for each S3 query. The storage service and OS can have warm caches.
All repeated S3 queries in all five arms made zero additional GETs.
TTFR sums time to first row for nonempty results. MB is decimal and MiB
is binary. Query GETs and bytes exclude reader open. The runner measures
peak client RSS using the higher of OS high-water RSS and sampled RSS,
including answer collection. It stops a worker above 256 MiB or 120 s.

Tables show medians of per-round sums. Per-query medians need not add
up to the median total. Pairwise speedups in the audit use the median
of matched ratios. Confidence intervals on twenty-round aggregates use
10,000 paired bootstrap samples. Each timed row set was checked against
the stored SQLite reference including variables, row count and the SHA-256
of sorted bindings with multiplicity. Scope is the supplied closure,
not inference during query evaluation. Neither backend is a held-out
workload. The guard was motivated by the first RustFS sweep. The aggregate S3 targets are at least 10%
less time to EOF, at most 5% longer TTFR and at most 10% more GETs or
bytes versus Adaptive. The original seven-query subset is Q1, Q2, Q4,
Q8, Q9, Q11 and Q12. The 20-round large disk target is at least 1.5×
on the second pass with a paired lower 95% bound above one. The per-query
screen checks slowdowns above both 15% and 0.2 ms.

### Verify the evidence

Every result directory contains a manifest and gzip-compressed raw
workers. The audit also checks the input, query, object and reference
hashes against the [previous manifests](../defaults/README.md).
The preliminary RustFS sweep is kept separately under [unguarded](unguarded/).
It predates the remote cycle guard and two lookahead shortcuts for empty
inputs and cases that cannot switch. Its times are excluded from the
final summaries.

```sh
set -eu
for store in rustfs minio disk; do
  for dir in evidence/hypergraph/feedback/"$store"/*; do
    case "$(basename "$dir")" in
      10-*) oracle=evidence/lubm/ten/answers.json ;;
      *) oracle=evidence/lubm/answers.json ;;
    esac
    python3 benches/lubm/feedback_report.py "$dir/runs.jsonl.gz" "$oracle" \
      --previous "evidence/hypergraph/defaults/$store/$(basename "$dir")/manifest.json"
  done
done
```

### Repeat the experiment

Use [the LUBM guide](../../../benches/lubm/README.md) to generate LUBM1
and LUBM10 with matching common.nt, input.json, queries and answers.json.
Use absolute paths. The one-section snapshots must be built by this writer.
Set up local TLS trust and a disposable unversioned loopback S3 bucket
for each remote backend as in the [planner guide](../../../HYPERGRAPH.md).

```sh
set -eu
H="$PWD/benches/lubm"
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked
cargo build --release --locked --manifest-path "$H/Cargo.toml" --features trace --bin sg-lubm
BIN="$CARGO_TARGET_DIR/release/sg-lubm"
CLI="$CARGO_TARGET_DIR/release/s3graph"
OUT="$(mktemp -d)"
for scale in 1 10; do
  if [ "$scale" = 1 ]; then src="$LUBM1"; else src="$LUBM10"; fi
  mkdir "$OUT/$scale"
  for item in common.nt input.json queries answers.json; do
    ln -s "$src/$item" "$OUT/$scale/$item"
  done
  "$CLI" build "$OUT/$scale/snapshot" "$OUT/$scale/common.nt"
done
for n in 8 32; do
  python3 "$H/sections.py" "$CLI" "$LUBM1" "$OUT/1-$n" "$n"
done
python3 "$H/sections.py" "$CLI" "$LUBM10" "$OUT/10-8" 8
run_remote_suite() {
  for layout in 10-8 1 10 1-8 1-32; do
    trials=5
    if [ "$layout" = 10-8 ]; then trials=3; fi
    (cd "$OUT/$layout" && python3 "$H/remote_planner.py" "$BIN" "$OUT/$1-$layout" \
      --trials "$trials" --engines s3graph hg-base hg-stats hg-switch hypergraph)
  done
}
# Configure one local endpoint at a time, then call its suite.
# run_remote_suite rustfs
# run_remote_suite minio
run_disk_suite() {
  (cd "$OUT/$1" && python3 "$H/planner_matrix.py" "$BIN" "$OUT/disk-$1-$3" \
    --trials "$2" --series "$3" --engines s3graph hg-base hg-stats hg-switch hypergraph)
}
run_disk_suite 1 20 session
run_disk_suite 10 20 session
run_disk_suite 10 5 without9
run_disk_suite 1-8 5 stream
run_disk_suite 10-8 1 stream
```

For the planning-only checks, pass each rebuilt fixture directory to the
ignored test. The archived arrays in [planning](planning/) contain
`[trial, query, search_ns]`. These exclude parsing and estimate collection.
The test asserts zero data reads, bytes, GETs, dataset calls and cache use.

```sh
for layout in 1 10 1-8 1-32 10-8; do
  HG_LUBM="$OUT/$layout" cargo test --release --locked --test planner_cost \
    planning_only -- --ignored --nocapture
done
```
