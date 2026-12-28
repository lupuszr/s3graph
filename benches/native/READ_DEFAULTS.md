# Four read strategies enabled by default

[Read options](../../README.md#read-strategies) · [Raw RustFS measurements](../../evidence/read-defaults/) · [Previous cost model study](PROBE_COST.md)

A fresh reader enables the four available strategies on both existing
and newly built snapshots. No changes to the stored catalog, RDF data,
IBF partition size, page cache or request budget are required.

| CLI name | Rust field | Eligible work |
| --- | --- | --- |
| `partitions` | `partition_probes` | Order, group or bypass reads of persistent Bloom filter partitions. |
| `aggregates` | `index_aggregates` | Answer supported counts, groups, extrema and existence checks with indexes. |
| `joins` | `cost_joins` | Estimate the cost of eligible joins and revisit choices once bindings are available. |
| `io-joins` | `io_joins` | Compare dependent point lookups with a prefix semijoin. Price routing, RDF verification and scan width. |

Join planning uses the standard `lateral` build. The four switches control
eligibility. The planner can keep the ordinary evaluation path. Explicit
datasets, order-sensitive queries and operator shapes that fail the safety
checks still use existing fallbacks. No Bloom positive is accepted as an RDF
match without checking the underlying data.

## Configuration

Omit `--optimize` for the defaults. A supplied list is an allowlist.
`io-joins` implies `joins`. `none` must appear alone. It restores the
previous configuration of these four switches. Other features, such as
automatic IBF routing, Hypergraph and transactional `COUNT(*)`, retain
their own settings.

```sh
s3graph query ./indexed ./question.rq --union
s3graph query ./indexed ./question.rq --union --optimize none
s3graph tx ./db query ./question.rq --version 3 --optimize partitions,aggregates,joins
s3graph serve ./db --optimize partitions,aggregates
```

The HTTP option applies to current, versioned and timestamped query
requests for that server. In Rust, both `Reader` and `PreparedSnapshot`
accept `set_optimizations`. Code that previously used `..Default::default()`
to enable a single strategy should use `..ReadOptimizations::NONE` to keep
that selection.

```rust
use s3graph::reader::{ReadOptimizations, Reader};

fn aggregates_only(reader: &mut Reader) {
    reader.set_optimizations(ReadOptimizations {
        index_aggregates: true,
        ..ReadOptimizations::NONE
    });
}
```

## Full English DBpedia

All arrows go from the previous configuration to the new defaults. Three
alternating rounds ran all 150 pinned QALD-9 SPARQL files on the union of
3,080 sections, with 2,542,400,441 physical rows. The pinned RustFS layout
consisted of 3,082 objects totaling 49,641,040,480 bytes. The underlying
graph and IBF catalog match the [probe cost replay](PROBE_COST.md).

**120 → 125 completed.** Every answer common to both configurations
matched across all three rounds and both passes. No completed answer was
lost. Seventeen queries still reached the I/O budget and eight used an
unsupported `xsd:date` function. All 125 successful answers and all 25
failures of the new defaults match the previous explicit four-strategy
run, as do the corresponding GETs, bytes, decoded bytes, IBF reads and
pattern calls.

For the same 120 answers, first-pass time fell **24.6%**, range GETs
**22.7%** and transfer **27.9%**. The repeat took **30.5%** less time.
Including work up to failure, first-pass elapsed time fell **16.8%**
while delivering five more answers. For this comparison the physical
join pricing row is a subset of all attempts and includes failed work.

Times are medians of per-pass totals. RSS is the median of sampled peak
resident memory within each scope. Simultaneous RSS uses both processes
at each sample time. Adding their separate peaks would overstate the
memory they used together. The reader cache stays at 64 MiB per arm.
MB is decimal, MiB binary. CPU columns report process CPU time.

[Raw trials](../../evidence/read-defaults/full.jsonl.gz) · [Summary](../../evidence/read-defaults/full.json) · [Additional answer checks](../../evidence/read-defaults/reference.json)

| Scope | Queries | First GETs | First MB | First (s) | Repeat (s) | First reader RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Same successful answers | 120 | 82,090 → 63,451 | 1,199.97 → 865.51 | 43.392 → 32.727 | 44.491 → 30.933 | 180.6 → 174.8 |
| All attempts | 150 | 214,453 → 194,312 | 4,152.39 → 3,388.31 | 119.136 → 99.153 | 122.321 → 94.352 | 180.9 → 186.3 |
| Physical join pricing | 31 | 82,777 → 62,061 | 1,369.24 → 735.49 | 43.601 → 28.458 | 44.705 → 27.438 | 174.3 → 177.1 |

### All attempts, including partial work

| Metric | First pass | Repeat |
| --- | ---: | ---: |
| Range GETs | 214,453 → 194,312 | 214,302 → 194,169 |
| IBF reads | 59,566 → 42,122 | 59,567 → 42,121 |
| Transfer (MB) | 4,152.39 → 3,388.31 | 4,149.66 → 3,384.98 |
| Decoded (MB) | 1,906.46 → 1,594.33 | 1,904.14 → 1,591.45 |
| Pattern calls | 82,398 → 71,732 | 82,398 → 71,732 |
| Elapsed (s) | 119.136 → 99.153 | 122.321 → 94.352 |
| P95 per attempt (ms) | 4,153.7 → 3,667.9 | 4,249.0 → 3,506.2 |
| Reader CPU (s) | 30.78 → 30.61 | 31.58 → 29.61 |
| RustFS CPU (s) | 70.93 → 69.76 | 73.59 → 66.04 |
| Reader RSS (MiB) | 180.89 → 186.33 | 170.91 → 188.31 |
| RustFS RSS (MiB) | 143.05 → 161.33 | 133.52 → 154.77 |
| Simultaneous RSS (MiB) | 289.58 → 339.80 | 291.03 → 332.55 |

### Same successful answers

| Metric | First pass | Repeat |
| --- | ---: | ---: |
| Range GETs | 82,090 → 63,451 | 81,939 → 63,308 |
| IBF reads | 11,068 → 5,191 | 11,069 → 5,190 |
| Transfer (MB) | 1,199.97 → 865.51 | 1,197.24 → 862.17 |
| Decoded (MB) | 967.77 → 642.96 | 965.45 → 640.09 |
| Pattern calls | 15,742 → 8,322 | 15,742 → 8,322 |
| Elapsed (s) | 43.392 → 32.727 | 44.491 → 30.933 |
| P95 per attempt (ms) | 2,165.6 → 1,629.5 | 2,204.7 → 1,602.3 |
| Reader CPU (s) | 10.97 → 8.44 | 11.35 → 8.09 |
| RustFS CPU (s) | 26.61 → 21.29 | 27.51 → 19.88 |
| Reader RSS (MiB) | 180.61 → 174.83 | 169.77 → 185.06 |
| RustFS RSS (MiB) | 143.05 → 157.61 | 132.17 → 152.88 |
| Simultaneous RSS (MiB) | 287.94 → 324.44 | 289.16 → 332.06 |

### Additional completions

| Query | Rows | GETs before failure | GETs to completion | Transferred (MB) |
| --- | ---: | ---: | ---: | ---: |
| `021-214` | 2 | 3,558 | 681 | 134.19 → 9.86 |
| `044-137` | 11 | 8,470 | 7,845 | 134.18 → 65.59 |
| `071-213` | 49 | 7,476 | 5,611 | 134.18 → 61.79 |
| `115-182` | 1,503 | 7,895 | 4,389 | 134.18 → 68.00 |
| `128-38` | 0 | 3,685 | 4,449 | 134.18 → 36.12 |

### First-pass variation

| Round | 120 common (s) | All 150 (s) | All 150 reader RSS (MiB) |
| --- | ---: | ---: | ---: |
| 1 | 41.38 → 31.35 | 112.73 → 97.16 | 174.28 → 177.12 |
| 2 | 43.83 → 32.73 | 120.26 → 99.15 | 182.25 → 186.81 |
| 3 | 43.39 → 33.32 | 119.14 → 101.82 | 180.89 → 186.33 |

### Tradeoffs

Among the common successes, 37 queries used fewer GETs on the first
pass, 69 were unchanged and 14 used more. The largest saving was
`042-140` (12,495 → 5,544 GETs). The largest increase was `140-115`
(1,233 → 1,284). These are whole-query measurements in suite order.
Different cache contents can affect even the queries with identical
execution plans. The GET counts for each configuration and pass repeated
across all rounds.

**Memory remains a tradeoff.** Over all 150 attempts the median peak of
both processes rose 17.3% on the first pass and 14.3% on repeat. Each
of the three pairs had a higher combined first-pass peak with the new
defaults. The corresponding reader peaks rose by 5.4 MiB and 17.4 MiB
in the medians. RustFS remained alive between workers. It can retain
memory from earlier trials. Peak samples occurred during different queries
and do not isolate which allocations caused the change.

### Verification of additional answers

The measured reader kept the original limits on every attempt. All five
additional answers matched a separate execution of the same SPARQL on
the pinned snapshot using the stock planner on disk with all four
strategies off. The first stock check of `021-214` stopped at the local
verification budget. Only the offline check was rerun, with limits of
4,194,304 reads, 16 GiB of input, 64 GiB decoded and 600 seconds per
query. These are cumulative work limits. The [recorded checks](../../evidence/read-defaults/reference.json)
include the actual reads, bytes and answer fingerprints. The stock reader
needed 7,771,766,359 bytes for `021-214`. This cost is outside the RustFS
comparison.

If the timed workers finished and cleanup succeeded, append `--recheck`
to the same `bench-run ibf` command with the recorded JSONL and an unused
`--check-recovered` destination. This reads the saved trials, validates
their inputs and answer pins, then runs the stock reference locally.
It leaves the timed replay intact and performs no RustFS staging.

## Controls

Five alternating rounds per control used the same fixtures as the
[probe cost study](PROBE_COST.md). The times and sizes below are for
common successes. All control repeats had zero range GETs. The controls
ran during the LAN copy of the full dataset. Their timings can be affected
by that background transfer. The full run started after the copy, local
index build and controls finished.

| Control | Completed | GETs | MB | First (ms) | Repeat (ms) | First reader RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [DBpedia subset](../../evidence/read-defaults/subset.json) | 142/150 | 159 → 159 | 8.76 → 8.76 | 25,576.75 → 14,602.83 | 26,508.77 → 14,581.92 | 167.3 → 162.5 |
| [DKG aggregates](../../evidence/read-defaults/agg.json) | 12/12 | 50 → 54 | 0.43 → 0.46 | 267.91 → 42.66 | 241.42 → 20.39 | 19.1 → 13.7 |
| [DKG subject lookups](../../evidence/read-defaults/dkg.json) | 16/16 | 68 → 68 | 1.04 → 1.04 | 139.30 → 139.07 | 106.27 → 107.97 | 59.5 → 58.6 |
| [LUBM 10](../../evidence/read-defaults/lubm.json) | 14/14 | 365 → 365 | 5.17 → 5.17 | 921.35 → 906.62 | 733.32 → 737.89 | 92.2 → 92.9 |

* The 151-section DBpedia subset used 3,870,433 → 611,301 pattern calls
  on the first pass. Two outliers account for most of the savings. For
  example, `013-4` went from 911,269 calls to 951. Eight unsupported
  `xsd:date` queries failed on both arms.
* In the ordered DKG aggregate suite, the earlier reader filled the
  cache during `ASK` and `COUNT`. The default saved 50 GETs on these
  patterns by using section metadata. Grouping and extrema then needed
  54 GETs across both graphs, including reads of different index orders.
  Total transfer increased 428,646 → 457,006 bytes. Reader CPU time
  decreased 249.3 → 26.6 ms. The first pass still finished faster in
  this local RustFS setup. High network RTT could change the tradeoff.
* The DKG subject lookups and LUBM 10 did not exercise the new physical
  join decision. Their GETs, transferred bytes and pattern calls stayed
  the same. All 14 LUBM answers agreed with the SQLite reference.

## Measurement protocol

Both arms use the same release binary. The baseline sets the four
switches to false and leaves automatic IBF enabled. The default worker
runs the real `Reader::open` configuration with no optimization overrides.
This compares configurations while holding the RDF layout fixed. The
[earlier five-arm experiment](P0.md) also changed the IBF layout in two
arms, so its baseline is a different comparison.

The runner stages each dataset once in an isolated, loopback-only
RustFS 1.1.0 instance on an Apple M3 Mac with 16 GiB of RAM. It verifies
the uploaded objects and checks that cleanup leaves zero objects.
Both workers read the same immutable catalog with a 100,000-row IBF
partition target. The default for building an index remains 400,000.
Each trial starts a new reader process with a 64 MiB cache, runs the
query files in lexical order, then repeats that order with the same
reader. Worker order alternates. OS and RustFS caches may remain warm.
The first pass includes cross-query cache reuse. The one catalog GET per
reader, staging, answer fingerprinting and cleanup are outside the query
totals. Time includes SPARQL parsing, planning, evaluation and collecting
answers through the native Rust API. There is no client HTTP connection
to s3graph in this benchmark.

The per-query limits are 32,768 reads, 128 MiB transferred, 512 MiB
decoded and a 180-second guard checked on reads. The runner compares
SELECT multisets, including duplicates, and ASK values. A failed query
cannot supply an answer pin. The summary requires complete rounds,
matching fingerprints and a cleanup receipt. A separate local stock
planner checks newly completed answers with higher limits after timing.
This is a SPARQL execution benchmark. There is no natural-language or
vector ranking step.

## Reproduction

Use the [input preparation instructions](P0.md#reproduce) with a trusted
immutable snapshot, local RustFS binary and pinned query directory.
The JSONL header records the catalog, query and RustFS fingerprints.
The original graph data is kept outside the repository.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked --bin s3graph
cargo build --release --locked --manifest-path benches/native/Cargo.toml \
  --bin bench-run --example p0_summary
out=$(mktemp -d "$PWD/work/read-defaults.XXXXXXXX")
(cd "$QALD" && shasum -a 256 -c "$OLDPWD/benches/native/qald9-sparql.sha256")
target/release/s3graph reindex-ibf "$SNAPSHOT" "$out/fine" --rows-per-partition 100000
target/release/bench-run ibf "$out/fine" "$QALD" "$out/full.jsonl" \
  --compare-defaults --union --record-errors --rounds 3 --rustfs "$RUSTFS_BIN" \
  --check-recovered "$out/reference.json" --progress
target/release/examples/p0_summary "$out/full.jsonl" >"$out/full.json"
```

For each control, reindex the corresponding input with the same target,
use five rounds and omit `--union` and `--check-recovered`. Use
`--record-errors` only on QALD and `--oracle "$LUBM_ANSWERS"` on LUBM.
Use the [aggregate queries](queries/aggregates/) and the
[IBF control fixtures](IBF.md). To check the archived results without
restaging data, run the summary on any of the `.jsonl.gz` files.
