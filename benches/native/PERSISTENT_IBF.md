# Paged routing for ordinary SPARQL

A bound subject or object selects one hash partition in its role. That page
covers all sections of a standalone snapshot. For two bound endpoints the
reader intersects their candidate lists. Every positive still goes through
the graph, predicate and RDF checks and any deletion masks. A negative on a
verified page can eliminate a section without opening its RDF dictionary.

[Binary layout](../../FORMAT.md#paged-interleaved-bloom-filters) ·
[Previous in-memory experiments and query selection](IBF.md) ·
[Raw paired runs](../../evidence/ibf-sparql/)

## Scope

- The prepared-input writer creates a shared index for eight or more
  nonempty inputs. Use `s3graph reindex-ibf SOURCE NEW` for an existing
  immutable snapshot. It scans verified SPO and dictionary pages, hard-links
  RDF objects, and creates a new catalog, pin and `ibf.bin`. Keep both
  directories immutable and on the same filesystem. Publish all new objects
  to a fresh prefix with the new pin. Packing keeps the same ordinal order.
- Choose the bucket count per role by dividing physical rows by 400,000,
  rounding up to a power of two and clamping to 1 through 65,536. Construction
  holds the current section's role flags and hashes, then transposes one
  temporary partition at a time using up to 128 temporary files. Memory
  depends on section size, bucket occupancy and partition size. Budget
  additional scratch space for intermediate columns during construction.
- The old 32 MiB input ceiling only applies to opportunistic in-memory
  learning when persistent coverage is absent. A persisted index uses
  verified, reference-counted ranges in the normal reader LRU. The catalog
  directory and ordinal map are separate from that LRU. Per-query I/O and
  decoded-byte budgets, catalog and page validation still apply.
- Transactional writes use a separate filter for each immutable section.
  The target is 32,768 rows per bucket. Pages totaling at most 2,048 bytes
  are inline. Larger ones use a prefix of the section, so a broad cold
  probe can need one range per candidate section per bound role. These
  writes add no separate object publication. Existing unindexed sections
  pass through to exact lookup. A DELETE mask can leave false positives.
  A rewrite builds new filters and the old snapshot keeps its old ones.
- Predicate-only scans skip endpoint routing. Fixed graph and FROM paths
  skip it when fewer than eight sections remain. Full-scan and single-range
  controls, explicit aggregate workspace limits and `set_adaptive_ibf(false)`
  bypass automatic routing. Explicitly attached filters take precedence.

## Measurement protocol

The native driver starts an isolated RustFS on loopback with TLS, verifies
the uploaded objects and keeps the server running across workers. Each arm
opens a fresh reader against the same indexed snapshot, with routing off
or on. One catalog GET is outside the timer per worker. First and repeat
are ordered passes over all files in that reader, including parsing, planning,
evaluation and collecting the results. Neither the OS cache nor RustFS is
flushed. Query order can affect cache residency. The reader LRU is 64 MiB.
Queries retain the default 32,768-read, 128 MiB transfer and 512 MiB decoded
budgets. A read also checks elapsed time against 180 seconds.

Sorted SELECT binding multisets, including multiplicity, and ASK values
must agree across all successful executions. An error never establishes a
reference. Matched figures include only queries that finished in every arm
and pass. All-attempt figures include errors. RSS is the sampled maximum
during a pass, including allocator retention and collected results. GETs
include filter pages. Durations exclude building, staging, catalog open,
answer hashing and cleanup. MB uses decimal bytes. RSS uses MiB.

These are direct SPARQL runs. The 150 QALD-9 files contain 126 original
queries and 24 with syntax or prefix repairs. Their [hashes](qald9-sparql.sha256)
are pinned. There is no question answering model, semantic ranking or
comparison with natural-language gold answers. A SELECT can correctly return
zero rows on an incomplete graph.

## Full English DBpedia index

The [build measurements](../../evidence/ibf-sparql/paged-full-build.json)
cover every one of the 3,080 indexed sections in the frozen English 2016-10
snapshot on a four-vCPU Linux container with 8 GiB RAM and NAS-backed
storage. The original import produced 2,542,400,441 physical rows. The files
can contain duplicate triples across sections and that import rejected
33,104,261 input rows. All numbered RDF objects remained byte-identical.

| Component | Original bytes | Indexed bytes |
| --- | ---: | ---: |
| RDF | 46,344,138,583 | 46,344,138,583 |
| Catalog | 1,640,266 | 2,254,495 |
| IBF | 0 | 2,187,731,434 |
| Total | 46,345,778,849 | 48,534,124,512 |

The backfill added 2,188,345,663 bytes (4.72% or 0.861 B per physical row).
It took 5,500.312 s wall time, 1,825.748 s user CPU and 64.933 s kernel
CPU. The largest observed Linux `VmHWM` was 89,684 KiB (87.6 MiB)
for the build process. This excludes the kernel file cache, RustFS, and
the reader. The 8,192 buckets per role give 16,384 separately authenticated
ranges and a 655,409-byte uncompressed directory before block framing.
The reader fetches the directory with the catalog. The full index build
and the RustFS query replay are separate measurements.

### Full replay on RustFS

The [paired run](../../evidence/ibf-sparql/paged-full.jsonl.gz) used
RustFS 1.1.0 with all 3,082 objects (48,534,124,512 bytes), including the
new index in both arms. There was one pair of workers. The reference
reader ran first, then the reader with automatic routing enabled.
Each worker fetched the 2,254,495-byte catalog once before its two passes.
The [per-query results](../../evidence/ibf-sparql/paged-full-by-query.csv)
include all 600 executions. Each pass below covers the full snapshot.

**Run status.** Both workers completed and the driver checked all answers.
The run then exited with status 1 during teardown. RustFS returned HTTP 503
while cleaning the disposable bucket. There is no final S3 inventory receipt.
The archived three-line JSONL is unmodified (uncompressed SHA-256
`520f523d02dd49ceb3421683039b43cd2452efa1bad247532c40454a6c235fa3`).
After exit we independently verified that the trial RustFS process was gone
and its temporary directory contained zero entries. The retained indexed
snapshot still shares all 3,080 numbered object files with its source.

| Scope | Pass | Total seconds off → on | GETs off → on | Transfer MB off → on | Reader CPU seconds off → on |
| --- | --- | ---: | ---: | ---: | ---: |
| 87 matched | First | 368.27 → 39.00 | 48,154 → 12,462 | 674.81 → 321.99 | 80.22 → 15.34 |
| 87 matched | Repeat | 135.89 → 31.28 | 48,313 → 12,448 | 684.51 → 321.40 | 61.66 → 14.36 |
| 150 attempts | First | 4,656.43 → 478.48 | 410,495 → 137,247 | 7,315.27 → 4,644.19 | 2,191.27 → 188.16 |
| 150 attempts | Repeat | 2,711.48 → 376.68 | 425,281 → 137,217 | 7,742.27 → 4,643.60 | 2,068.14 → 177.18 |

The same 87 queries completed with routing disabled in both passes.
With routing enabled all 87 answers matched and 28 additional queries
completed, for 115 in each pass. The common set contains 77 nonempty
SELECTs, eight empty SELECTs and two true ASK answers. The 28 additional
successes include 21 nonempty SELECTs, five empty SELECTs and two false
ASK answers. Agreement across passes does not establish accuracy against
QALD's original answers. Both readers rejected the same eight queries
using unsupported `xsd:date` calls. I/O budget errors fell from 55 to 27.
All remaining 27 stopped within 146 kB of the per-query 128 MiB limit.

All 87 matched queries took less time with routing in both passes, and
86 used fewer GETs. Their median times went from 785.1 to 56.8 ms on the
first pass and from 430.9 to 42.1 ms on repeat. The ratios of **total**
matched time were 9.44× and 4.34×. Treat wall times as directional. A
fixed run order and shared OS cache can favor the second reader.
The I/O counts cover the same SPARQL work in each matched pair.

| All 150 attempts | First off → on | Repeat off → on |
| --- | ---: | ---: |
| Peak reader RSS, MiB | 222.75 → 181.67 | 230.05 → 190.09 |
| Peak RustFS RSS, MiB | 307.98 → 291.29 | 305.57 → 280.68 |
| Peak combined RSS, MiB | 530.73 → 454.76 | 531.77 → 462.64 |
| RustFS CPU, seconds | 785.97 → 239.58 | 712.43 → 214.92 |
| RustFS Linux process read bytes, GB | 32.47 → 10.09 | 18.62 → 2.22 |
| Logical section checks | 290,705,800 → 1,176,648 | 295,673,840 → 1,177,306 |

Combined RSS is sampled concurrently. Linux process I/O counters can
include readahead and cache effects. They cannot measure NAS network traffic.
The original diagnostic subtotals `ibf_reads` and `ibf_bytes` could include
attempted pages refused by the budget. The reader now counts those pages
only after a successful fetch. The total `gets` and `bytes` used above
already exclude rejected requests. The raw run retains its original counters.

Paging does not eliminate high fan-out joins. For example, query 50 asks
for the highest volcano in Africa. Its first pass with routing returned one
row after 419 pattern calls and 3,854 GETs, including 360 filter GETs.
`ORDER BY` and `LIMIT 1` still require comparing multiple candidates.

### Why a single ASK used 3,752 GETs

Query `055-117` checks one exact triple.

```sparql
PREFIX dbr: <http://dbpedia.org/resource/>
ASK WHERE { dbr:Pamela_Anderson a <http://dbpedia.org/class/yago/WikicatAmericanVegans> }
```

This snapshot has one section per RDF object. Each has its own sorted
indexes and term IDs. The subject's lexical bounds allowed 3,069 of
3,080 sections. The predicate list for `rdf:type` allowed 2,194. Their
intersection still contained 2,186. A dictionary root locates a term's
page. The reader must check the subject and, if present, resolve the object
as well. A missing ID is enough to skip the section. Coalescing cannot
merge ranges from different objects.

On RustFS the reference arm made one pattern call, checked 3,080 sections
and took 39.111 s (16.729 s on repeat) to exhaust its transfer budget.
A [separate range replay](../../evidence/ibf-sparql/paged-q117-ranges.csv.gz)
used a fresh reader on the same immutable files, union enabled and automatic
routing disabled. A read-only store wrapper recorded object ID, offset and
length, classifying each range against its section's catalog pins. For this
diagnostic only, the I/O limits were 256 MiB and 1,200 seconds. The first
3,752 ranges reproduce the RustFS byte total exactly. Times below refer
only to the original RustFS run.

| Range type | Reads before cutoff | Bytes before cutoff | Reads to completion | Bytes to completion |
| --- | ---: | ---: | ---: | ---: |
| Dictionary root | 1,721 | 120,829,407 | 2,186 | 141,718,042 |
| Dictionary page | 2,031 | 13,317,355 | 2,508 | 15,813,670 |
| SPO, POS, OSP | 0 | 0 | 0 | 0 |
| Total | 3,752 | 134,146,762 | 4,694 | 157,531,712 |

Of the first 1,721 files, 1,411 needed two reads each and 310 needed
three reads each. All ranges were distinct. The next 99,618-byte
root exceeded the remaining 70,966 bytes. With the larger diagnostic
budget the reference reader finished and returned `false`.

With routing enabled, one 118,088-byte subject page identified 191
possible sections and one 145,677-byte object page identified 42. Only
sections 3, 17 and 114 appeared in both sets. The catalog excluded
`rdf:type` in all three. The same `false` result took two GETs, 263,765
bytes and no RDF reads (17.565 ms first, 10.588 ms repeat). This is a
negative answer on this snapshot. A positive candidate still requires
exact verification.

## English DBpedia, mapping-based objects

The local `mappingbased_objects_en` input SHA-256 was
`a5811aa5a6bea87e7e75db3f3ef7a9ce55e588dc61f72fec5c920b718f9c5953`.
Preparation recorded 18,746,172 valid rows, two rejected lines (9,654,322
and 15,803,534), 18,746,171 unique triples and 5,901,217 distinct terms.
The fixture partitions the sorted SPO stream into 151 contiguous sections
in the default graph. This placement favors subject locality. It is only
one component of DBpedia and excludes other files such as labels and types.

| Measurement | Value |
| --- | ---: |
| RDF bytes, unchanged | 360,106,638 |
| Catalog, before → after | 226,867 → 231,939 B |
| IBF object, 64 buckets per role | 16,017,424 B |
| Additional bytes including catalog growth | 16,022,496 B (+4.45%) |
| Backfill time, one local run | 5.07 s |
| Backfill peak RSS, macOS time -l | 74.8 MiB |

Backfill excludes RDF preparation and fixture creation. There is no
alignment padding or unused lane in a final group. The bit counts include
word rounding, width quantization and the page group headers.

### Mapping-based objects on local RustFS

| Workload | First off → on | Repeat off → on | First GETs | First transfer MB | First reader peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| QALD, 140 matched | 87.63 → 23.59 s | 110.54 → 35.31 s | 92,796 → 44,361 | 562.74 → 318.57 | 138.0 → 138.6 |
| QALD, 150 attempts | 447.69 → 34.68 s | 472.67 → 46.26 s | 110,145 → 61,260 | 710.45 → 477.27 | 138.0 → 138.6 |
| 32 endpoint lookups | 8.80 → 4.65 s | 5.13 → 5.69 s | 12,760 → 9,411 | 102.08 → 84.09 | 143.2 → 135.5 |

The [QALD run](../../evidence/ibf-sparql/paged-map.jsonl.gz) is one
off/on pair. Local compilation overlapped part of the run. Treat timings as
exploratory. Of the 140 common successes, 96 SELECTs returned no rows.
Eight unsupported date calls failed with both configurations. Without IBF,
IDs 214 and 149 both ran into the read time check near 180 seconds.
With IBF, 214 returned one row in 1.64 s and 149 still exhausted its
I/O budget, this time near 128 MiB in 9.44 s. Those two queries explain
most of the all-attempt difference. On the 140 matched queries the 44,361
GETs included 278 filter reads (36.05 MB). First-pass reader CPU fell
from 56.29 to 9.34 seconds.

The [endpoint run](../../evidence/ibf-sparql/paged-endpoints.jsonl.gz)
uses two pairs in opposite orders. Every query returned rows. The 16
subject lookups returned 161 rows and took 2,281 → 159 first-pass GETs.
The 16 object lookups returned 120,770 rows and took 10,479 → 9,252 GETs.
Common objects have little to prune in this layout. The first-pass
baseline varied from 5.55 to 12.04 seconds. The repeat median regressed
11% despite fewer GETs (11,933 → 8,851). Both passes read 31 filter
ranges (3.93 MB) with one cache hit each. The working set exceeded the
reader cache. This is insufficient evidence of a general warm speedup.

## Smaller controls

Two pairs per workload in opposite arm order. Values are medians of the
two pass totals per arm. The 355,458-triple DBpedia fixture has 151 sections
and includes more types of facts than the mapping-based objects file.

| Workload | First off → on | Repeat off → on | First GETs | First reader peak MiB |
| --- | ---: | ---: | ---: | ---: |
| DBpedia, 135 matched queries | 25,482 → 845 ms | 25,286 → 672 ms | 151 → 153 | 47.9 → 72.6 |
| DBpedia, 150 attempts | 48,778 → 29,200 ms | 50,189 → 25,813 ms | 151 → 153 | 47.9 → 163.7 |
| DKG, 16 bound subjects | 2,283 → 144 ms | 2,299 → 112 ms | 5,837 → 65 | 208.4 → 63.4 |

On the small DBpedia fixture, 135 queries completed without IBF and 142
with it. All 142 successful answers also matched the [archived single-section
control](../../evidence/ibf-sparql/db355-1.jsonl.gz), including the seven
that only succeeded with IBF here. Eight unsupported `xsd:date` calls
failed in both arms. Seven
queries exceeded the decoded-byte budget only without IBF. On the common
135, first-pass decoding fell from 3,961.84 to 35.29 MB, but transfer
increased from 8.25 to 8.76 MB. All RDF objects fit in the cache. Two
extra GETs read the entire 506,642-byte IBF. Neither arm needed repeat GETs.
The seven additional successes account for most of the remaining execution
time. The higher RSS matters even though more queries complete.

On DKG, all 16 queries returned identical nonempty results (590 rows),
also matching the [prior run](../../evidence/ibf-sparql/subjects.jsonl.gz). The 65 GETs
include seven IBF reads. First-pass transfer fell from 124.45 to 2.02 MB,
including 1.52 MB of IBF data. The repeat needed no GETs with IBF and
5,837 without. The published measurements use the same catalog in both
arms, so the cost of storing the new index is reported separately.

## Reproduction

Use a fresh output directory for every run. Set `RUSTFS_BIN` to the local
RustFS binary. The JSONL header pins its SHA-256 and the catalog digest.
From the repository root, build both workspaces into the same target.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked
cargo build --release --locked --manifest-path benches/native/Cargo.toml \
  --example shard_ibf --bin bench-run
export S3GRAPH="$CARGO_TARGET_DIR/release/s3graph"
export BENCH_RUN="$CARGO_TARGET_DIR/release/bench-run"
export RUSTFS_BIN
"$CARGO_TARGET_DIR/release/examples/shard_ibf" "$PREPARED" "$OUT/base" \
  --sections 151 --endpoint-queries "$OUT/endpoints"
"$S3GRAPH" reindex-ibf "$OUT/base" "$OUT/indexed"
"$BENCH_RUN" ibf "$OUT/indexed" "$QALD" "$OUT/map.jsonl" \
  --rustfs "$RUSTFS_BIN" --adaptive --rounds 1 --record-errors --progress
"$BENCH_RUN" ibf "$OUT/indexed" "$OUT/endpoints" "$OUT/endpoints.jsonl" \
  --rustfs "$RUSTFS_BIN" --adaptive --rounds 2 --record-errors --progress
```

`PREPARED` holds the sorted `terms` and `spo` files from the same source.
The endpoint suite uses both roles from the midpoint of each of 16
equal-width SPO rank intervals. For the smaller controls, reindex the
[earlier fixtures](IBF.md), use two rounds, and pass `--record-errors`
only for QALD. Raw files have the prefix `paged-`.

### Full English DBpedia replay

The [full replay script](full-ibf.sh) checks the existing source catalog
digest and all 150 query digests before building or staging. Use the
original 2016-10 English snapshot with 3,080 sections, 2,542,400,441
physical records and 46,345,778,849 bytes including the original catalog.
It has duplicates across sections and the original import recorded
33,104,261 rejected input rows. The query driver uses union semantics for
this named graph. Provision space for temporary columns, the new index
and an isolated RustFS copy of all objects. Keep the source read-only.

```sh
ROUNDS=1 benches/native/full-ibf.sh "$SNAPSHOT" "$QALD" "$OUT/full"
```

The recorded full run used one pair. Omit `ROUNDS=1` to request the
default second pair in the opposite order. Check for two workers per pair
and a final cleanup record with zero remaining objects.

### Reproduce the range breakdown

The local diagnostic below uses the same reader and immutable objects.
It excludes catalog open, logs completed read ranges in CSV order, and
reports the answer or error on stderr. It retains one record per range
and never stores the returned page bodies in the trace. Concurrent
prefetches can finish in a different order. Run this separately from
timed trials.

```sh
cargo build --locked --release --manifest-path benches/native/Cargo.toml \
  --example trace_ranges
trace="$CARGO_TARGET_DIR/release/examples/trace_ranges"
db="$OUT/full/indexed"
q="$QALD/055-117.rq"
"$trace" "$db" "$q" --union --no-ibf --max-mib 256 --seconds 1200 > "$OUT/baseline.csv"
"$trace" "$db" "$q" --union > "$OUT/routed.csv"
```

For the original cutoff, remove `--max-mib 256 --seconds 1200`. The tool
flushes the trace before returning the I/O error. Ranges spanning several
regions, such as a prefetch of a small section, are labeled `mixed`.
