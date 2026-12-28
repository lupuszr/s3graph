# Choosing an anchored join on RustFS

[Backlog](../../task.md) · [Previous comparison](P0.md) · [Measurements](../../evidence/io-joins/)

A scan can replace thousands of evaluator calls and still issue more GETs.
An example is a query for films from a particular country. Given the list
of subjects with the requested country, the second pattern only needs to
establish which of those subjects have the requested type. A general hash
join may fetch dictionary pages to construct every film in the graph.

## Full English DBpedia

The release benchmark ran on an Apple M3 Mac with 16 GiB RAM against
loopback RustFS. The isolated sources used `1ab6b82` plus P0 and this
change. Both invocations staged and verified 3,082 objects (49,641,040,480
bytes, 3,080 sections, 2,542,400,441 physical rows). The IBF target was
100,000 rows per partition. Both stores reported zero objects after cleanup.

The previous P0 reader completed 124/150 queries. Physical selection
completed **125/150**. Every answer returned by both matched, including
duplicates, across all three rounds and both passes. The earlier P0
measurement also reproduced exactly for GETs, bytes, internal calls and
answers or errors. The physical planner left 17 queries over the I/O
budget and eight unsupported `xsd:date` calls.

| Scope | Queries | First pass (s) | Repeat (s) | First GETs | First transfer (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Successful on both | 124 | 50.90 → 45.32 | 50.49 → 42.88 | 95,970 → 81,479 | 1,307.84 → 1,060.16 |
| All attempts | 150 | 114.40 → 111.96 | 114.58 → 106.68 | 214,271 → 194,945 | 3,722.83 → 3,403.53 |
| Physical planner examined keys | 31 | 41.56 → 31.80 | 41.82 → 30.68 | 82,174 → 62,781 | 1,072.13 → 752.60 |

Time is the median of three pass totals per arm. The last row includes
attempts that failed and overlaps the other two rows. The set of 31 was
identical across all passes. In each pass the planner chose 15 semijoins
and 21 probe operators, with four comparisons where at least one estimate
exceeded a remaining limit. It skipped 51,238 dictionary blocks across
index pages. Multiple visits can refer to one block, so this counter is
different from the number of avoided GETs.

| All 150 attempts | First pass | Repeat |
| --- | ---: | ---: |
| Reader CPU (s) | 34.99 → 33.61 | 35.62 → 32.59 |
| RustFS CPU (s) | 76.06 → 75.72 | 77.47 → 72.50 |
| Reader peak RSS (MiB) | 191.67 → 171.95 | 202.28 → 173.09 |
| RustFS peak RSS (MiB) | 147.05 → 147.52 | 138.64 → 144.06 |
| Simultaneous peak RSS (MiB) | 323.14 → 309.58 | 334.56 → 301.88 |
| Decoded (MB) | 1,889.17 → 1,601.09 | 1,886.29 → 1,598.57 |
| P95 per attempt (ms) | 3,932 → 4,038 | 4,008 → 3,991 |

RSS is the median of sampled peaks per pass. The simultaneous peak comes
from concurrent samples of both processes. Server memory can increase
while reader memory falls. These are process measurements and exclude
system-wide filesystem cache accounting.

### Cases and regressions

| QALD file | First GETs | First MB | Median first seconds | Rows |
| --- | ---: | ---: | ---: | ---: |
| `071-213` | 10,565 → 5,617 | 133.59 → 61.91 | 4.98 (aborted) → 2.52 | error → 49 |
| `042-140` | 11,431 → 5,544 | 124.26 → 44.82 | 5.90 → 2.46 | 1 |
| `072-209` | 2,970 → 1,163 | 49.51 → 10.96 | 1.79 → 0.57 | 7 |
| `069-83` | 480 → 574 | 4.87 → 8.60 | 0.28 → 0.40 | 22 |

The Czech films query (`071-213`) supplied 6,521 distinct bound keys.
One POS membership test skipped 10,117 dictionary blocks. The
[separate stock-plan check](../../evidence/io-joins/reference.json)
confirmed the 49-row fingerprint. The earlier time is time to failure,
so a speedup ratio for this query would be misleading.

On the first pass 21 queries made fewer GETs, 115 made the same number
and 14 made more. Cache effects can cross query boundaries. For example,
`069-83` chose probes and paid more in exact verification. The routing
estimate does not predict every dictionary hit. The all-attempt first-pass
P95 rose 2.7%. First-pass elapsed totals ranged from 114.01 to 119.04 s
for P0 and 106.29 to 136.20 s for physical selection. One of three first
passes and one of three repeats were slower for the new planner across
all attempts. The GET counts were identical across rounds for each
configuration and pass. This version initially shipped as an experiment.
The [default reader replay](READ_DEFAULTS.md) covers the revised cost model.

[Combined medians](../../evidence/io-joins/full.json) ·
[First round](../../evidence/io-joins/full-first.jsonl.gz) ·
[Two additional rounds](../../evidence/io-joins/full-rotation.jsonl.gz)

## Usage

```sh
s3graph query ./fine ./question.rq --union --optimize partitions,aggregates,io-joins
```

```rust
use s3graph::reader::{ReadOptimizations, Reader};

fn choose(reader: &mut Reader) {
    reader.set_optimizations(ReadOptimizations {
        io_joins: true,
        ..ReadOptimizations::NONE
    });
}
```

The setting enables cost-based joins. Use `ReadOptimizations::ALL` for the
combined configuration, now the default. Join planning requires the
`lateral` feature. The page layout, cache size and read
limits stay the same.

## Decision and execution

This section describes the first version measured here. The
[updated planner](PROBE_COST.md) also prices RDF verification and
checks the observed prefix width before reading index leaves.

1. In a dependent join over the default graph (including union mode),
   look for a constant predicate with one fixed endpoint. The other endpoint
   must be bound by the complete left input. Use the existing lookahead
   (8,192 rows, estimated 4 MiB) and keep the continuation for overflow.
   A sliced query, an explicit dataset or a reader without eligible external
   IBF routing retains its existing path.
2. Sort the left RDF spellings and remember the position of every occurrence.
   Price the distinct uncached routing ranges for dependent lookups from the
   authenticated directory. This is a routing estimate. Exact verification
   can cost additional reads, and a short posting list can bypass routing.
3. Route the fixed endpoint once and intersect it with predicate postings,
   graph scope and applicable subject bounds. Estimate an index descent,
   dictionary lookups and cold roots from each candidate section's pins.
   The estimates account for cached sections and roots. Data distribution,
   false positives, range grouping and eviction can change actual cost.
4. Prefer a plan estimated to fit the remaining request and transfer limits
   if the other exceeds either. Otherwise compare transferred bytes plus
   a per-read allowance of 250,000 bytes on remote storage or 12,000 on disk,
   consistent with the existing latency and throughput model. A forecast
   cannot authorize a read past the configured limits.
5. For an existence test (a semijoin), walk the matching POS or SPO prefix.
   Apply deletion masks in SPO order. Use the sparse dictionary separators
   to skip blocks with no outstanding candidate. Coalesce eligible cold
   pages under the existing range policy. Check complete RDF terms within
   their own dictionaries. Stop once every key has a witness. Emit each
   surviving left binding in its original position, preserving multiplicity
   even if the witness appears in several sections.

The lookahead bounds the input to the operator. The additional sort,
serialized key buffer and positions use memory proportional to that input.
No permanent per-triple data is added.

## Reproduction

Use the [P0 inputs](P0.md#reproduce) and the same 100,000-row target for
the external IBF. Both readers see one identical fine-grained catalog. The
`base` arm here enables all three original P0 strategies. The `io` arm
adds physical join selection. Both run the same release binary.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked --bin s3graph
cargo build --release --locked --manifest-path benches/native/Cargo.toml \
  --bin bench-run --example p0_summary
out=$(mktemp -d "$PWD/work/io-joins.XXXXXXXX")
(cd "$QALD" && shasum -a 256 -c "$OLDPWD/benches/native/qald9-sparql.sha256")
target/release/s3graph reindex-ibf "$SNAPSHOT" "$out/fine" --rows-per-partition 100000
target/release/bench-run ibf "$out/fine" "$QALD" "$out/full.jsonl" \
  --compare-io --union --record-errors --rounds 1 --progress \
  --check-recovered "$out/reference.json" --rustfs "$RUSTFS_BIN"
target/release/bench-run ibf "$out/fine" "$QALD" "$out/rotation.jsonl" \
  --compare-io --union --record-errors --rounds 2 --progress \
  --check-recovered "$out/second-reference.json" --rustfs "$RUSTFS_BIN"
cmp "$out/reference.json" "$out/second-reference.json"
target/release/examples/p0_summary "$out/full.jsonl" "$out/rotation.jsonl" > "$out/full.json"
```

The two invocations stage the same payload in fresh loopback RustFS
servers. Arm order across three rounds is base/io, base/io and io/base.
The second invocation reuses the server between its two rounds. The
summary checks headers, full query coverage and cleanup in each file,
then computes medians across all three rounds. It also lists the query
names for which the planner examined keys in any pass (`decisions`).
The same set is used for both arms and includes unsuccessful attempts.

Each trial starts a new reader against its invocation's RustFS.
It replays the sorted files twice with a 64 MiB page cache. The server
and OS can retain data. The 150 QALD-9 files are direct SPARQL (126
original, 24 repaired). There is no neural retrieval step. Timed queries
keep limits of 32,768 reads, 128 MiB transferred, 512 MiB decoded and
180 seconds. The single catalog GET per reader, answer fingerprinting,
staging and cleanup are outside query time.

The reader checks SELECT multisets including duplicates and ASK booleans.
The paired group must finish in both passes of every round in both arms.
All-attempt totals include the work of failed queries. The optional
`--check-recovered` runs after RustFS cleanup. It uses the stock planner
on the local snapshot with a separate 262,144-read, 1 GiB transfer, 4 GiB
decode and 600-second allowance to check answers that lacked a completed
baseline. This test measures agreement between execution paths on the
same data. It cannot establish accuracy against a different DBpedia release.

## Controls

Run five rotating rounds without `--union` or `--check-recovered` on each
of the [P0 control fixtures](P0.md#reproduce). Keep `--record-errors`
only on the 151-section DBpedia subset. Supply the SQLite answer file to
LUBM with `--oracle`. Times are medians of paired pass totals in ms.
The following table shows previous P0 and P0 with physical selection.

| Set | Completed by both | First (ms) | Repeat (ms) | First GETs, both |
| --- | ---: | ---: | ---: | ---: |
| DBpedia subset | 142/150 | 13,166.6 → 14,935.0 | 13,282.1 → 12,797.1 | 159 |
| DKG aggregates | 12/12 | 41.53 → 42.39 | 20.09 → 20.82 | 54 |
| DKG subjects | 16/16 | 149.13 → 155.73 | 112.96 → 113.62 | 68 |
| LUBM 10 | 14/14 | 1,103.88 → 1,113.09 | 859.74 → 861.37 | 365 |

Every repeat used zero GETs on these controls. GET counts and transferred
bytes were unchanged in all four sets. No physical semijoin ran on the
DKG and LUBM controls. The DBpedia subset had 28 queries with a physical
decision. For those 28 the median first pass was 196.94 → 185.85 ms and
the repeat was 168.56 → 191.14 ms. Query `138-95` alone took 10.04–25.93 s
on first passes. Its ordered LIMIT keeps the same 521,493 evaluator calls
in both arms. The subset's first-pass slowdown of 13.4% is sensitive to
that variance. The separate LAN copy of the full snapshot was in progress
during the controls. Local reindexing was paused.
