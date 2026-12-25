# HTTP comparison on one host

[Resource use and GETs](RESOURCES.md) · [Method and reproduction](../../benches/full/README.md) · [Summary](summary.json) · [Audit script](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/full/report.py)

Measured on Apple M3, 16 GiB, macOS 15.5 with s3graph
`bc7599d9afa7ee3b61389a7415b315ce9e663671` in release mode. The s3graph
server used local HTTPS RustFS 1.1.0. PyOxigraph 0.5.14 and Blazegraph
2.1.6-SNAPSHOT used loopback adapters and local disks. The timing boundary
includes HTTP, parsing, execution and the complete reply. The engines have
different persistence and isolation guarantees. No memory limit was enforced.
The results only characterize these configurations. In summary.json, RSS
and the process breakdown use MiB and CPU uses seconds. Raw samples use bytes
and microseconds. The nested load records preserve raw units.

**Findings.** With eight clients and substantial overlap, s3graph delivered
3.46 times the throughput of Oxigraph and 7.58 times that of Blazegraph. It
also led three of the five individual insert cases. Oxigraph led the
smallest and largest inserts and the counter workload. On repeated reads
s3graph had the longest total time on all three suites. It led none of the
28 individual warm LUBM comparisons. The separate full-store count exposed a
correctness limitation described below.

## Overlapping DKG requests

The client replayed 133 INSERT DATA and 3 DELETE DATA requests (310,454,572
bytes). All 36 replays returned the same 203,882 visible quads after
reopening the database. Each row shows the median of three runs.
The workload has substantial overlap. Its throughput does not represent
an equivalent volume of unique new data. See the compressed trials for
[s3graph](rustfs.jsonl.gz), [Oxigraph](oxigraph.jsonl.gz) and
[Blazegraph](blazegraph.jsonl.gz).

| Clients, transactions/s | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| 1 | 9.68 | 5.54 | 2.94 |
| 2 | 14.59 | 6.47 | 2.97 |
| 4 | 19.40 | 6.68 | 2.95 |
| 8 | 22.53 | 6.51 | 2.97 |

| Clients, p95 ms | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| 1 | 164.29 | 309.93 | 566.32 |
| 2 | 229.19 | 523.17 | 1,102.11 |
| 4 | 377.48 | 1,013.42 | 2,169.99 |
| 8 | 769.73 | 1,996.01 | 3,706.96 |

| Clients, peak RSS MiB | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| 1 | 240.11 | 1,351.52 | 409.14 |
| 2 | 252.53 | 1,396.69 | 484.09 |
| 4 | 271.42 | 1,456.86 | 454.52 |
| 8 | 285.48 | 1,457.28 | 457.95 |

| Clients, CPU seconds | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| 1 | 5.12 | 24.08 | 64.40 |
| 2 | 4.43 | 24.80 | 64.34 |
| 4 | 3.86 | 24.95 | 64.04 |
| 8 | 3.87 | 26.02 | 63.31 |

For s3graph, each run sums the separately sampled process peaks before
taking the median. At eight clients the component medians were 129.23 MiB
for s3graph and 157.00 MiB for RustFS. These peaks can occur at different
times. Median HEAD publications per 136 requests fell from 136 to 21.

## Dependent updates

Each request increments the same counter using DELETE / INSERT WHERE.
The following rates all end at 136. Oxigraph uses the explicitly serialized
adapter for this table alone. The server processes still accept concurrent
HTTP requests.

| Clients, transactions/s | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| 1 | 9.78 | 6,304.18 | 34.77 |
| 2 | 14.33 | 10,624.17 | 37.49 |
| 4 | 20.02 | 14,299.23 | 37.11 |
| 8 | 24.22 | 14,053.94 | 37.14 |

The [native concurrent PyOxigraph control](oxigraph-counter.jsonl.gz)
returned HTTP success for every operation. Its final bindings were as follows.
A list within a trial denotes more than one final value.
The [serialized control](oxigraph-serial-counter.jsonl.gz) wraps the update
in a single process-local lock. The native control is excluded from the
rate table because its parallel outcomes differ from serial execution.

| Clients | Trial 1 | Trial 2 | Trial 3 |
|---|---:|---:|---:|
| 1 | 136 | 136 | 136 |
| 2 | 105 | 104 | 106 |
| 4 | [86, 88, 89, 90] | 102 | 100 |
| 8 | 82 | 86 | 86 |

A [separate trace](counter-io.jsonl.gz) observed 10,508 GETs with one client
and no retries. Increment 1 needed 5 GETs, increment 64 needed 73 and
increment 136 needed 151. The [delete path](../../src/tx/update.rs#L404)
walks the matching graph's existing segments and resolves local terms before
checking the masks. The trace counts all storage requests for the update.
It does not attribute every GET to that loop.

## Five pinned single-request inserts

Median milliseconds for one commit into a fresh store. Every trial reopens
the store, reads all quads and checks the name projection and grouped counts
twice. All 270 responses matched the [pinned hashes](../streaming-read.json).


| INSERT DATA, ms | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| 804, one graph | 144.47 | 4.67 | 159.49 |
| 80,400, one graph | 317.28 | 628.79 | 2,241.65 |
| 80,400, 100 graphs | 292.58 | 555.22 | 2,244.41 |
| 804 repeated across 100 graphs | 358.72 | 648.66 | 2,425.19 |
| 80,400, long literals | 2,107.81 | 1,018.54 | 8,338.27 |

| Repeated full SELECT, ms | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| 804, one graph | 55.43 | 2.97 | 6.53 |
| 80,400, one graph | 350.61 | 260.75 | 135.91 |
| 80,400, 100 graphs | 324.12 | 273.71 | 119.46 |
| 804 repeated across 100 graphs | 337.85 | 273.89 | 106.06 |
| 80,400, long literals | 703.44 | 387.66 | 209.64 |

## SELECT over HTTP

Each fixture uses one first pass after server restart and three subsequent
passes in the same order. OS and storage caches remain active. The warm
tables show median milliseconds. Totals use the median of full-pass sums.
The client checks projected RDF terms with multiplicity. Each LUBM result
was also compared to the SQLite reference. Timing ends before client-side
validation. A response can encode the same bindings in different byte
counts. The agents full projection used 51,859,807 bytes with s3graph and
Oxigraph and 82,849,946 with Blazegraph.


| DKG agents · rows | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| full · 203882 | 978.15 | 631.61 | 215.41 |
| count · 1 | 448.46 | 30.86 | 15.37 |
| by_predicate · 23 | 454.24 | 39.22 | 41.43 |
| type · 10141 | 79.94 | 23.17 | 10.01 |
| first pass, ms | 2,017.28 | 841.28 | 1,266.25 |
| warm pass, ms | 1,966.31 | 725.77 | 282.10 |
| warm RSS, MiB | 360.91 | 245.34 | 389.30 |

Median warm GETs for the complete pass on s3graph + RustFS were 567.

| LUBM, one university · rows | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| q01 · 4 | 45.23 | 0.23 | 15.36 |
| q02 · 0 | 64.91 | 15.54 | 14.26 |
| q03 · 6 | 75.86 | 0.21 | 14.47 |
| q04 · 34 | 82.83 | 0.64 | 15.89 |
| q05 · 719 | 56.90 | 2.63 | 7.75 |
| q06 · 7790 | 80.23 | 9.42 | 13.23 |
| q07 · 67 | 54.50 | 0.58 | 15.45 |
| q08 · 7790 | 82.40 | 59.75 | 43.18 |
| q09 · 208 | 45.06 | 48.74 | 37.23 |
| q10 · 4 | 43.92 | 0.25 | 14.40 |
| q11 · 224 | 43.45 | 1.00 | 2.51 |
| q12 · 15 | 46.85 | 1.90 | 14.77 |
| q13 · 1 | 45.21 | 0.19 | 14.57 |
| q14 · 5916 | 60.29 | 7.21 | 9.15 |
| first pass, ms | 761.57 | 158.71 | 546.15 |
| warm pass, ms | 915.37 | 149.02 | 247.24 |
| warm RSS, MiB | 168.22 | 48.06 | 270.84 |

Median warm GETs for the complete pass on s3graph + RustFS were 162.

| LUBM, ten universities · rows | s3graph + RustFS | Oxigraph | Blazegraph |
|---|---:|---:|---:|
| q01 · 4 | 49.09 | 0.42 | 14.99 |
| q02 · 28 | 171.59 | 227.97 | 16.17 |
| q03 · 6 | 58.28 | 0.31 | 14.34 |
| q04 · 34 | 66.25 | 0.78 | 15.13 |
| q05 · 719 | 126.52 | 4.24 | 3.08 |
| q06 · 99566 | 321.98 | 132.16 | 62.12 |
| q07 · 67 | 62.84 | 0.91 | 15.19 |
| q08 · 7790 | 332.39 | 81.42 | 29.78 |
| q09 · 2540 | 238.56 | 682.37 | 219.53 |
| q10 · 4 | 49.43 | 0.37 | 14.76 |
| q11 · 224 | 80.04 | 1.52 | 3.08 |
| q12 · 15 | 138.69 | 2.31 | 14.42 |
| q13 · 33 | 83.24 | 0.42 | 14.33 |
| q14 · 75547 | 275.38 | 103.24 | 42.97 |
| first pass, ms | 2,133.74 | 1,271.21 | 1,376.49 |
| warm pass, ms | 2,109.39 | 1,239.66 | 494.59 |
| warm RSS, MiB | 289.94 | 181.70 | 508.97 |

Median warm GETs for the complete pass on s3graph + RustFS were 1499.

### Additional full-store count failed on s3graph

The 2,160,529-triple fixture was sent in 13 batches. On this multi-section
database the extra `SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }` returned HTTP
500. The same query via CLI on the same persisted snapshot reported
`cross-section deduplication budget exceeded`. The [general reader](../../src/query.rs#L328)
in that build limited a pattern to 250,000 unique matches when merging sections. The [current reader](../memory-read/README.md) spills compact keys to disk by default. The
other two engines returned 2,160,529. This extra check is outside the
14 LUBM queries. All 14 passed on all three systems at both scales.
