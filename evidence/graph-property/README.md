# Property graph comparison on Linux ARM64

[Reproduce](../../benches/native/property/README.md) · [Trials](trials.jsonl) · [Summary and individual runs](summary.json) · [Kùzu plans](kuzu-plan.txt)

Ubuntu 24.04 on one disposable ARM64 VM with four vCPUs and 3 GiB of RAM. Engines ran one at a time, each with its own empty store. All traffic was local. The host was shared. The short tests varied in duration, so the tables include ranges. The long graph used one fresh load per system. This synthetic workload exercises wide, disjoint paths starting at a common node. It does not measure arbitrary graph workloads, cycles, shortest paths, production network latency or equivalent crash guarantees.

The HTTP engines return bytes over loopback. Neo4j Community 2026.11.0 and Memgraph 3.15.0 use Bolt with decoded records. Kùzu 0.11.3 runs in the client process. All queries return full ID lists. s3graph 0.4.0 at `88f24c19c9a5dae68e176e9dc269468546c69a9c` uses `--shared-inserts --persistent-reverse-index` on local disk and with local RustFS 1.1.0 over HTTPS. The small controls include Fluree 5.0.3 and HydraDB 0.6.0. Their versions and binaries match the [earlier HTTP experiment](../graph-http/README.md). All numbers here come from the new run.

## What stood out

- On the 200,000-edge graph, s3graph loaded 200 batches in 1.31 s on local RustFS and 1.58 s on disk. Kùzu needed 2.73 s, Memgraph 10.42 s and Neo4j 13.67 s. RDF ingestion stores statements. The other loaders also create vertices and maintain their respective schema indexes. These are end-to-end times for the same observable edges. One run cannot establish a reliable ordering between the two s3graph backends.
- Returning 10,000 endpoints took 17.47 ms at depth one on s3graph with RustFS. At depth 20, the median rose to 16.62 s. The other three engines returned those endpoints in 32–46 ms. On disk, s3graph spent 97.49 CPU seconds across six 20-hop queries over 97.52 seconds of elapsed time. The high cost persists without S3.
- During the large 20-hop reads, s3graph used 25.98 MiB on disk. On RustFS it used 34.46 MiB in the database process and 228.2 MiB including the storage process. Kùzu used 62.55 MiB including its client, Memgraph 156.2 MiB and Neo4j 559.6 MiB. RSS can double count shared resident pages.
- Memgraph had the lowest median latency for the 256 serial creates, including in the more frequent WAL flush control. Kùzu led the eight-client phase among the three new engines when compared with that control. Its one-writer queue is part of that timing. The default Memgraph configuration was faster than all other tested configurations for this phase.

## Validation

56 completed trials. All 696 path responses matched the expected multiset (1,347,456 returned IDs). Each of the 27 write runs submitted 780 individual updates and matched the full 524-edge multiset before and after a clean restart. A replay validates data after reopening and does not simulate abrupt power loss.

Write latency covers the whole group. For reads, repeated latency is the per-run median of five repetitions after one initial call. The tables take medians across independent runs. Only the first direct read follows a process restart. RSS is a sampled phase peak. For Kùzu the peak and CPU also include the benchmark client. CPU includes all six calls for each depth and RustFS when applicable. Tick resolution is 10 ms. Disk is allocated space after clean shutdown, including journals, preallocated files and other per-store overhead.

## 200,000 edges, 10,000 endpoints

The s3graph query deadline was set to 90 seconds for this group. A preliminary disk sweep, overlapping setup work, ended with a truncated HTTP body at depth 20 using the 30-second default. The precise cause of that preliminary failure is unconfirmed. Its timings are excluded. The main measurement ran with no other benchmark engines running.

### Batch load

| System | Runs | Group ms | Range ms | P95 request ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 1 | 1,581.7 | — | 13.98 | 17.38 | 17.38 | 410 |
| s3graph · RustFS | 1 | 1,306.4 | — | 8.24 | 21.13 | 205 | 580 |
| Neo4j | 1 | 13,666.2 | — | 91.68 | 590.2 | 590.2 | 12,170 |
| Kùzu | 1 | 2,726.2 | — | 19.84 | 125.6 | 125.6 | 2,920 |
| Memgraph | 1 | 10,418.6 | — | 63.22 | 169.3 | 169.3 | 2,100 |

### 1 hop

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 1 | 16.34 | — | 43.67 | 21.24 | 21.24 | 230 |
| s3graph · RustFS | 1 | 17.47 | — | 138.9 | 29.58 | 220 | 350 |
| Neo4j | 1 | 37.27 | — | 820.7 | 545.4 | 545.4 | 2,060 |
| Kùzu | 1 | 7.53 | — | 20.66 | 43.79 | 43.79 | 70 |
| Memgraph | 1 | 10.98 | — | 26.29 | 153.4 | 153.4 | 50 |

### 5 hops

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 1 | 3,274.3 | — | 3,436.7 | 24.25 | 24.25 | 19,740 |
| s3graph · RustFS | 1 | 3,344.4 | — | 3,490.6 | 32.54 | 225.8 | 20,480 |
| Neo4j | 1 | 67.06 | — | 264.6 | 556.2 | 556.2 | 1,560 |
| Kùzu | 1 | 13.91 | — | 15.21 | 55.09 | 55.09 | 170 |
| Memgraph | 1 | 10.79 | — | 22.19 | 155.2 | 155.2 | 80 |

### 10 hops

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 1 | 7,374.5 | — | 7,351.9 | 24.99 | 24.99 | 44,130 |
| s3graph · RustFS | 1 | 7,610 | — | 7,990.9 | 33.31 | 226.8 | 46,320 |
| Neo4j | 1 | 32.85 | — | 121.1 | 557.8 | 557.8 | 670 |
| Kùzu | 1 | 23.17 | — | 41.55 | 60.74 | 60.74 | 380 |
| Memgraph | 1 | 16.01 | — | 14.79 | 155.7 | 155.7 | 80 |

### 20 hops

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 1 | 16,273 | — | 16,007.6 | 25.98 | 25.98 | 97,490 |
| s3graph · RustFS | 1 | 16,621.1 | — | 17,279.9 | 34.46 | 228.2 | 100,850 |
| Neo4j | 1 | 46.35 | — | 131.3 | 559.6 | 559.6 | 840 |
| Kùzu | 1 | 32.15 | — | 35.94 | 62.55 | 62.55 | 470 |
| Memgraph | 1 | 38.31 | — | 32.08 | 156.2 | 156.2 | 240 |

Allocated space after shutdown in MiB

- s3graph · disk — 4.86
- s3graph · RustFS — 11.37
- Neo4j — 549.2
- Kùzu — 27.22
- Memgraph — 84.38

## 780 individual changes

Memgraph uses the default transactional in-memory mode with WAL and an exit snapshot. Its image reports a default fsync threshold of 100,000 transactions. The additional control requests fsync every transaction. The Kùzu adapter serializes eight submitters after native simultaneous writes were rejected. All queue time counts.

### 12 sequential adds

| System | Runs | Group ms | Range ms | P95 request ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 94.05 | 57.8–108.9 | 10.32 | 13.13 | 13.13 | 20 |
| s3graph · RustFS | 3 | 86.87 | 86.69–99.45 | 15.61 | 16.63 | 196 | 50 |
| Neo4j | 3 | 427.2 | 303.8–605 | 341.4 | 523.2 | 523.2 | 800 |
| Kùzu | 3 | 37.68 | 20.23–134.4 | 24.56 | 45.47 | 45.47 | 40 |
| Memgraph | 3 | 6.03 | 5.94–7.03 | 4.23 | 91.22 | 91.22 | 10 |
| Memgraph · sync each | 3 | 9.22 | 6.54–9.67 | 4.03 | 91.52 | 91.52 | 10 |
| HydraDB · disk | 3 | 313.1 | 310.9–334.4 | 34.51 | 39.63 | 39.63 | 50 |
| HydraDB · RustFS | 3 | 345.9 | 336.2–573.3 | 68.83 | 43.57 | 235.6 | 120 |
| Fluree | 3 | 34.49 | 33.97–64.11 | 15.06 | 120.2 | 120.2 | 60 |

### 256 sequential adds

| System | Runs | Group ms | Range ms | P95 request ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 1,989.3 | 1,259.5–2,324.4 | 11.5 | 14.25 | 14.25 | 340 |
| s3graph · RustFS | 3 | 1,631.3 | 1,364.6–2,818.8 | 12.58 | 17.63 | 201.1 | 660 |
| Neo4j | 3 | 1,351.5 | 813.3–1,485.5 | 9.78 | 536.3 | 536.3 | 2,350 |
| Kùzu | 3 | 291.4 | 152.7–716.8 | 2.47 | 45.86 | 45.86 | 230 |
| Memgraph | 3 | 23.4 | 20.2–31.36 | 0.14 | 93.22 | 93.22 | 30 |
| Memgraph · sync each | 3 | 76.12 | 66.81–76.43 | 0.403 | 93.39 | 93.39 | 30 |
| HydraDB · disk | 3 | 6,574.6 | 6,472.9–6,588.5 | 30.08 | 46.66 | 46.66 | 1,410 |
| HydraDB · RustFS | 3 | 6,160.5 | 6,126.4–6,223.5 | 26.46 | 49.31 | 245.1 | 1,460 |
| Fluree | 3 | 284.4 | 242.9–329.8 | 3.63 | 214.3 | 214.3 | 400 |

### 256 adds from eight clients

| System | Runs | Group ms | Range ms | P95 request ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 1,415.2 | 1,055.8–1,522.7 | 58.88 | 17.5 | 17.5 | 740 |
| s3graph · RustFS | 3 | 674.3 | 625.6–1,368.4 | 28.41 | 21.5 | 210.8 | 620 |
| Neo4j | 3 | 340 | 247.9–394 | 18.52 | 540.1 | 540.1 | 1,110 |
| Kùzu | 3 | 183.9 | 170.4–293.5 | 1.02 | 48.98 | 48.98 | 180 |
| Memgraph | 3 | 14.09 | 13.59–134.4 | 2.45 | 104.2 | 104.2 | 40 |
| Memgraph · sync each | 3 | 492 | 453.6–694.7 | 27.04 | 104 | 104 | 1,450 |
| HydraDB · disk | 3 | 1,099.9 | 1,036.3–1,162.4 | 51.05 | 62.93 | 62.93 | 610 |
| HydraDB · RustFS | 3 | 1,012.3 | 930.6–1,080.5 | 48.77 | 63.3 | 259.3 | 550 |
| Fluree | 3 | 197.4 | 175.4–208.8 | 10.26 | 249.3 | 249.3 | 290 |

### 128 delete/create pairs

| System | Runs | Group ms | Range ms | P95 request ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 2,610.4 | 2,388.7–4,320.9 | 15.76 | 22 | 22 | 1,710 |
| s3graph · RustFS | 3 | 2,042.9 | 1,737.6–3,983.1 | 14.13 | 26.25 | 216.8 | 1,410 |
| Neo4j | 3 | 1,476.2 | 1,037.3–1,488.2 | 8.45 | 564 | 564 | 3,160 |
| Kùzu | 3 | 278 | 208.7–304.4 | 2.66 | 50.83 | 50.83 | 250 |
| Memgraph | 3 | 34.44 | 32.4–43.32 | 0.266 | 106.4 | 106.4 | 40 |
| Memgraph · sync each | 3 | 74.82 | 68.37–77.64 | 0.365 | 106.3 | 106.3 | 40 |
| HydraDB · disk | 3 | 6,620.2 | 6,483.7–6,661.5 | 30.09 | 64.93 | 64.93 | 1,740 |
| HydraDB · RustFS | 3 | 6,123.4 | 6,107.7–6,366.8 | 26.79 | 66.07 | 264.5 | 1,490 |
| Fluree | 3 | 222.8 | 218.3–244.4 | 2.11 | 288.1 | 288.1 | 370 |

Allocated space after shutdown in MiB

- s3graph · disk — 26.84
- s3graph · RustFS — 14.64
- Neo4j — 516.5
- Kùzu — 4.91
- Memgraph — 0.918
- Memgraph · sync each — 0.922
- HydraDB · disk — 5.29
- HydraDB · RustFS — 18.39
- Fluree — 6.62

## 5,120 edges, 256 endpoints

HydraDB runs a separate indexer between import and reads. Its time and memory are excluded. The harness verifies that it indexed exactly 5,120 edges. The controls are grouped separately in execution order.

### Batch load

| System | Runs | Group ms | Range ms | P95 request ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 42.91 | 41.7–44.48 | 13.13 | 13.63 | 13.63 | 20 |
| s3graph · RustFS | 3 | 58.4 | 53.09–59.3 | 17.83 | 17.5 | 199 | 40 |
| Neo4j | 3 | 1,028.6 | 748–1,387.9 | 726.2 | 532.9 | 532.9 | 2,190 |
| Kùzu | 3 | 56.09 | 41.1–92.25 | 24.9 | 50.32 | 50.32 | 60 |
| Memgraph | 3 | 296.3 | 259.9–303.6 | 77.15 | 102.3 | 102.3 | 100 |
| HydraDB · disk | 3 | 197.2 | 190.3–221.5 | 48.44 | 74.69 | 74.69 | 200 |
| HydraDB · RustFS | 3 | 260 | 245.2–281.3 | 93.32 | 77.65 | 269.1 | 280 |
| Fluree | 3 | 59.09 | 44.68–223.7 | 20.38 | 144.5 | 144.5 | 80 |

### 1 hop

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 4 | 1.19–4.07 | 12.6 | 14.38 | 14.38 | 30 |
| s3graph · RustFS | 3 | 1.49 | 1.39–2.29 | 19.03 | 18.38 | 202 | 50 |
| Neo4j | 3 | 6.73 | 6.28–15.24 | 375.9 | 512 | 512 | 730 |
| Kùzu | 3 | 0.536 | 0.516–0.554 | 10.58 | 34.37 | 34.37 | 10 |
| Memgraph | 3 | 0.303 | 0.226–0.494 | 7.25 | 93.28 | 93.28 | 20 |
| HydraDB · disk | 3 | 60.01 | 57.95–60.86 | 30.32 | 52.72 | 52.72 | 60 |
| HydraDB · RustFS | 3 | 58.33 | 58.14–58.77 | 50.06 | 55.98 | 256.2 | 100 |
| Fluree | 3 | 0.317 | 0.22–0.389 | 9.11 | 133.9 | 133.9 | 10 |

### 5 hops

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 10.17 | 7.75–13.95 | 14.54 | 14.88 | 14.88 | 90 |
| s3graph · RustFS | 3 | 9.59 | 9.01–10.63 | 10.95 | 18.88 | 202.5 | 60 |
| Neo4j | 3 | 6.45 | 5.21–11.16 | 103.2 | 515.2 | 515.2 | 280 |
| Kùzu | 3 | 1.25 | 1.22–2.45 | 2.76 | 38.12 | 38.12 | 10 |
| Memgraph | 3 | 0.4 | 0.386–0.493 | 12.12 | 95.03 | 95.03 | 10 |
| HydraDB · disk | 3 | 103 | 100.6–113.6 | 115.2 | 57.88 | 57.88 | 350 |
| HydraDB · RustFS | 3 | 100.4 | 99.63–102.1 | 118.2 | 59.78 | 260.5 | 340 |
| Fluree | 3 | 3 | 2.77–3.14 | 4.05 | 134.3 | 134.3 | 20 |

### 10 hops

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 19.47 | 17.15–27.12 | 20.44 | 15.25 | 15.25 | 140 |
| s3graph · RustFS | 3 | 20.17 | 18.77–21.78 | 21.25 | 19.38 | 203 | 140 |
| Neo4j | 3 | 5.91 | 5.57–9.06 | 53.86 | 518.5 | 518.5 | 200 |
| Kùzu | 3 | 2.09 | 1.83–3.11 | 2.28 | 38.36 | 38.36 | 20 |
| Memgraph | 3 | 0.651 | 0.463–0.955 | 1.11 | 95.66 | 95.66 | 10 |
| HydraDB · disk | 3 | 155.8 | 151.2–162.2 | 163.7 | 58.91 | 58.91 | 670 |
| HydraDB · RustFS | 3 | 150.1 | 148.5–153 | 158.2 | 60.48 | 261 | 620 |
| Fluree | 3 | 6.19 | 6.16–6.35 | 6.41 | 134.6 | 134.6 | 40 |

### 20 hops

| System | Runs | Repeat ms | Range ms | First ms | DB RSS MiB | Total RSS MiB | CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| s3graph · disk | 3 | 37.8 | 36.51–72.48 | 48.13 | 16 | 16 | 250 |
| s3graph · RustFS | 3 | 42.23 | 37.27–60.31 | 46.22 | 20.13 | 203.8 | 280 |
| Neo4j | 3 | 7.67 | 5.72–18.41 | 52.94 | 527.7 | 527.7 | 260 |
| Kùzu | 3 | 3.19 | 2.72–5.15 | 3.4 | 38.8 | 38.8 | 20 |
| Memgraph | 3 | 0.789 | 0.698–0.845 | 1.05 | 96.16 | 96.16 | 0 |
| HydraDB · disk | 3 | 248.8 | 245.4–262.3 | 319.2 | 61.62 | 61.62 | 1,270 |
| HydraDB · RustFS | 3 | 260.7 | 252.3–273.3 | 280.3 | 64.29 | 265.6 | 1,310 |
| Fluree | 3 | 15.32 | 15.04–16.85 | 14.4 | 140.4 | 140.4 | 90 |

Allocated space after shutdown in MiB

- s3graph · disk — 0.109
- s3graph · RustFS — 8.31
- Neo4j — 517.1
- Kùzu — 7.09
- Memgraph — 2.77
- HydraDB · disk — 0.676
- HydraDB · RustFS — 8.94
- Fluree — 0.555

## Storage counters for large s3graph reads

Counters cover all 24 requests grouped together, excluding writes. Sampled from the read server before and after the measured client. Metadata GETs can remain even when RDF pages are cached.

| Backend | Queries | Rows | GETs | Bytes read | RDF reads | RDF cache hits | Timeouts | Spills |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| disk | 24 | 240,000 | 0 | 3,161,807 | 400 | 9,200 | 0 | 0 |
| rustfs | 24 | 240,000 | 673 | 3,316,563 | 400 | 9,200 | 0 | 0 |

## Why investigate execution before S3 latency

The [separate plan check](plan-check.jsonl) ran against fresh disk stores. It used the same 200 batches, stopped the HTTP server and ran each recorded query in a separate process with `s3graph tx data query FILE`. The five-hop checks ran in the order path, explicit joins, explicit joins, path. The twenty-hop path used a second store. Each call returned the full expected 10,000 IDs with multiplicity. CLI wall time includes process startup and JSON output. The checks are excluded from the HTTP aggregates.

| Query | Hypergraph fallback | Executor | Internal calls | IBF page hits | RDF reads |
|---|---|---|---:|---:|---:|
| 5 hops, slash path | blank | spareval | 40,001 | 8,000,000 | 400 |
| 5 hops, explicit variables | stats | spareval | 40,001 | 8,000,000 | 400 |
| 20 hops, slash path | blank | spareval | 190,001 | 38,000,000 | 400 |

The [parser](../../vendor/spargebra-zero-copy-stream/src/parser.rs) expands a sequence into triple patterns with anonymous intermediate nodes. The [BGP planner](../../src/planner/graph.rs) rejects those nodes. Naming the variables avoided that condition, but missing per-section predicate frequencies exceeded the 2,730-row estimation allowance. Both forms used the stock planner. The internal call count matches a single root lookup plus 10,000 lookups for every additional step. Each step after the first adds two million IBF page hits across 200 segments. Cache hits occur in the process. The counters measure work and cannot assign a fraction of CPU time to any one function.

The next experiment would compare a batched traversal of the 10,000 current nodes against these row-at-a-time lookups while checking multiplicity. No engine changes are included in this benchmark.

## Setup and excluded diagnostics

The original Kùzu MERGE probe returned nine rows but two wrong source IDs. The loader now explicitly creates fresh vertices and matches endpoints in the same transaction. A subsequent correct but inefficient form using `MATCH (a:V {id:r.src})` chose two cross products. We interrupted the first large run after 293 seconds, while still loading. Projecting scalar IDs before the matches changed the plan to two hash joins. We repeated all Kùzu cases with that form. [The profiler output](kuzu-plan.txt) comes from a separate in-memory diagnostic with 100,000 vertices and 1,000 edges. Its variants ran in sequence on the same store. The profile timings are diagnostic, excluded from benchmark aggregates.

The first Bolt runs predate a change confined to the Kùzu batch loader. The same Bolt logic ran throughout. Preparation included compiler and container setup on the shared host during some early trials. Keep this in mind for close timing differences.

## Binary identifiers

| Artifact | SHA-256 |
|---|---|
| Neo4j image | `cc4a557fe6ca37e102b27f2955cacc761d5eb7429d1c7d44da85f3cf28f80fea` |
| Memgraph image | `ef5353310857d9f3b7d706b5648dc52dd11d9bd8f0864304ba6ce9e533166ac7` |
| graph-node | `5c98ea2d89d6a469743599f687efd8a73482225b0319e9a1df1607b7c4052f69` |
| graph-indexer | `2d9ba65ebaa14e78085caff498bac2bd9fa7808fc483191cf313536b9355deb3` |
| fluree | `ababfef4795671d27851dd10e372907b657892c1e83b8f2943a1382e53964716` |
| s3graph | `091b541ac1cead0fddcaa4841f975b52f8c906f8395758b2978bc2894b3ced19` |
| graph_http | `5dc4cd8f12875c582bd0d1381f1445f334da94f7698e3e06aecf276dbc66589f` |
| graph-property (early Bolt only) | `a4dca24d87af3e1f34287c0cfa246712b5d0640a8e1c9160f5be0b9b8af79e97` |
| libkuzu.so | `62f514b5b24a16d412015f7a513a3413eb50126b738ffd4e06e284a63fde2596` |
| rustfs | `2ecfd96c0b1e5394f9f0843342277ef4b7b4997260660055c0366ed6c8c0065f` |
| graph-property (final) | `d50e9a9285c9f54279d333ca483766405885136c132c66ed4659c4a5a89bdabd` |
