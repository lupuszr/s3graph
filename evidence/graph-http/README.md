# HTTP graph workloads on Linux ARM64

[Reproduction](../../benches/native/GRAPH_HTTP.md) · [Raw client samples](trials.jsonl) · [Aggregates with individual runs](summary.json)

Four vCPUs and 3 GiB assigned to a disposable Ubuntu 24.04 VM on Apple Silicon. Each engine ran separately on loopback using the same Linux filesystem. Object-store runs each started an empty local RustFS 1.1.0 over HTTPS, without artificial delays. Fluree 5.0.3 ran only on local files. HydraDB 0.6.0 used its default experimental Cypher engine. s3graph 0.4.0 used commit `43b8d954e242d783aeeac061961b43b124bf3781` with `--shared-inserts --persistent-reverse-index`. This is a comparison of application operations. The requests and query languages differ. No private workloads are included.

Rows show wall time for a whole write group and per-request time for a repeated read. Read time includes transfer of all IDs. It excludes client parsing and verification. Each run takes the median of five repeats after one initial request at that depth. CPU and peak RSS cover the whole phase, including all six calls for a read. CPU includes storage. The combined peak samples both processes at the same time. CPU accounting uses 10 ms ticks. Values below a tick can appear as zero. Disk is the final allocated size of the server data directory for each workload, including RustFS metadata, excluding the separate query cache.

For three-run groups the middle observation is shown with the minimum and maximum. The host was shared and busy. Timing varied substantially across runs, especially for small writes. Treat close results with overlapping ranges as inconclusive. The large graph and syntax control have one trial per configuration. The large sweep ran HydraDB first. The smaller comparisons changed engine order. The first write round was often much slower than later rounds. No runs were discarded based on speed. These measurements do not establish production S3 latency or equal durability under sudden power loss.

## RustFS · 780 single-edge updates

| Group | Server | Runs | Time (ms) | Range (ms) | DB peak MiB | Combined peak MiB | CPU ms |
|---|---|---:|---:|---:|---:|---:|---:|
| 12 new edges | s3graph | 3 | 126.3 | 100.3–576.7 | 16.5 | 198.5 | 70 |
| 12 new edges | HydraDB | 3 | 354.8 | 314.4–392.6 | 43.9 | 237.3 | 150 |
| 256 serial adds | s3graph | 3 | 1,859 | 1,485.4–10,083.6 | 17.4 | 204.4 | 620 |
| 256 serial adds | HydraDB | 3 | 6,278.8 | 6,202.4–9,811.3 | 49.6 | 246.6 | 2,070 |
| 256 adds, 8 clients | s3graph | 3 | 963.5 | 683.2–4,038.4 | 21.4 | 214.9 | 1,020 |
| 256 adds, 8 clients | HydraDB | 3 | 984 | 924.9–1,935.4 | 65.4 | 262.7 | 540 |
| 256 serial changes | s3graph | 3 | 2,503 | 2,167.6–11,986.1 | 26.1 | 221.1 | 1,890 |
| 256 serial changes | HydraDB | 3 | 6,327.2 | 6,051.8–11,660.6 | 68.4 | 265.7 | 2,130 |

Final storage in MiB, s3graph 14.7, HydraDB 18.4.

## RustFS · 200,000 edges, 10,000 endpoints

| Group | Server | Runs | Time (ms) | Range (ms) | DB peak MiB | Combined peak MiB | CPU ms |
|---|---|---:|---:|---:|---:|---:|---:|
| Batch import | s3graph | 1 | 2,368.4 | — | 21 | 208.6 | 1,260 |
| Batch import | HydraDB | 1 | 38,877.7 | — | 225.1 | 450.4 | 48,210 |
| 1 hop | s3graph | 1 | 16.5 | — | 28.8 | 223.5 | 310 |
| 1 hop | HydraDB | 1 | 1,761.8 | — | 123.6 | 373.5 | 6,800 |
| 5 hops | s3graph | 1 | 3,771.3 | — | 32.2 | 229 | 23,570 |
| 5 hops | HydraDB | 1 | 4,920 | — | 176.6 | 427 | 33,200 |
| 10 hops | s3graph | 1 | 8,961.3 | — | 33 | 230.1 | 55,940 |
| 10 hops | HydraDB | 1 | 8,286.8 | — | 221 | 456.4 | 50,410 |
| 20 hops | s3graph | 1 | 18,884.6 | — | 34.3 | 230.5 | 111,090 |
| 20 hops | HydraDB | 1 | 14,823 | — | 326.5 | 556.4 | 101,870 |

Final storage in MiB, s3graph 11.4, HydraDB 34.6.

## RustFS · 5,120 edges, 256 endpoints

| Group | Server | Runs | Time (ms) | Range (ms) | DB peak MiB | Combined peak MiB | CPU ms |
|---|---|---:|---:|---:|---:|---:|---:|
| Batch import | s3graph | 3 | 180.5 | 136.4–220.4 | 17.4 | 200.9 | 90 |
| Batch import | HydraDB | 3 | 248.8 | 246.6–661.8 | 78.2 | 270.8 | 240 |
| 1 hop | s3graph | 3 | 7.382 | 2.729–12.4 | 18.3 | 203.6 | 130 |
| 1 hop | HydraDB | 3 | 59.9 | 55.9–74.9 | 55.4 | 255.7 | 120 |
| 5 hops | s3graph | 3 | 21.9 | 13.5–43.6 | 18.8 | 204.3 | 150 |
| 5 hops | HydraDB | 3 | 104.7 | 99.5–131.9 | 59.9 | 260.7 | 370 |
| 10 hops | s3graph | 3 | 38.1 | 24.7–59.8 | 19.4 | 205 | 250 |
| 10 hops | HydraDB | 3 | 158.2 | 157.1–170.1 | 60.8 | 261.1 | 720 |
| 20 hops | s3graph | 3 | 77.4 | 41.8–101.1 | 20.1 | 205.8 | 480 |
| 20 hops | HydraDB | 3 | 299.8 | 248.5–375.5 | 62.9 | 264.8 | 1,760 |

Final storage in MiB, s3graph 8.309, HydraDB 8.941.

## Local disk · 780 single-edge updates

| Group | Server | Runs | Time (ms) | Range (ms) | DB peak MiB | Combined peak MiB | CPU ms |
|---|---|---:|---:|---:|---:|---:|---:|
| 12 new edges | s3graph | 3 | 92.6 | 68.3–1,012.5 | 12.9 | 12.9 | 0 |
| 12 new edges | HydraDB | 3 | 319.5 | 298.7–556.8 | 40 | 40 | 40 |
| 12 new edges | Fluree | 3 | 29.9 | 22.2–292.7 | 122.7 | 122.7 | 50 |
| 256 serial adds | s3graph | 3 | 1,703.4 | 1,575.1–7,321.4 | 13.9 | 13.9 | 420 |
| 256 serial adds | HydraDB | 3 | 6,356.6 | 6,347–7,446.7 | 48.3 | 48.3 | 720 |
| 256 serial adds | Fluree | 3 | 312.7 | 262.3–8,300.5 | 213.2 | 213.2 | 460 |
| 256 adds, 8 clients | s3graph | 3 | 1,815.3 | 1,016–7,901.1 | 17.3 | 17.3 | 860 |
| 256 adds, 8 clients | HydraDB | 3 | 1,163.1 | 1,088.5–1,284.9 | 63.5 | 63.5 | 590 |
| 256 adds, 8 clients | Fluree | 3 | 250.8 | 241.5–13,759.2 | 255.9 | 255.9 | 410 |
| 256 serial changes | s3graph | 3 | 3,581.6 | 2,683.5–17,416.9 | 21.9 | 21.9 | 2,430 |
| 256 serial changes | HydraDB | 3 | 6,315.7 | 6,228.2–7,036.5 | 65.8 | 65.8 | 970 |
| 256 serial changes | Fluree | 3 | 343.4 | 296.5–9,300.2 | 284.1 | 284.1 | 580 |

Final storage in MiB, s3graph 26.8, HydraDB 5.305, Fluree 6.699.

## Local disk · 5,120 edges, 256 endpoints

| Group | Server | Runs | Time (ms) | Range (ms) | DB peak MiB | Combined peak MiB | CPU ms |
|---|---|---:|---:|---:|---:|---:|---:|
| Batch import | s3graph | 3 | 53.9 | 40–124.4 | 13.6 | 13.6 | 20 |
| Batch import | HydraDB | 3 | 276.2 | 275.6–406.8 | 74.8 | 74.8 | 290 |
| Batch import | Fluree | 3 | 95.7 | 46.1–732.5 | 144.4 | 144.4 | 120 |
| 1 hop | s3graph | 3 | 1.588 | 1.559–4.571 | 14 | 14 | 20 |
| 1 hop | HydraDB | 3 | 59.1 | 54.5–99.1 | 54.1 | 54.1 | 50 |
| 1 hop | Fluree | 3 | 0.402 | 0.336–1.185 | 139.7 | 139.7 | 10 |
| 5 hops | s3graph | 3 | 11.5 | 8.871–13.4 | 14.5 | 14.5 | 80 |
| 5 hops | HydraDB | 3 | 109.6 | 103.2–263.6 | 58.5 | 58.5 | 390 |
| 5 hops | Fluree | 3 | 3.571 | 3.386–3.762 | 139.8 | 139.8 | 20 |
| 10 hops | s3graph | 3 | 20.8 | 18.6–32.3 | 15 | 15 | 150 |
| 10 hops | HydraDB | 3 | 182 | 162.5–341.3 | 60.7 | 60.7 | 800 |
| 10 hops | Fluree | 3 | 7.409 | 7.394–8.74 | 139.1 | 139.1 | 50 |
| 20 hops | s3graph | 3 | 46.9 | 38.7–91.5 | 15.6 | 15.6 | 290 |
| 20 hops | HydraDB | 3 | 300.5 | 280.5–490.1 | 64 | 64 | 1,660 |
| 20 hops | Fluree | 3 | 17 | 16.9–18.7 | 148.6 | 148.6 | 110 |

Final storage in MiB, s3graph 0.109, HydraDB 0.676, Fluree 0.555.

## Verification and limits

Every write trial must match all 524 surviving directed edges twice, including after a process restart. The trace runs on one growing graph, starting with 12 single-edge creations and ending with alternating deletes and inserts. The two 256-add phases use distinct edges. Their database states at the start differ. The whole trace uses one server, including in the eight-client phase. A retained property-graph vertex with no relationships does not count as a surviving edge.

The path test starts from an empty store and creates disjoint chains with one shared source. Every read compares exact IDs with multiplicity at one depth. The small load uses five batches of 1,024. The large load uses 200 batches of 1,000. An excluded setup probe with 2,560 items returned HTTP 429 from HydraDB (1,024-item batch limit). HydraDB confirms publication of the expected edge count before reads. Its offline indexer resources and elapsed time are excluded from the import and query numbers. The first request after a database restart is the one-hop query. Local data and OS caches may still be populated.

The large HydraDB trial exceeded a 210-second outer harness budget covering load, indexing, restart, all 24 reads, and shutdown. The watchdog was paused to allow the run to finish. Its wrapper reported a timeout on resumption. The raw trial is flagged accordingly. All 24 HTTP responses were received and verified, and the final allocated-byte record was produced. No individual query deadline was raised.

The [HydraDB sample](hydra-plan.jsonl) covers 19 slow query plan records including the first 20-hop request. The reported CSC lookups and internal storage calls are not counts of HTTP GETs. [s3graph metrics](s3graph-metrics.jsonl) were sampled during requests 15 through 24. Polling is outside the benchmark HTTP client and may add small overhead. Its RDF read counter stayed at 400 while metadata reads continued.

## HydraDB single-hop control

An exact-length Cypher expansion can choose a different plan from a direct relationship. On fresh graphs, run the direct spelling first, then the quantified spelling. The table below gives the repeated median for each. Neither control replaces the observations in the depth sweeps.

| Edges | s3graph direct (ms) | HydraDB direct (ms) | HydraDB quantified (ms) | s3graph load (ms) | HydraDB load (ms) |
|---:|---:|---:|---:|---:|---:|
| 5,120 | 6.585 | 55.7 | 55.5 | 96.9 | 275.1 |
| 200,000 | 20.3 | 766.7 | 542.5 | 2,499.7 | 16,924.8 |

Both servers received a fresh copy of each graph for these controls. A single predicate is already the direct SPARQL form. The second large load changed from 38.88 s to 16.92 s on HydraDB and from 2.37 s to 2.50 s on s3graph. The load advantage in this workload ranges from 6.8× to 16.4×.

## Executables

The benchmark used native Linux arm64 binaries. The HydraDB executables and GraphBLAS came from the [published image](https://github.com/hydra-db/hydradb/releases/tag/v0.6.0). The s3graph server and client were cross-compiled with Rust 1.93.0 and Zig 0.14.1 in release mode. The server executable was unchanged across all trials. The client gained a separate direct-edge control after the primary sweep.

| File | SHA-256 |
|---|---|
| s3graph | `52bad1ba84c580a74b91a1da25dab1f959ae7970f64e03f03bbd3528166cbff6` |
| graph-node | `5c98ea2d89d6a469743599f687efd8a73482225b0319e9a1df1607b7c4052f69` |
| graph-indexer | `2d9ba65ebaa14e78085caff498bac2bd9fa7808fc483191cf313536b9355deb3` |
| fluree | `ababfef4795671d27851dd10e372907b657892c1e83b8f2943a1382e53964716` |
| rustfs | `2ecfd96c0b1e5394f9f0843342277ef4b7b4997260660055c0366ed6c8c0065f` |
