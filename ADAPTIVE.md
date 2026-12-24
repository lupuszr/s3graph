# Choosing a join at execution time

This study used Adaptive as its default. Current standard builds try
[Hypergraph](HYPERGRAPH.md) first. Use `--planner adaptive` to select
the batch planner described here.

On one LUBM university the default reader took **95.47 ms** for the
second pass through all 14 queries. That is 7.34 times as fast as the
lateral control and 1.85 times as fast as the static hash control.
The comparison includes changes to both operator selection and execution.
The separate operator experiment below isolates selection.

See [the ten-university run](LUBM10.md) for the larger workload, where
the default planner loses to both external engines and static hash.

## Full local comparison

Five trials rotated engine order and the starting query. Each shared
session opened one store and ran the 14 queries twice. Times are medians
of whole passes in milliseconds, excluding open. Peak RSS is the highest
session reading across five trials. Each worker had a 256 MiB RSS limit.
The first pass starts with a new reader. The OS file cache was not cleared.

| Configuration | Open | First | Second | Second min–max | Peak MiB | Pattern calls on pass 2 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| s3graph adaptive | 0.222 | 101.61 | 95.47 | 94.92–96.44 | 23.66 | 265 |
| s3graph lateral | 0.218 | 703.47 | 700.92 | 697.06–702.67 | 17.31 | 49,410 |
| s3graph hash | 0.241 | 179.99 | 177.07 | 175.84–186.19 | 23.42 | 43 |
| Oxigraph | 2.455 | 184.72 | 176.24 | 175.59–179.92 | 29.17 | — |
| Blazegraph | 281.015 | 589.27 | 289.41 | 274.63–338.68 | 177.22 | — |

The shared second pass required zero further reads in all three s3graph
configurations. A call is one request to the in-process quad iterator.
The static hash plan made the fewest calls but scanned many unnecessary
rows on selective queries. On Q13 only one binding reached the join.

Each cell below is a median second-pass query time in ms. H is a hash
join, L is a bound lookup per input row. Plans list executed joins only.
On Q2 the result became empty before the last pattern. Q6 and Q14 have
one pattern each. Ties in displayed values can occur due to rounding.

| Query | Rows | Plan | Adaptive | Lateral | Hash | Oxigraph | Blazegraph | Calls lateral → adaptive |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Q1 | 4 | L | 0.061 | 0.158 | 1.467 | 0.052 | 14.282 | 5 → 5 |
| Q2 | 0 | HHHH | 11.199 | 94.041 | 12.633 | 18.781 | 16.550 | 7,497 → 5 |
| Q3 | 6 | L | 0.084 | 0.243 | 4.924 | 0.072 | 14.776 | 7 → 7 |
| Q4 | 34 | LLLL | 0.714 | 1.653 | 30.125 | 0.594 | 14.385 | 144 → 144 |
| Q5 | 719 | H | 6.750 | 18.209 | 7.400 | 3.111 | 6.657 | 720 → 2 |
| Q6 | 7,790 | — | 8.483 | 8.423 | 8.501 | 10.444 | 9.406 | 1 → 1 |
| Q7 | 67 | LLL | 0.504 | 1.872 | 19.426 | 0.453 | 14.914 | 76 → 76 |
| Q8 | 7,790 | HHHH | 32.299 | 257.561 | 38.976 | 73.071 | 90.384 | 16,375 → 5 |
| Q9 | 208 | HHHHH | 27.447 | 284.126 | 31.952 | 58.590 | 53.111 | 23,542 → 6 |
| Q10 | 4 | L | 0.080 | 0.176 | 5.995 | 0.069 | 14.086 | 5 → 5 |
| Q11 | 224 | H | 0.500 | 6.435 | 0.584 | 1.050 | 2.324 | 240 → 2 |
| Q12 | 15 | HHH | 0.892 | 19.425 | 1.016 | 2.072 | 16.628 | 795 → 4 |
| Q13 | 1 | L | 0.023 | 0.096 | 6.457 | 0.032 | 16.443 | 2 → 2 |
| Q14 | 5,916 | — | 6.568 | 6.648 | 6.653 | 7.842 | 8.741 | 1 → 1 |

s3graph beat Oxigraph on 8 of 14 queries and Blazegraph on 13 of 14.
Oxigraph won Q1, Q3, Q4, Q5, Q7 and Q10. Blazegraph also beat s3graph
on Q5. Large savings on Q8 and Q9 drive the sum. Every run used the
[original input and SPARQL hashes](evidence/lubm/input.json), one
default graph, and the same 173,606 ground triples after offline OWL RL
materialization. The [environment and timer boundaries](LUBM.md#inputs-and-limits)
are unchanged. This measures local disk on a single Apple M3 with a
working set that fits in memory. Larger graphs and S3 need separate tests.

Across **375 workers and 1,400 measured query executions**, all five
configurations matched the independent [SQLite reference](evidence/lubm/answers.json).
The check covers variable order, row count and SHA-256 of sorted RDF
bindings with duplicates retained. Results include isolated two-query
pairs and shared sessions. Each query had the same adaptive decisions
in all 20 measured runs.

[Complete timings and I/O](evidence/lubm/adaptive/runs.jsonl) ·
[Aggregates and decisions](evidence/lubm/adaptive/summary.json) ·
[Reproduce](benches/lubm/README.md)

## Did the planner pick a good operator?

The two static controls run through spareval. To isolate the choice
itself, a separate release test forced every H/L combination **inside
the same s3graph executor**, keeping the join order fixed. One query
per reader, one warm-up per option, five shuffled trials, zero additional
reads after warm-up. Each query also ran with selection enabled.
There were 29 reached join steps, 108 combinations across 12 queries,
610 measured executions and 122 warm-ups, all verified. Peak RSS for
the enumeration process was 39.48 MiB.

The selected combination had the lowest forced median for all 12.
Q8 was effectively tied. Its two fastest medians differ by 0.032 ms,
and the trial ranges overlap. The query suite helped motivate the model.
This is an in-sample check of hash versus lateral joins for one order,
with no search over pattern order, merge joins or other algorithms.

| Query | Choices | Selected | Forced median ms | Runner-up | Median ms |
| --- | ---: | --- | ---: | --- | ---: |
| Q1 | 2 | L | 0.066 | H | 1.649 |
| Q2 | 16 | HHHH | 11.276 | HHLH | 28.071 |
| Q3 | 2 | L | 0.075 | H | 4.552 |
| Q4 | 16 | LLLL | 0.721 | HLLL | 0.861 |
| Q5 | 2 | H | 6.664 | L | 17.501 |
| Q7 | 8 | LLL | 0.476 | HLL | 1.570 |
| Q8 | 16 | HHHH | 32.738 | HLHH | 32.770 |
| Q9 | 32 | HHHHH | 27.666 | HHHHL | 31.366 |
| Q10 | 2 | L | 0.050 | H | 5.499 |
| Q11 | 2 | H | 0.490 | L | 5.928 |
| Q12 | 8 | HHH | 0.908 | HLH | 1.184 |
| Q13 | 2 | L | 0.019 | H | 5.954 |

[Forced and automatic runs](evidence/lubm/adaptive/choices.jsonl) ·
[All plan medians](evidence/lubm/adaptive/choices-summary.json)

## Optional scans of bound graphs

Consider a query that looks up a graph name in a directory and counts its
triples, including directories that point to missing or empty graphs.

```sparql
SELECT ?entry (COUNT(?p) AS ?n) WHERE {
  GRAPH <urn:directory> { ?entry <urn:pointsTo> ?graph }
  OPTIONAL { GRAPH ?graph { ?s ?p ?o } }
} GROUP BY ?entry
```

A hash left join can read all named graphs to build the right side before
matching the directory entries. The default [planner](src/query/graph_join.rs)
instead passes the graph binding to each lookup through
`LATERAL { OPTIONAL { GRAPH ?graph { ?s ?p ?o } } }`. Keeping the OPTIONAL
inside preserves the incoming row on a miss. The existing graph index
selects segments. The reader still applies deletion masks and deduplicates
overlapping segments. Repeated input rows keep their multiplicity.

This is a static rule for the general evaluator, including nested groups
and CONSTRUCT. It requires the default `lateral` feature, adaptive joins,
an active graph directory and at least two named graphs. The planner
looks for a mandatory binding from a fixed-predicate pattern or an IRI
column in VALUES. A UNION must provide the binding on both branches.
The right side must be one unrestricted triple with three distinct, fresh
variables in the bound graph. Conditional left joins, explicit datasets,
SERVICE bodies and more complex right sides keep their existing plans.
The `graph_lateral_joins` metric counts rewrites per reader, independently
of the per-batch `joins` decisions. Repeated references to a large graph
can repeat work. The rule does not estimate how often a name will recur.

### Local MinIO check

The [original CONSTRUCT](evidence/graph-optional/original.rq) checks the
triple counts of 63 local testnet assets across four context graphs.
All 15 CLI runs returned the same 27 sorted RDF triples on snapshot 672.
The release binaries used the same working tree immediately before and
after this rule. The manual control used the earlier binary and wrapped
the inner OPTIONAL in LATERAL. The automatic plan used the original text.

| CLI plan | Wall ms | Peak RSS MiB | GETs | RDF bytes fetched | Quads emitted by reader | Duplicate checks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Previous | 4,662.2 | 623.6 | 1,993 | 32,494,003 | 211,147 | 2,970,520 |
| Manual LATERAL | 97.6 | 20.1 | 168 | 169,948 | 1,856 | 339 |
| Automatic | 112.0 | 20.5 | 168 | 169,948 | 1,856 | 339 |

[CLI runs](evidence/graph-optional/results.jsonl) are in execution order.
Each row above reports medians across five fresh processes, rotating
the plans. Wall time includes startup, open, query, output and exit.
Peak RSS uses macOS wait4 for the CLI process and excludes MinIO and the
node. An [independent run](evidence/graph-optional/system-memory.json)
used `/usr/bin/time -l`. GETs include 25 metadata requests. Neither the
OS nor MinIO cache was flushed. Automatic timings ranged from 99 to
381 ms, so the manual and automatic times should be treated as noisy.

In a separate [HTTP check](evidence/graph-optional/http-results.json),
two dedicated servers read the same live database, one per release binary.
All six requests reported snapshot 793 and the same sorted response hash
as the CLI. The median time through the last response byte went from
6,083 to 155 ms over three requests per server. HTTP uses a shared
metadata cache and opens a new reader for each request.

To repeat on a retained copy of the dataset, run the following with a
local MinIO configuration and a version available under that prefix.
The testnet snapshot itself is not distributed here.

```sh
cargo build --release --locked
target/release/s3graph tx "$PREFIX" --bucket "$BUCKET" query \
  evidence/graph-optional/original.rq --version "$VERSION"
```

The [transaction regression](tests/transactions.rs) exercises a smaller
self-contained fixture with counts before and after a deletion. Run it
with `cargo test --locked --test transactions nested_construct`.

The [twelve-query follow-up](benches/fixtures/graph-optional/README.md)
excludes the motivating query. Five queries used the new rule. The median
time for one complete pass fell from 30.83 s to 5.06 s on the same retained
version 672. Both builds returned identical answers for every query.

## Strict successor joins

For an ordered set of events within each group, consider the condition
`a < b AND NOT EXISTS c WHERE a < c AND c < b`. Both endpoints and
the witness must range over the same relation. If two distinct values
are adjacent in that relation's sorted order, there is no witness.
Every nonadjacent pair has at least one witness. The result includes
**all** pairs from two adjacent groups of equal values. A row-by-row
`LEAD` or a single arbitrary nearest neighbor would lose ties.

The [successor rule](src/query/successor.rs) recognizes this condition
on `spargebra` operators. The logical match reads no data. It checks the
two copies of a fixed-predicate star against the witness up to variable
renaming, including constants, shared variables and the graph scope.
Other triples may reference partition keys but cannot reference the
endpoints or witness variables. Variable graph names and all other shared bindings
are partition keys. There are no application IRIs or query text checks.

For a match, the executor reads one copy through the pinned reader,
partitions and sorts the input, then joins two linear-size `VALUES`
relations on a private rank. Each distinct value gets a rank. One side
refers to the next rank, and the other to the current rank. The rank is
projected out before the outer query runs. The evaluator handles the
cross product of tied endpoints, projection, ordering, aggregation and
CONSTRUCT. Sorted values determine adjacency. Output terms retain their
original lexical forms. The sort takes O(n log n) work and the tables
take O(n) space for a fixed pattern. Output can still be quadratic.

The adaptive fallback enables this rule for top-level SELECT and
CONSTRUCT under projection, ordering, grouping or distinctness operators.
It leaves explicit datasets, slices, other scopes and unrecognized filters
to the normal evaluator. Each partition must contain only integers,
decimals, simple strings or dateTimes of one kind, with consistent time
zone presence. Blank nodes, unsupported terms, incomparable values or
exhaustion of the 32 MiB logical join budget abandon the staged plan
before any output. The normal plan may then read the input again.
This budget covers staging only. RSS and result size can be larger.
The rule currently uses structural eligibility and these runtime guards.
It does not yet compare estimated costs of both plans.
`successor_joins` counts applied plans and `successor_fallbacks` counts
abandoned ones. Disabling `adaptive_joins` bypasses the rule.

Run `cargo test --locked --test successor` for the differential tests.
See [the paired MinIO runs](benches/fixtures/graph-optional/README.md#strict-successor-follow-up)
for timings, control queries and answer checks.

## How the planner decides

* The adaptive BGP executor accepts connected SELECT basic graph patterns
  with 2–32 fixed-predicate triples, in the default graph, explicit
  union view or one fixed named graph. It preserves the left-deep
  pattern order chosen by sparopt. Other algebra, including OPTIONAL,
  FILTER, DISTINCT, variable graphs, repeated variables within a triple,
  and queries without catalog statistics, uses the general evaluator
  with the separate graph and successor rules above where applicable.
* The [writer](src/cardinality.rs) collects per-section counts and POS
  bytes while encoding. On this dataset 32 predicates grew the compressed
  catalog from 440 to 1,156 bytes. A byte comparison confirmed the
  1,635,528-byte data object was unchanged. See the [wire format](FORMAT.md#join-statistics)
  and [snapshot sizes](evidence/lubm/adaptive/sizes.json).
* Each join sees an actual batch of N left bindings. For each candidate
  section the estimated number of matches is the predicate count if
  unconstrained, divided by the appropriate distinct count for one
  bound endpoint (rounded up), or one with both endpoints bound.
  Lateral cost sums N × (16 + estimated matches per bound probe).
  Hash cost starts at 0.25 × N and adds 16 plus estimated rows for each
  right scan with only the query constants bound. The units are relative
  work estimates. A cheaper hash wins if memory permits. If postings
  exclude all sections, a single empty scan can replace repeated misses.
  For Q9 the first step sees 7,790 students and a 3,101-row advisor scan.
  For Q13 one candidate makes a single targeted probe attractive.
* Remote estimates include a heuristic cost of 1,000 units per range
  plus one unit per 100 stored bytes, using POS density, 2,730 rows
  per leaf and the configured range size. Fully cached small sections
  skip this surcharge. The estimator does not model individual resident
  leaves of a large section or actual network latency. Planning issues
  no GETs. No S3 performance claim follows from this benchmark.
* The [executor](src/adaptive.rs) divides 32 MiB of logical charges among
  join stages. Each row costs 192 bytes plus its term vector capacity
  in bytes and RDF payload lengths. It hashes borrowed keys on the left
  and streams matching right rows, preserving every duplicate through
  links into the input batch. Terms crossing sections use full RDF
  identity. Advancing to the next batch can rescan the right pattern.
  Oversized individual bindings use lateral lookup. The hash path also
  checks the 250,000-match cross-section deduplication budget. The batch
  budget excludes reader caches, scan state, pending bindings, result
  strings and allocator overhead. It is not an RSS limit.
* The first implementation processed a batch one predicate at a time
  while retaining only one subject per section. On Q4 that caused zero
  subject hits and 3.586 ms on the shared second pass. The current
  reader keeps up to 128 subject descriptors across all sections, checks
  the full subject after a fingerprint hit and borrows a verified page
  slice. Q4 now takes 0.714 ms. The isolated pair gets 102 and 143 hits
  on the two executions. All s3graph controls in the final run share
  the improved cache. [Earlier measurements](evidence/lubm/adaptive/before-cache.json).
