# Named graph query suite

These twelve queries exercise the default planner on the same local MinIO
database as the [single-query experiment](../../../ADAPTIVE.md#local-minio-check).
The original audit is excluded. Queries 01–06 return graphs, 07–11 return
ordered bindings, and 12 returns a boolean. Each file is a standalone read.
Copy its contents into the SPARQL editor or pass the file to the CLI.

## Running the suite

The measurements used retained testnet version 672. To use another database,
set the version and prefix accordingly. Query 09 names a particular ontology
version and a deliberately absent graph. Results will depend on the snapshot.

```sh
cargo build --locked --release
for query in benches/fixtures/graph-optional/[0-9]*.rq; do
  target/release/s3graph tx "$PREFIX" --bucket "$BUCKET" query "$query" --version "$VERSION"
done
```

For disk, replace `"$PREFIX" --bucket "$BUCKET"` with the local database path.
The database itself is not included. The inputs are purpose-built for this
dataset, so these timings should not be extrapolated to arbitrary SPARQL.

## Bound-graph OPTIONAL results

This first experiment predates the [strict successor rule](#strict-successor-follow-up).

The median of the five complete passes fell from **30.83 s to 5.06 s**. Each pass sums the 12 process times for one build in that round. Requests per pass fell from 10,756 to 1,407 GETs. The largest per-process RSS observed across the 60 runs of each build was 607.2 MiB before and 19.6 MiB after.

Medians below use five trials per query and build. The last column counts planner rewrites in the new build. Each answer is a triple count, row count or boolean.

| Query | Answer | Before ms | After ms | GETs before → after | Rewrites |
| --- | ---: | ---: | ---: | ---: | ---: |
| [01 · Latest confirmed publication and its data](01-latest.rq) | 380 | 5,353.6 | 118.3 | 2,009 → 134 | 1 |
| [02 · Ontology property map](02-schema.rq) | 155 | 32.1 | 38.0 | 17 → 17 | 0 |
| [03 · Inventory over two UNION branches](03-inventory.rq) | 52 | 5,748.5 | 101.7 | 2,009 → 143 | 1 |
| [04 · Public policy and curator links](04-policy.rq) | 25 | 62.5 | 63.5 | 130 → 130 | 0 |
| [05 · Next confirmed publication](05-timeline.rq) | 189 | 4,232.3 | 4,097.3 | 130 → 130 | 0 |
| [06 · New ontology statements](06-schema-delta.rq) | 35 | 5,708.4 | 38.1 | 1,948 → 31 | 1 |
| [07 · Largest note batches](07-note-stats.rq) | 15 | 81.3 | 74.0 | 159 → 159 | 0 |
| [08 · Repeated references to one metadata graph](08-fanout.rq) | 4 | 5,296.3 | 157.7 | 2,009 → 130 | 1 |
| [09 · Unbound, repeated and missing graph names](09-undef.rq) | 5 | 29.3 | 25.7 | 16 → 16 | 0 |
| [10 · Shared subject across patterns](10-shared-subject.rq) | 874 | 87.5 | 79.0 | 130 → 130 | 0 |
| [11 · Predicate usage by graph](11-predicate-profile.rq) | 13 | 5,138.3 | 93.9 | 2,009 → 197 | 1 |
| [12 · Missing note in a confirmed BB asset](12-missing.rq) | false | 108.7 | 120.4 | 190 → 190 | 0 |

The rule fired on five queries. All five ran faster in every pair. On the other seven, GETs and pattern calls stayed the same. Queries 02, 04 and 12 had higher median times with overlapping ranges. Five repeats on a shared local service cannot establish a latency regression for those controls.

Query 05 accounted for a median 81.7% of the new pass time. Its correlated FILTER NOT EXISTS performed 9,654 internal pattern calls. An [alternative using MIN](alternatives/05-next-time.rq) finds the earliest later timestamp per publication and joins back to recover ties. It returned the same 189 triples in 832 ms on the new build (5,931 calls, 130 GETs). This is a manual query change. The [ten extra trials](../../../evidence/graph-optional/suite/alternative.jsonl) are excluded from the totals.

## Measurement and verification

The same query files ran against the two default release
binaries. Each round randomized query order and alternated the first binary
for each pair. Each measurement used a fresh CLI process with a new reader.
Wall time covers launch through exit with stdout and stderr redirected to
temporary files. macOS wait4 reports each process's peak RSS, excluding the
node and MinIO. Both services stayed live. No OS or storage caches were flushed.
GET counts include metadata. The raw files preserve execution order.

All 120 primary executions compare the complete answer with both builds.
CONSTRUCT uses sorted N-Triples lines and rejects duplicate output triples.
SELECT compares the ordered variable list and every row, including duplicates
and unbound values. ASK compares the boolean. No output uses blank node labels.
Answer hashes cover compact UTF-8 JSON with sorted keys after graph sorting.

As a second check, PyOxigraph 0.5.5 evaluated the queries against an export
of 2,558 quads from the 72 public metadata and assertion graphs in scope.
This verifies query evaluation on the extracted input. It does not independently
verify extraction or compare engine speed. The measured s3graph runs used
the full database, with the original FROM NAMED clauses only in query 09.

Eleven queries match PyOxigraph exactly. For 05, three timestamp literals
lose a trailing fractional zero when loaded into the Oxigraph store.
The instants and all publication links agree. A separate check grouped
confirmed publications by metadata graph and context, sorted distinct
timestamps, then linked publications at consecutive times, preserving ties.
It reproduced all 189 triples from both s3graph builds with the input
lexical forms, and the Oxigraph answer using the store's lexical forms.
The raw field `matches_oxigraph_exactly` records the difference.

[Primary runs](../../../evidence/graph-optional/suite/runs.jsonl) ·
[Summary and input hashes](../../../evidence/graph-optional/suite/summary.json)

## Strict successor follow-up

The [new rule](../../../ADAPTIVE.md#strict-successor-joins) found one
eligible query in this suite. Both release builds already included the
bound-graph OPTIONAL rule. We reran the same twelve unmodified queries
on local MinIO at retained version 672, with the same process boundaries,
alternating binary order, five randomized passes and answer checks as above.
The reference binary matches the earlier experiment's optimized binary by
SHA-256. The separate MIN query is excluded from the pass totals.

| Measurement | Prior planner | With successor |
| --- | ---: | ---: |
| Median of the 12-query pass times | 5,019.8 ms | 939.4 ms |
| Total GETs per pass | 1,407 | 1,376 |
| Maximum process RSS across all 60 executions | 19.17 MiB | 19.20 MiB |
| 05 median | 4,112.8 ms | 76.5 ms |
| 05 range | 4,052–4,193 ms | 73–79 ms |
| 05 median process peak RSS | 16.67 MiB | 15.47 MiB |
| 05 GETs including metadata | 130 | 99 |
| 05 RDF GETs | 105 | 74 |
| 05 median total bytes read | 472,689 | 267,167 |
| 05 RDF bytes read | 301,348 | 95,826 |
| 05 decoded bytes | 111,492,718 | 1,330,374 |
| 05 internal pattern calls | 9,654 | 202 |
| 05 quads yielded to the evaluator | 155,756 | 268 |
| 05 distinct output triples | 189 | 189 |

The 53.8× improvement for [05](05-timeline.rq) accounts for essentially
the entire pass improvement. The [manual MIN variant](alternatives/05-next-time.rq)
took 824.1 and 825.6 ms respectively, with 5,931 pattern calls and 130 GETs.
It produced the same 189 triples. All eleven other queries retained their
pattern calls, RDF bytes and GET counts. Five of those eleven had higher
median times, with overlapping ranges on every control. No general
speedup for arbitrary NOT EXISTS queries follows from this experiment.

We kept two complete series. During the first, system load spiked in
rounds 2 and 3, including a 65.7 s baseline execution of 05. Its pass
medians were 5.21 s and 0.97 s. The table uses the entire second series.
No individual trials were removed. All 240 primary and 20 manual runs
matched the previously recorded s3graph answers. The same three lexical
differences with PyOxigraph were independently checked against the input.
Both series ran on a shared local service without flushing caches.

Use the CLI loop above with both builds for the two sets of measurements.
For a correctness control without either adaptive rule, run
`cargo test --locked --test successor --no-default-features`.
The raw `successor` and `fallback` fields count applied and abandoned
successor plans. The `rewrites` field still counts bound-graph OPTIONALs.

[Repeat summary](../../../evidence/successor/summary.json) ·
[Repeat runs](../../../evidence/successor/runs.jsonl) ·
[Manual MIN](../../../evidence/successor/alternative.jsonl) ·
[First series including outliers](../../../evidence/successor/first/)
