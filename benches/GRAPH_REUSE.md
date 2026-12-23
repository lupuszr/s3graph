# Reading across named graphs

23 December 2026 · Apple M3 · HTTPS loopback MinIO and RustFS 1.1.0 · Embedded
Oxigraph 0.5.14 and Blazegraph 2.1.6-SNAPSHOT · [570 raw query pairs](../evidence/graph-reuse.jsonl.gz)
· [Queries and answer pins](../evidence/streaming-read.json)

All 1,140 executions matched the expected columns, row counts and sorted
binding hashes, including multiplicity. All 420 private S3 prefixes were
verified empty after cleanup. The stored bytes, read byte counts and GET counts
were unchanged across reader variants. Every repeated S3 query made zero
additional GETs.

Each cell shows **first query ms / repeat ms / peak worker RSS MiB**.
Each value is the median over five fresh workers. These are new trials
of the [same streaming queries and fixtures](STREAMING_READ.md). The
baseline uses the same binary with the two new optimizations disabled.

## Full SELECT on 100 graphs

```sparql
SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } }
```

### 804 identical triples in each graph

| Server | Baseline | Graph-aware dedup only | Shared terms only | Both |
| --- | ---: | ---: | ---: | ---: |
| MinIO | 242.65 / 227.58 / 103.30 | 182.87 / 172.68 / 16.12 | 230.74 / 214.43 / 100.94 | 161.85 / 148.66 / 15.06 |
| RustFS | 252.37 / 234.04 / 102.89 | 187.74 / 175.76 / 15.83 | 240.46 / 218.46 / 103.03 | 169.46 / 152.52 / 15.73 |

The new defaults reduced repeat latency by 34.7% on MinIO and 34.8% on
RustFS. Peak RSS fell by 85.4% and 84.7%. All 80,400 duplicate checks
were unnecessary. The first scan had 430 parse misses and 42,570 shared
cache hits, followed by 43,000 hits and zero misses on the repeat.
The LRU charged 125,310 bytes. These counters exclude leaf-local hits.
Opening and reading took 4 GETs and 1,636,418 response bytes on each server.
Blazegraph had the lowest median repeat time here. Its five repeats ranged
from 131.58 to 186.86 ms. s3graph on MinIO ranged from 147.01 to 150.16 ms.

### 80,400 distinct triples across graphs

| Server | Baseline | Graph-aware dedup only | Shared terms only | Both |
| --- | ---: | ---: | ---: | ---: |
| MinIO | 203.98 / 200.84 / 97.16 | 155.77 / 148.94 / 15.42 | 206.16 / 202.55 / 99.39 | 157.17 / 145.59 / 17.61 |
| RustFS | 219.30 / 202.62 / 98.20 | 156.74 / 149.28 / 15.20 | 214.52 / 205.09 / 96.44 | 161.45 / 153.91 / 17.55 |

The two changes together reduced repeat latency by 27.5% on MinIO and
24.0% on RustFS. Most of this gain came from avoiding duplicate tracking.
The repeated scan had only 31 shared hits and 10,078 misses before and
between bypass intervals. Enabling term sharing alone increased the repeat
median slightly on both servers. On RustFS the combination took about
4.6 ms more than graph-aware dedup alone and used about 2 MiB more
at peak. Opening and reading took 3 GETs and 827,033 response bytes.

## All five batches with the new defaults

First query ms / repeat ms / peak worker RSS MiB. The full SELECT returns
80,400 rows except for the small one-graph control, which returns 804.

### Full SELECT

| Batch | MinIO | RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| 804 repeated × 100 graphs | 161.85 / 148.66 / 15.06 | 169.46 / 152.52 / 15.73 | 294.24 / 292.78 / 293.94 | 331.37 / 135.33 / 273.08 |
| 80,400 distinct, 100 graphs | 157.17 / 145.59 / 17.61 | 161.45 / 153.91 / 17.55 | 293.49 / 284.16 / 268.95 | 652.86 / 421.68 / 288.88 |
| 80,400 long, 1 graph | 489.11 / 350.35 / 69.97 | 403.78 / 361.67 / 67.39 | 442.71 / 440.60 / 521.02 | 1006.33 / 508.05 / 663.95 |
| 80,400 short, 1 graph | 257.71 / 145.69 / 17.39 | 180.30 / 151.27 / 17.20 | 266.32 / 267.77 / 267.12 | 646.79 / 358.70 / 288.84 |
| 804, 1 graph | 2.47 / 1.82 / 9.67 | 2.87 / 2.16 / 9.70 | 2.26 / 2.17 / 15.92 | 79.56 / 7.31 / 109.77 |

### Projection of schema.org/name

| Batch | MinIO | RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| 804 repeated × 100 graphs | 30.48 / 20.31 / 15.14 | 35.01 / 20.47 / 15.20 | 26.73 / 26.18 / 258.69 | 116.78 / 27.43 / 125.31 |
| 80,400 distinct, 100 graphs | 1.45 / 0.26 / 9.91 | 1.40 / 0.34 / 9.98 | 0.56 / 0.31 / 240.75 | 85.99 / 16.83 / 109.81 |
| 80,400 long, 1 graph | 11.28 / 1.19 / 14.88 | 7.33 / 1.43 / 14.81 | 2.65 / 1.77 / 429.80 | 85.83 / 5.92 / 110.41 |
| 80,400 short, 1 graph | 7.81 / 0.32 / 9.83 | 3.34 / 0.40 / 9.91 | 0.52 / 0.31 / 240.80 | 86.58 / 16.58 / 110.34 |
| 804, 1 graph | 0.99 / 0.29 / 9.59 | 1.05 / 0.41 / 9.66 | 0.33 / 0.24 / 15.66 | 92.32 / 15.12 / 109.33 |

### Count and sum of object string lengths per graph

| Batch | MinIO | RustFS | Oxigraph | Blazegraph |
| --- | ---: | ---: | ---: | ---: |
| 804 repeated × 100 graphs | 74.44 / 63.74 / 16.44 | 79.55 / 65.34 / 16.48 | 65.69 / 64.98 / 260.66 | 259.01 / 150.13 / 143.12 |
| 80,400 distinct, 100 graphs | 81.06 / 74.01 / 17.67 | 84.54 / 77.34 / 17.28 | 67.90 / 66.97 / 240.27 | 415.17 / 285.36 / 169.66 |
| 80,400 long, 1 graph | 277.91 / 146.58 / 68.48 | 185.38 / 147.16 / 65.47 | 80.54 / 78.60 / 430.27 | 834.14 / 152.50 / 254.72 |
| 80,400 short, 1 graph | 181.36 / 73.37 / 17.52 | 99.83 / 74.70 / 17.73 | 70.75 / 69.42 / 234.59 | 404.93 / 289.51 / 171.28 |
| 804, 1 graph | 1.66 / 0.94 / 9.91 | 1.82 / 1.07 / 10.00 | 0.70 / 0.59 / 16.06 | 102.34 / 19.52 / 110.81 |

## How the two changes work

The [scan](../src/query.rs) counts candidate sections per named graph after
predicate pruning. Each section already holds a set of triples. For
`GRAPH ?g`, a single matching section in one graph cannot produce a duplicate
quad with a section in another graph. Multiple sections in one graph still
share the duplicate set, even when intervening sections belong to other graphs.
A fixed graph or a default graph with multiple candidates still needs the set.
An explicit default union has a single output graph. The check runs before
projection, so removing the graph variable from the result preserves SPARQL
multiplicities. The existing 250,000-key limit applies to the remaining set.

The [parsed term cache](../src/query/terms.rs) belongs to one reader. Keys
are exact bytes after dictionary verification, front-code reconstruction and
namespace expansion. This preserves the spelling of literals, language tags,
datatypes and stored blank node identities. The index leaf maps local IDs to
shared Rust handles. A cache hit avoids parsing the term again. The evaluator
still accepts owned terms, so materializing a quad can clone a value, and
result formatting still creates strings. There is no new on-disk field.

The LRU has a separate 1 MiB logical budget. Each spelling is charged twice
for key and payload plus 192 bytes for bookkeeping. Live leaf handles can
outlast an eviction. A leaf retains handles while its cumulative spelling
length stays below 2 MiB. Neither budget bounds total process RSS. At leaf
boundaries, after at least 1,024 lookups, fewer than one hit per 16 misses
causes a scan to bypass the shared cache for 16 leaves, then sample again.
This heuristic limits cache churn on mostly unique data. Single-section
scans in a single-segment store use the original leaf-local map.

## Reproduction and scope

Use the [streaming setup](STREAMING_READ.md#reproduction), including the
pinned data, Java and Oxigraph builds, loopback-only HTTPS servers and the
newly built `dkg_get` benchmark executable. Leave `LOOSE_CLI` unset. Use
a new local directory for preparation. Run the two S3 commands separately
with the matching local configuration.

```sh
python3 benches/dkg_read.py prepare work/reuse-data
python3 benches/dkg_read.py embedded work/reuse-data >work/reuse-embedded.jsonl
python3 benches/dkg_read.py minio work/reuse-data --compare-reuse >work/reuse-minio.jsonl
python3 benches/dkg_read.py rustfs work/reuse-data --compare-reuse >work/reuse-rustfs.jsonl
```

The [driver](dkg_read.py) rotates variants on each trial. The
[worker](support/read_pair.rs) sets `Policy::graph_dedup` and
`Policy::share_terms` for baseline (neither), dedup, terms, or both
(the default). Only the benchmark reads `DKG_READ_VARIANT`. For a single
graph with one section, neither optimization activates, so the driver runs
just baseline and both. Those controls illustrate run-to-run variation.

The archive contains one JSON line per query pair. Group by engine, case,
query and variant. Embedded engines have no variant. Take the median of
`runs[0].ns` or `runs[1].ns` divided by 1,000,000, and of `peak_bytes`
divided by 1,048,576. The first query follows snapshot opening. Opening,
S3 staging, JSON serialization and independent verification are outside
the query timers. s3graph times each pull including formatting, while the
embedded adapters collect results. RSS covers the query process including
serialization. It excludes the S3 server, staging and verification. Workers
were checked against 1 GiB. OS and server caches remained active.
