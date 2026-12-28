# Pricing RDF verification after IBF routing

[Backlog](../../task.md) · [Previous planner](IO_JOINS.md) · [Raw RustFS evidence](../../evidence/probe-cost/)

The previous planner charged a dependent lookup for fetching the
interleaved Bloom filter (IBF). It missed the cost of verifying surviving
keys in the dictionary and SPO index. The updated planner prices that
work and revisits the choice once the first index directory reveals
the actual width of the alternative prefix scan.

This is part of `io-joins`, now [enabled by default](READ_DEFAULTS.md). Both readers in
this comparison used the same P0 features and physical join planner.
There is no new production flag, storage layout or cache requirement.

```sh
s3graph query ./fine ./question.rq --union --optimize partitions,aggregates,io-joins
```

## Full English DBpedia on RustFS

The same 125 of 150 QALD-9 queries completed in both versions. All
successful answers matched, including SELECT multiplicities and ASK
values. The same 17 queries exhausted their I/O budget and eight used an
unsupported `xsd:date` function. These are direct SPARQL queries over a
union graph. The run does not use embeddings or natural-language ranking.

The first pass saved **633 GETs across all attempts (0.32%)**. Eight
queries changed from probes to an exact prefix semijoin. On those eight,
GETs fell from 2,911 to 2,163 (25.7%) and transfer fell from 48.71 to
33.48 MB (31.3%). Across the suite, 12 queries used fewer GETs, 11 used
more and 127 stayed level. The reader keeps its 64 MiB cache across
queries, so even an unchanged plan can encounter a different set of
cached pages.

All arrows run from the previous I/O planner to the updated planner.
The tables use medians of pass totals over three alternating rounds.

| Scope | Queries | First GETs | First transfer (MB) | First time (s) | Repeat time (s) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Completed in both | 125 | 87,096 → 86,426 | 1,122.07 → 1,106.87 | 42.664 → 41.514 | 41.785 → 39.402 |
| All attempts | 150 | 194,945 → 194,312 | 3,403.53 → 3,388.31 | 98.817 → 97.556 | 98.110 → 91.862 |
| Priced by the planner | 31 | 62,781 → 62,061 | 752.60 → 735.49 | 28.047 → 28.419 | 28.274 → 26.632 |
| Changed to prefix | 8 | 2,911 → 2,163 | 48.71 → 33.48 | 1.777 → 1.197 | 1.699 → 1.195 |
| Reverted after width check | 2 | 1,221 → 1,224 | 18.20 → 18.21 | 0.675 → 0.623 | 0.670 → 0.655 |
| Previous GET regressions | 14 | 36,955 → 36,707 | 794.58 → 787.65 | 18.617 → 19.200 | 18.405 → 17.563 |

Subsets overlap. The last row follows the 14 first-pass increases relative to P0, including five failed attempts. Timings for failed attempts are time to error. The first and repeat operator groups use the same query IDs.

| All attempts | First | Repeat |
| --- | ---: | ---: |
| Range GETs | 194,945 → 194,312 | 194,818 → 194,169 |
| Transfer (MB) | 3,403.53 → 3,388.31 | 3,400.62 → 3,384.98 |
| IBF GETs | 42,417 → 42,122 | 42,417 → 42,121 |
| Decoded (MB) | 1,601.09 → 1,594.33 | 1,598.57 → 1,591.45 |
| Pattern calls | 72,010 → 71,732 | 72,010 → 71,732 |
| Reader CPU (s) | 31.54 → 30.51 | 31.10 → 29.93 |
| RustFS CPU (s) | 69.25 → 68.59 | 69.93 → 65.95 |
| Reader RSS (MiB) | 187.98 → 189.16 | 187.75 → 204.06 |
| RustFS RSS (MiB) | 170.50 → 167.33 | 152.17 → 172.78 |
| Simultaneous RSS (MiB) | 344.61 → 346.97 | 345.17 → 371.59 |
| P95 (ms) | 3,550.6 → 3,437.9 | 3,484.5 → 3,405.3 |

### How much of the timing change is repeatable?

For the eight changed plans, all three paired first passes were faster.
Totals ranged from 1.728 to 1.791 s before and 1.127 to 1.378 s after.
Seven used fewer GETs and one used two more. The [full summary](../../evidence/probe-cost/full.json)
covers all attempts, including work before reaching a limit.

For all 150, the first-pass ranges overlap (92.46–101.84 s before,
90.33–102.18 s after). The updated reader was slower in the third pair.
The median improved 1.3% on first pass and 6.4% on repeat, while the
14 previous regressions took 3.1% longer on first pass. Even the 88
completed first-pass controls with unchanged I/O and no pricing decision
moved from 11.05 to 10.48 s. These timings cannot establish a consistent
suite-wide speedup. The physical request counts were reproducible in
all three rounds.

Repeat reader peak RSS rose by 16.31 MiB in the median. The old peaks
were 185.6, 187.8 and 198.9 MiB. The new ones were 204.1, 217.8 and
179.1 MiB. Peak samples came from different queries across the trials.
These process samples do not identify which allocations caused the
difference. Both readers used the same cache limit.

## Where the decision changed

For `069-83` the second pattern has 78 possible subjects. The earlier
model charged 78 routing reads. The new estimate adds 276 RDF reads
and compares that sum with 100 estimated reads for the fixed prefix.
These are operator estimates. The measured whole query went from 80
IBF requests and 494 other GETs to 2 and 421 respectively. The same
22 rows survived. The original P0 control used 480 GETs.

The last column shows per-query medians. The table includes the eight
changed operators and the two that switched back to probes after the
directory check.

| Query | First GETs | First transfer (MB) | First time (ms) | Repeat time (ms) |
| --- | ---: | ---: | ---: | ---: |
| `003-84` | 158 → 104 | 2.77 → 1.43 | 76.52 → 49.06 | 77.88 → 47.22 |
| `004-81` | 108 → 110 | 2.28 → 2.32 | 96.03 → 96.80 | 93.95 → 95.49 |
| `011-44` | 404 → 293 | 7.28 → 5.77 | 196.26 → 179.68 | 228.02 → 150.03 |
| `069-83` | 574 → 423 | 8.60 → 4.49 | 379.90 → 219.38 | 374.57 → 221.05 |
| `079-154` | 653 → 526 | 8.44 → 6.45 | 341.00 → 257.86 | 335.57 → 280.73 |
| `090-163` | 519 → 521 | 9.99 → 10.00 | 286.46 → 272.10 | 280.71 → 275.37 |
| `091-211` | 702 → 703 | 8.21 → 8.22 | 388.75 → 350.89 | 389.13 → 379.56 |
| `101-27` | 366 → 267 | 8.16 → 6.01 | 206.22 → 135.99 | 196.25 → 143.00 |
| `123-110` | 358 → 200 | 5.15 → 2.45 | 210.28 → 98.08 | 192.61 → 102.12 |
| `149-179` | 290 → 240 | 6.02 → 4.56 | 202.80 → 145.88 | 197.22 → 144.65 |

During development, a separate 2,080-section prefix of the input exposed
an overestimate of the benefit of scanning broad prefixes. The first
candidate directory spanned 40 leaves for `090-163` and 17 for `091-211`.
This motivated the width check. On the full snapshot the two checks cost
three additional GETs in total. The subset was used for development and
is excluded from the full-index medians.

## The 14 regressions from the previous replay

This cohort was fixed using the first pass in the [earlier comparison](../../evidence/io-joins/).
Against P0, the excess fell from 354 GETs to 106, removing 248 (70.1%).
Five cases reached or beat P0, eight stayed at the previous I/O planner's
GET count and one increased further. Five of these 14 queries still
exhausted the budget. The counts for those rows include partial work.

| Query | P0 GETs | Previous I/O GETs | Updated GETs | Change vs previous | Completed |
| --- | ---: | ---: | ---: | ---: | ---: |
| `069-83` | 480 | 574 | 423 | -151 | Yes |
| `013-4` | 6,898 | 6,961 | 6,961 | 0 | No |
| `146-87` | 4,475 | 4,525 | 4,525 | 0 | No |
| `140-115` | 1,238 | 1,284 | 1,284 | 0 | Yes |
| `138-95` | 7,371 | 7,404 | 7,404 | 0 | No |
| `003-84` | 135 | 158 | 104 | -54 | Yes |
| `056-59` | 691 | 711 | 711 | 0 | Yes |
| `070-71` | 724 | 734 | 724 | -10 | Yes |
| `149-179` | 282 | 290 | 240 | -50 | Yes |
| `038-150` | 185 | 188 | 188 | 0 | Yes |
| `010-49` | 5,370 | 5,371 | 5,370 | -1 | No |
| `036-157` | 102 | 103 | 103 | 0 | Yes |
| `087-80` | 5,991 | 5,992 | 6,010 | +18 | No |
| `148-43` | 2,659 | 2,660 | 2,660 | 0 | Yes |

## Controls

Each control used five alternating rounds. None changed its chosen operator,
response, GET count or transferred byte count. The DKG and LUBM controls
do not enter this rule. The small DBpedia control exercised it, but its
working set fits in the cache. Repeats on these controls needed no new GETs.

| Control | Completed | First GETs | Repeat GETs | First time (ms) | Repeat time (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| DBpedia subset | 142/150 | 159 → 159 | 0 → 0 | 11,002.98 → 11,389.58 | 10,866.42 → 11,103.97 |
| DKG aggregates | 12/12 | 54 → 54 | 0 → 0 | 39.85 → 39.93 | 20.05 → 20.36 |
| DKG subject lookups | 16/16 | 68 → 68 | 0 → 0 | 135.88 → 144.06 | 105.50 → 113.12 |
| LUBM 10 | 14/14 | 365 → 365 | 0 → 0 | 883.42 → 887.75 | 715.10 → 721.12 |

The DBpedia subset and DKG subject lookup first-pass medians rose
3.5% and 6.0% respectively. This gives a sense of timing variability on
runs with unchanged request counts. All 14 LUBM answers also matched
the independent SQLite reference.

## Measurement boundaries

The runs used an Apple M3 Mac with 16 GiB RAM and isolated loopback
RustFS 1.1.0 over HTTPS. The release builds used the same isolated
`1ab6b82` source plus P0 and the previous physical join changes, excluding
unrelated local experiments. The updated build added the estimator,
width check and diagnostics. The runner pinned both executable hashes.
The full snapshot held 2,542,400,441 physical rows, 3,080 sections and
3,082 staged objects totaling 49,641,040,480 bytes. The external IBF
target was 100,000 rows per partition. The staging and cleanup receipts
are the first and last lines of [the raw recording](../../evidence/probe-cost/full.jsonl.gz).

A fresh reader ran the sorted query set twice per trial. Both arms
shared one server and the OS could cache files. The first pass measures a
new reader, with no attempt to flush the server or OS caches. Opening the
catalog costs one extra GET per reader, outside query timing. Staging,
cleanup and answer fingerprinting are outside the timer too. Limits per
query were 32,768 reads, 128 MiB transferred, 512 MiB decoded and 180 s.
RSS is the median peak sampled within a pass. Simultaneous RSS uses the
sum at each sample time. CPU is process CPU time. Neither captures
system-wide filesystem cache use.

For the full run the previous executable reproduced every archived
per-query answer or error, GET count, transfer, decoded byte count, IBF
read count and pattern call count in both passes. The [case breakdown](../../evidence/probe-cost/breakdown.json)
contains both passes, including the original regression cohort and
changed individual queries. The reported speed is specific to this
machine and query order.

## How the estimate works

The right side must be a single triple pattern with a constant predicate,
a fixed endpoint, and one bound variable. The existing 8,192-row and
approximately 4 MiB lookahead still applies. The operator consumes the
complete left input before this decision. It records original positions
so duplicate bindings survive.

* Both paths start with the same authenticated routing of the fixed
  endpoint. Graph, predicate and lexical bounds restrict the sections.
  This read is already charged when the planner compares the remaining
  request and byte budgets.
* For the variable endpoint, count each cold IBF partition once. For a
  resident partition, intersect its bit mask with the eligible sections
  using borrowed bytes. An empty partition contributes no candidates.
  Planning leaves LRU order alone and does no speculative fetch.
* For an unseen mask, distribute one potential true hit uniformly among
  eligible sections for each key. A difference array and prefix sums
  compute the overlap without storing a key-by-section matrix. The prior
  adds an estimated 0.82% false-positive probability on the other lanes,
  from seven positions at ten bits per term. Rounded filter sizes, absent
  keys, correlations and repeated entities can change actual fanout.
* A routed candidate may need a dictionary root and a dictionary block
  even when the RDF term is absent. A likely match also pays for a bound
  SPO descent. Fixed lookups respect subject-first evaluation and catalog
  predicate IDs. The model discounts cached roots, known dictionary blocks,
  index roots and whole small sections. A cold small section counts as a
  single prefetch on the point path. Other shared pages use the occupancy
  estimate `N * (1 - (1 - 1/N)^k)` for `k` lookups into `N` pages.
* The alternative uses an anchored POS or SPO prefix per surviving
  section, then verifies witnesses against the sorted keys. Its initial
  estimate covers fixed lookups and one index descent.
* If the prefix wins, the first available authenticated directory gives a
  width sample **before any leaf is consumed or any row is emitted**.
  Exclude both boundary leaves. Estimate one extra random dictionary page
  per full interior leaf per remaining cold section, capped by the number
  of possible keys and dictionary blocks in that section's sample.
  Recompare the costs against the live budget, subtracting prefix work
  already paid for. A probe reversal reuses the bounded left input.
  Reading that directory still costs I/O. One sample can misrepresent
  skew, and neither plan predicts every eviction, merge or routing bypass.

The existing comparator first prefers a plan that fits the remaining
limits. Otherwise it uses transfer bytes plus the estimated request cost
(250,000 equivalent bytes on a remote store, 12,000 locally). Exact RDF
verification, deletion masks, actual read accounting and query limits
remain in force regardless of price. No persistent bytes were added.

The optional diagnostics `io_estimated_routing_reads`, `io_estimated_rdf_reads`
and `io_estimated_prefix_reads` sum predicted reads across operators.
`io_rdf_switches` counts choices that change when the estimated RDF
cost is added to the routing price at that decision.
`io_wide_switches` counts reversals after sampling the prefix width. The physical
comparison uses the measured `gets` field from each worker.

## Reproduction

Use the pinned [inputs](P0.md#reproduce) and the same RustFS binary for
both arms. Build the [previous reader](IO_JOINS.md) in a disposable
copy of the source tree. The [reverse patch for current sources](../../evidence/read-defaults/pre-probe-cost.patch.gz)
restores the previous reader and runner, including their original defaults.
The [original patch](../../evidence/probe-cost/previous.patch.gz) targets
the tree before the default change. The updated
estimator module is then unreferenced. Use only a trusted local runner.

```sh
# Run in the disposable source copy, leaving the updated tree untouched.
gzip -dc evidence/read-defaults/pre-probe-cost.patch.gz | git apply -
CARGO_TARGET_DIR="$PWD/target" cargo build --release --locked \
  --manifest-path benches/native/Cargo.toml --bin bench-run
export PREVIOUS="$PWD/target/release/bench-run"
```

Run the comparison in the updated source tree.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked --bin s3graph
cargo build --release --locked --manifest-path benches/native/Cargo.toml \
  --bin bench-run --example p0_summary
out=$(mktemp -d "$PWD/work/probe-cost.XXXXXXXX")
(cd "$QALD" && shasum -a 256 -c "$OLDPWD/benches/native/qald9-sparql.sha256")
target/release/s3graph reindex-ibf "$SNAPSHOT" "$out/fine" --rows-per-partition 100000
target/release/bench-run ibf "$out/fine" "$QALD" "$out/full.jsonl" \
  --compare-io --baseline-runner="$PREVIOUS" --union --record-errors \
  --rounds 3 --check-recovered "$out/reference.json" --rustfs "$RUSTFS_BIN" --progress
target/release/examples/p0_summary "$out/full.jsonl" >"$out/full.json"
```

With `--baseline-runner=PATH` the parent launches the `io` worker of the
previous binary as `base` and its own `io` worker as `io`. The header records
both SHA-256 hashes. Without that option, `--compare-io` retains the P0
control. The parent checks all successful SELECT multisets and ASK answers.
These checks establish answer parity on this snapshot. They do not measure QA accuracy.
