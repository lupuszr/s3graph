# Dictionary-local hash joins

> Historical reproduction commands below use the [archived benchmark checkout](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028). For new runs use the [Rust runner](../../../benches/native/README.md).

On the ten-university LUBM triangle, the s3graph client used **63% less
peak RSS on MinIO and 67% less on RustFS**. The chosen plan and the 29
query GETs stayed identical. Moving term reconstruction to projection
removed the string work on the much larger intermediate relations.

## Final comparison

Both builds ran the hypergraph planner. The baseline was the local
implementation immediately before the binding changes. Commit c331530
alone lacks this planner. The default adaptive planner remains available
and is outside this comparison.

Each pair starts a new process and opens one reader. A pass times parsing,
planning and streaming through the last row. The first row is timed
separately. The second pass reuses the reader. Both passes retain output
for verification outside the timer. RSS is the maximum of sampled client
RSS and the process high-water mark, including retained output and caches.
It excludes the storage server. First means a fresh reader with no attempt
to flush OS or S3 caches. Five rounds rotate executable and query order.

### Q9 on 2,160,529 triples

Each entry compares the medians before and after the change. RSS is the
median of process peaks across the five pairs. Times are milliseconds.

| Storage | RSS MiB | First row | First pass | Repeat | First reads | Repeat reads |
|---|---:|---:|---:|---:|---:|---:|
| [MinIO](paired/minio/10) | 107.97 → 40.42 | 494.64 → 83.76 | 504.83 → 95.81 | 462.47 → 63.48 | 29 → 29 | 0 |
| [RustFS](paired/rustfs/10) | 108.70 → 36.17 | 467.27 → 74.36 | 476.83 → 86.01 | 442.35 → 58.81 | 29 → 29 | 0 |
| [Disk](paired/disk/10) | 82.91 → 49.05 | 75.66 → 11.95 | 475.28 → 142.79 | 417.75 → 88.32 | 797 → 797 | 0 |

All pairs produced 2,540 rows. S3 chose six scans and a hash tree. Both
builds read 1,845,509 B on S3. Disk chose a mix of lateral and hash joins,
7,623 dataset calls, and 11,719,960 B in each build. Reader open adds one
1,236 B catalog read per pair. Dictionary decoding on S3 went from
2,013,119 B to 1,606,704 B. The optimized worker was faster in all five
first passes and all five repeats on each backend.

### Broader check

Each time is the median of five sums across isolated queries. The S3 set
is Q1, Q2, Q4, Q8, Q9, Q11 and Q12 from the original remote experiment.
Disk covers all 14 queries, including Q6 and Q14 delegated as singletons.
The one-university graph contains 173,606 triples. Opening the reader is
outside the times and I/O totals.

| Storage | Universities | First ms | Repeat ms | GETs or disk reads | First bytes |
|---|---:|---:|---:|---:|---:|
| [MinIO](paired/minio/1) | 1 | 173.66 → 81.58 | 115.52 → 28.44 | 96 → 89 | 1,026,464 → 1,026,194 |
| [RustFS](paired/rustfs/1) | 1 | 152.55 → 64.05 | 109.37 → 28.67 | 96 → 89 | 1,026,464 → 1,026,194 |
| [Disk](paired/disk/1) | 1 | 132.45 → 63.57 | 111.96 → 47.93 | 316 → 311 | 2,881,086 → 2,876,929 |
| [MinIO](paired/minio/10) | 10 | 1,264.51 → 349.82 | 914.84 → 121.92 | 554 → 357 | 8,237,490 → 8,316,857 |
| [RustFS](paired/rustfs/10) | 10 | 1,124.31 → 273.96 | 863.28 → 115.40 | 554 → 357 | 8,237,490 → 8,316,857 |
| [Disk](paired/disk/10) | 10 | 1,185.94 → 493.09 | 1,044.58 → 387.54 | 1,702 → 1,629 | 20,702,919 → 20,616,027 |

On S3 at scale ten, total bytes rose 0.96% while GETs fell 35.6%. Q8
went from 283 to 160 GETs and 1,987,774 to 2,122,387 B. Q2 went from
79 to 28 GETs. Dictionary decoding for all seven fell from 9,213,194 to
3,246,217 B. Repeats issued zero additional GETs. Small queries have
little room to improve. For example, MinIO Q1 at scale ten used 10.03
and 10.17 MiB and took 6.49 and 6.36 ms. Five trials do not establish a
small difference. These loopback TLS results measure client behavior on
one machine. They do not predict distributed storage latency.

## Separate Q9 controls

An earlier five-way rotation on the same ten-university inputs isolates
the two capacity changes, the ID path and then the effect of packing the
build table. Each column reports median process peak MiB and median first
pass ms. See the compressed records for individual timing samples and
repeat passes. The two series have independent baselines.

| Build | [MinIO](variants/minio/10) | [RustFS](variants/rustfs/10) | [Disk](variants/disk/10) |
|---|---:|---:|---:|
| Original | 109.14 / 583.03 | 108.19 / 518.28 | 81.44 / 485.55 |
| Smaller reservations | 78.80 / 538.14 | 76.36 / 517.62 | 72.22 / 497.53 |
| Local IDs only | 57.94 / 133.37 | 60.77 / 120.64 | 57.11 / 142.54 |
| IDs and reservations | 50.59 / 123.04 | 47.83 / 117.15 | 53.67 / 149.55 |
| Plus contiguous build rows | 40.58 / 101.58 | 41.16 / 93.39 | 48.67 / 137.18 |

The ID variants in this first experiment coalesced dictionary ranges only
for remote storage. This increased disk Q9 reads to 1,190. The final
version coalesces on both and preserves the catalog check for an absent
predicate before opening a section. Use the final paired series above for
the shipping code. We did not test a packed table of full RDF objects.

## Representation and scope

- The [dataset adapter](../../../src/query/ids.rs) requires one physical
  section for the entire graph of an accepted, connected SELECT BGP. It
  encodes each local ID as a one-based NonZeroU32. A compile-time check
  enforces four bytes per optional slot. Zero denotes unbound. The few
  query constants outside the dictionary get distinct out-of-range handles.
  An absent constant cannot match a scan. A binding from a lateral probe
  already has its dictionary number.
- In these builds, multiple dictionaries used complete RDF terms and
  existing deduplication. The [follow-up study](../translation/README.md)
  measures query-local translation for that case.
  Equal local numbers from distinct dictionaries cannot establish identity.
  The general evaluator grows short tuple vectors with reserve_exact and
  starts a per-key vector with one element. Those changes also apply to the
  regular spareval path. Query plans, masks and on-disk layouts are unchanged.
- The [index iterator](../../../src/query/index.rs) checks page pins, bounds,
  ordering and ID ranges, then borrows the matching byte slice in any of
  the three permutations. The caller tests masks in SPO order. Page sharing
  uses the existing Bytes cache. Packed indexes and compressed frames still
  require decoding. Range coalescing can prefetch unused dictionary bytes.
- The [inner hash join](../../../vendor/spareval-planner/src/eval/packed.rs)
  moves slots into one contiguous vector, with a hash table of chain heads
  and two usize values per build row for the start and predecessor. These
  links cost 16 B per row on this host. No per-key vector or per-row heap
  buffer is retained by this table. Probes borrow slices and compare every
  overlapping binding on a hash hit. A high fan-out key yields one match at
  a time. Short-lived input and output tuples still allocate. Projected
  terms still require reconstruction and may allocate strings. There is no
  end-to-end zero-copy guarantee or hard cap on the size of a hash build.
- The planner still uses its original memory estimate for admission.
  The new local_ids metric reports the dictionary path actually used.
  The tests cover collisions, composite keys, bag multiplicity, unbound
  variables, language tags, typed values, blank nodes, masks, retained
  snapshots and cross-section identity.

## Reproduction and audit

The [planner guide](../../../HYPERGRAPH.md#reproduction) and
[LUBM instructions](../../../benches/lubm/README.md) describe fixture
generation. Use the same trace-enabled release runner in every case.
Each directory contains binary and input SHA-256 values, the selected
queries and five rounds of gzipped JSON lines. The worker checked columns,
row counts and the complete sorted answer bag against the SQLite oracle.
All 1,120 answers in the final pairs and 150 answers in the controls passed.
Plan IDs agreed across builds for each query on each backend and scale.

From the repository root, audit an archived pair with the existing reporter.

```sh
H="$PWD/benches/lubm"
D="$PWD/evidence/hypergraph/bindings"
python3 "$H/compare_lubm.py" "$D/paired/minio/10/runs.jsonl.gz" \
  evidence/lubm/ten/answers.json --baseline baseline --candidate hypergraph \
  --trials 5 --require-custom
```

Use evidence/lubm/answers.json for scale one. For the intermediate controls
use the variants directory, remove --require-custom and set --candidate
to cap, ids or idcap. The workers are separate builds. The baseline and cap
builds use the term dataset, ids and idcap use the local dataset without
the packed join. Only cap and idcap have both reservation changes among
those four. The original pre-optimization executables were local builds.
The hashes identify each run and the archive contains no executables.

For a fresh comparison, save the earlier runner as BEFORE and the candidate
as AFTER using absolute paths. In a generated LUBM directory run the commands
below. The remote harness requires the local TLS environment in the planner
guide. Use a different output directory for each backend.

```sh
python3 "$H/planner_matrix.py" "$AFTER" disk-memory --series stream \
  --variant "baseline=$BEFORE" --engines baseline hypergraph --trials 5
python3 "$H/remote_planner.py" "$AFTER" s3-memory \
  --variant "baseline=$BEFORE" --engines baseline hypergraph --trials 5 \
  --queries q01 q02 q04 q08 q09 q11 q12
```

For the five-way check, add --variant for each of cap, ids and idcap,
then use --engines baseline cap ids idcap hypergraph --queries q09.
Both local S3 wrappers used new random prefixes with two staged objects,
verified uploads and verified empty prefixes after deletion. The temporary
RustFS 1.1.0 process exited cleanly. MinIO used https://127.0.0.1:9000.
