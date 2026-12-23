# Graph routing, subject reuse and OPTIONAL joins

The default reader uses a graph directory, a cache of verified subject
ranges and a conservative SPARQL rewrite. New snapshots use `bloom-v1`.
On a rule lookup across five named graphs these defaults reduced repeat
time on disk from **88.51 to 15.22 ms**. The largest single improvement
came from removing 26 provably empty OPTIONAL branches. Bloom made the
largest difference on a separate search for rare predicates.

[Reproduce](benches/README.md#query-optimization-matrix) · [Disk](evidence/optional-disk.jsonl) · [MinIO](evidence/optional-minio.jsonl) · [RustFS](evidence/optional-rustfs.jsonl) · [Storage](evidence/optional-storage.jsonl)

## Rule lookup

The [query](benches/README.md#optional-joins-across-five-named-graphs)
selects five of 544 graphs with VALUES. It includes UNION, DISTINCT,
34 OPTIONAL clauses and sorting. Every configuration returned the same
500 rows and 29 columns, in order, including unbound cells. The expected
answer was reconstructed from the source triples. Retained results from
[Oxigraph and Blazegraph](evidence/join-pairs.jsonl) matched that answer
after RDF escape normalization. Their timing runs were separate.

| Storage | Configuration | Open ms | First incl. open ms | Repeat ms | Peak RSS MiB | Peak physical footprint MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Disk | Baseline | 1.48 | 90.50 | 88.51 | 11.14 | 7.16 |
| Disk | Defaults | 1.88 | 17.71 | 15.22 | 11.02 | 7.05 |
| MinIO | Baseline | 8.70 | 102.52 | 89.07 | 15.12 | 8.27 |
| MinIO | Defaults | 9.23 | 30.18 | 15.16 | 14.62 | 7.95 |
| RustFS | Baseline | 8.70 | 101.61 | 89.26 | 15.08 | 8.45 |
| RustFS | Defaults | 9.22 | 26.51 | 15.59 | 14.70 | 7.86 |

Every first query used six reads, one for the catalog and five for data.
The baseline fetched 109,099 bytes and the defaults fetched 137,755.
Every repeat issued zero reads and re-executed SPARQL. Each storage
read on the S3 backends was one GET. Disk runs issued no HTTP requests.

### Individual effects and combinations

The baseline uses `frequent`, which records exact local IDs for predicates
in at least four sections. The table shows **first / repeat milliseconds**
on disk. Each row varies three reader decisions with and without Bloom.
The first and last cells span the full change. To isolate an optimization,
change one setting and keep the rest fixed.

| Graph directory | Subject cache | Prune OPTIONAL | Frequent | Frequent + Bloom |
| --- | --- | --- | ---: | ---: |
| Off | Off | Off | 90.50 / 88.51 | 71.76 / 70.54 |
| Off | Off | On | 30.08 / 28.19 | 30.31 / 27.95 |
| Off | On | Off | 72.97 / 70.89 | 60.34 / 58.36 |
| Off | On | On | 18.96 / 17.10 | 19.44 / 17.08 |
| On | Off | Off | 83.04 / 81.57 | 64.27 / 61.41 |
| On | Off | On | 28.31 / 26.26 | 28.64 / 26.18 |
| On | On | Off | 65.15 / 63.29 | 52.89 / 50.73 |
| On | On | On | 17.35 / 15.37 | 17.71 / 15.22 |

* **Graph directory.** Opening the reader builds sorted graph IDs and
  a list of segment ordinals per graph, including the first section
  ordinal of each segment. On this 64-bit machine the three arrays use
  17,416 payload bytes for 544 graphs and segments. Bound scans checked
  16,535 segments instead of 8,995,040 before pruning. An unrestricted
  scan still visits segments in physical order. The counter excludes
  the planner's proof work.
* **Subject cache.** With graph routing already on, reuse alone reduced
  repeat time from 81.57 to 63.29 ms. The default run had 500 initial
  misses and 3,000 hits. The measured build kept up to 32 descriptors keyed
  by segment and section, each for one subject up to 1,024 bytes.
  The [current reader](ADAPTIVE.md) keeps up to 128 and distinguishes
  multiple subjects per section. It
  borrows a slice of a resident, verified SPO leaf when the entire
  subject range is known. Eviction, a partial range at a page boundary
  or an oversized key falls back to ordinary lookup. It never pins
  buffers outside the cache. First-query page materialization dropped
  from 529,055 to 169,055 bytes. Dictionary output stayed at 34,725 bytes.
* **OPTIONAL pruning.** With graph routing alone as the control, pruning
  reduced repeat time to 26.26 ms. It removed 13,000 in-process lookups,
  leaving 3,535. Only a SELECT left join with no join expression and one
  fixed-predicate triple on the right is eligible. The planner must prove
  absence across all possible sections for the graph scope. It preserves
  the left rows, multiplicities and projection. In explicit graph scopes,
  inconclusive postings can trigger small-section dictionary probes
  bounded to 16 new section prefetches and 256 lookups per query. These
  can cost extra reads on selective queries. Unresolved cases retain
  the join.
* **Bloom.** With graph routing alone as the control, Bloom reduced
  repeat time to 61.41 ms. Once pruning and subject reuse were active,
  the repeat ranges overlapped (15.19–15.75 ms without Bloom and
  15.11–15.57 ms with it). Bloom avoided 130 planning lookups, but
  first-query time increased from 17.35 to 17.71 ms in this comparison.

The [dense control](evidence/optional-dense.jsonl) selects 250 subjects
with six properties present on every one. Zero OPTIONALs were removed.
Repeat time was 12.35 ms at baseline, 11.54 with routing, 6.92 with
routing and subject reuse, and 6.78 with all defaults. This measures
repeated property access for one subject, not long chains of joins.

## Catalog cost and rare predicates

All four snapshots contain identical 544 data objects totaling 25,925,644
bytes with zero alignment padding. Logical size includes the catalog and
pin. Allocated size uses filesystem block counts. Both exclude the build
report. Open RSS is the process high-water mark immediately after reader
open on disk with all three reader optimizations enabled.

| Catalog | Stored B | Decoded JSON B | Logical B | Allocated B | Open RSS MiB | Rule lookup first / repeat ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `frequent` | 80,488 | 295,228 | 26,006,232 | 27,373,568 | 6.53 | 17.35 / 15.37 |
| `bloom-v1` | 109,144 | 347,762 | 26,034,889 | 27,402,240 | 6.70 | 17.71 / 15.22 |
| `presence` | 109,280 | 954,295 | 26,035,025 | 27,402,240 | 8.44 | 22.29 / 19.23 |
| `local` | 178,207 | 1,032,557 | 26,103,952 | 27,471,872 | 8.56 | 19.81 / 15.56 |

The [filter](FORMAT.md#rare-predicate-bloom-filter) has 26,262 packed
bytes. The compressed catalog grew by 28,656 bytes (+35.6%, or 0.11%
of the snapshot). Compared with exact presence, the catalog saved just
136 stored bytes, but required less memory to open and retained exact
local IDs for common predicates. Exhaustive comparison of 10,249
predicates against 544 sections found all 24,947 true pairs. Of 5,550,509
absent pairs, 45,346 passed the filter (0.817%) and required further
checking. A positive bit test never supplies an RDF result.

The [rare-property queries](evidence/optional-rare.jsonl) search all 544
graphs, with all three reader optimizations enabled. Each returned 110
rows from two graphs. For `https://schema.org/isPartOf` the trade-off was
as follows. Times are **first / repeat ms**. GET and byte counts match on
both local S3 servers. Materialized bytes count page output on first use.

| Catalog | GETs first / repeat | First transfer B | Materialized B | Disk ms | MinIO ms | RustFS ms | MinIO peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `frequent` | 677 / 676 | 7,867,134 | 112,615,935 | 40.06 / 37.34 | 203.64 / 136.35 | 133.60 / 94.60 | 118.89 |
| `bloom-v1` | 11 / 0 | 263,758 | 2,239,680 | 3.09 / 0.41 | 18.73 / 0.42 | 20.86 / 0.44 | 15.23 |
| `presence` | 3 / 0 | 128,700 | 20,476 | 3.16 / 0.29 | 11.64 / 0.29 | 12.40 / 0.29 | 13.94 |
| `local` | 3 / 0 | 197,627 | 18,375 | 4.13 / 0.28 | 13.23 / 0.29 | 13.82 / 0.30 | 14.12 |

For `containedInPlace` and `touristType`, Bloom used 7 and 12 GETs
respectively. Exact membership took 3 in both cases. A rare-predicate
workload can benefit from `presence`. The mixed workload favors keeping
local IDs for common predicates as well as a compact rare filter.

## Other queries and measurement boundaries

[Disk controls](evidence/optional-controls.jsonl) kept each existing
snapshot fixed and switched all three reader decisions together.
All response digests and read counts matched. Times are first / repeat ms.

| Input | Query | Rows | Reader baseline | Reader defaults |
| --- | --- | ---: | ---: | ---: |
| Schema.org, GO, DBpedia | join | 162 | 10.21 / 0.94 | 10.13 / 0.93 |
| 1,000 objects | fixed | 102 | 7.91 / 1.46 | 7.81 / 1.39 |
| 1,000 objects | variable | 1,000 | 34.04 / 14.34 | 33.15 / 13.60 |
| 1,000 objects | union | 1,000 | 42.49 / 22.78 | 42.74 / 22.68 |
| 10,000 objects | fixed | 102 | 49.26 / 3.39 | 48.67 / 2.56 |
| 10,000 objects | variable | 1,000 | 102.86 / 34.75 | 95.30 / 26.58 |
| 10,000 objects | union | 1,000 | 207.18 / 130.37 | 208.07 / 131.77 |
| 544 graphs | fixed | 101 | 1.87 / 0.26 | 1.88 / 0.26 |
| 544 graphs | variable | 1,645 | 17.54 / 6.80 | 17.66 / 6.71 |

The 10,000-object union still scans every segment and showed a small
slowdown. The 5.8× repeat speedup applies to the rule lookup only.

The matrix contains 960 rule executions, 320 dense controls, 360 rare
lookups and 180 other controls, or **1,820 verified executions**. Each
cell uses five fresh processes, two executions each. The first includes
opening the catalog and building the directory. Both include parsing,
planning, evaluation and materializing answers. Times exclude process
startup, S3 client setup, printing and digest checks. Medians are computed
independently. Memory figures are maxima across trials. The 256 MiB RSS
watchdog covers the query process only. The page cache limit is 64 MiB.
The OS and server caches were left enabled on the Apple M3 host. Both
S3 servers used loopback HTTPS. [Cleanup records](evidence/optional-cleanup.json)
account for all 8,720 staged objects across 16 temporary prefixes.

The timing driver selected each setting explicitly. A separate release
CLI check with no optimization flags reproduced the default catalog,
pin and all 544 objects byte for byte. It returned the identical ordered
answer with 3,535 segment checks, 3,000 subject hits and 26 removals.
