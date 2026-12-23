# LUBM with ten universities on local disk

With 12.45 times the facts, the default reader took **45.07 times as
long** as on one university. The median second pass rose from 95.47 ms
to 4.30 s. Blazegraph had the fastest median second pass at 1.40 s,
with Oxigraph at 1.49 s. The ranges for those two overlap. Oxigraph
finished the first pass fastest. s3graph retained the smallest disk
footprint, and the adaptive configuration peaked at 86.53 MiB RSS.

All **1,400 executions** in 375 workers matched the independent reference.
There were no timeouts or RSS overruns. The test used the same planner
as [LUBM(1)](ADAPTIVE.md), with a higher result row ceiling in the
benchmark. No planner constants were tuned on the larger graph.

[Inputs](evidence/lubm/ten/input.json) ·
[Reference answers](evidence/lubm/ten/answers.json) ·
[Raw runs](evidence/lubm/ten/runs.jsonl) ·
[Session and pair results](evidence/lubm/ten/summary.json) ·
[Instructions](benches/lubm/README.md#ten-universities)

## Two passes through all 14 queries

Wall time in milliseconds, excluding open. The median is taken after summing
the 14 query times within a trial. Peak RSS is the largest session high-water
mark across the five trials. LUBM(1) is the earlier run on the same machine.

| Engine | Open | First | Second | Second min–max | Peak MiB | LUBM(1) second | Time ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| s3graph adaptive | 1.46 | 4,376.36 | 4,302.62 | 4,147.58–4,451.42 | 86.53 | 95.47 | 45.07× |
| s3graph lateral | 0.25 | 7,343.06 | 7,244.04 | 7,127.81–7,434.18 | 69.12 | 700.92 | 10.33× |
| s3graph hash | 0.22 | 2,312.44 | 2,195.30 | 2,170.79–2,332.40 | 133.28 | 177.07 | 12.40× |
| Oxigraph | 2.56 | 1,493.02 | 1,493.55 | 1,482.50–1,507.60 | 145.08 | 176.24 | 8.47× |
| Blazegraph | 318.75 | 2,269.85 | 1,402.22 | 1,213.75–1,569.80 | 233.48 | 289.41 | 4.85× |

### Per-query results

Medians for the shared second pass in ms. H denotes a hash join, L a
bound lookup per input binding. M means the same join used both across
different batches. The initial pattern requires no join. A call is a
request for a triple pattern inside the process.

| Query | Rows | Plan | Adaptive | Lateral | Hash | Oxigraph | Blazegraph | Adaptive calls |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Q1 | 4 | L | 0.266 | 0.268 | 18.254 | 0.127 | 15.027 | 5 |
| Q2 | 28 | MHHML | 428.105 | 1,534.024 | 175.572 | 279.979 | 18.186 | 6,680 |
| Q3 | 6 | L | 0.322 | 0.322 | 64.714 | 0.125 | 13.825 | 7 |
| Q4 | 34 | LLLL | 1.989 | 1.954 | 409.620 | 0.726 | 15.357 | 144 |
| Q5 | 719 | L | 26.953 | 26.846 | 85.749 | 4.357 | 18.633 | 720 |
| Q6 | 99,566 | — | 116.961 | 115.084 | 108.806 | 130.318 | 357.481 | 1 |
| Q7 | 67 | LLL | 2.839 | 2.700 | 254.903 | 0.613 | 15.907 | 76 |
| Q8 | 7,790 | LLHH | 228.814 | 373.473 | 319.602 | 102.842 | 106.269 | 257 |
| Q9 | 2,540 | HHHLH | 3,359.465 | 5,033.914 | 505.680 | 862.252 | 573.442 | 117,118 |
| Q10 | 4 | L | 0.238 | 0.242 | 79.581 | 0.103 | 14.047 | 5 |
| Q11 | 224 | L | 9.165 | 9.316 | 2.875 | 1.529 | 2.628 | 240 |
| Q12 | 15 | LLL | 28.463 | 28.341 | 6.917 | 2.651 | 15.851 | 795 |
| Q13 | 33 | L | 1.341 | 1.378 | 83.645 | 0.268 | 14.685 | 34 |
| Q14 | 75,547 | — | 87.093 | 86.685 | 85.106 | 99.245 | 241.883 | 1 |

### Storage and I/O

| Engine | Logical bytes | Allocated bytes |
| --- | ---: | ---: |
| s3graph adaptive | 21,454,209 | 21,463,040 |
| Oxigraph | 287,149,490 | 287,240,192 |
| Blazegraph | 274,202,624 | 225,984,512 |

Median sums per session pass. These are reader-level operations. The
first pass starts with a fresh reader, with no OS cache reset. Opening
reads the catalog separately. There was no S3 traffic.

| Plan | Calls | Reads first / second | Bytes first / second | Quads yielded second |
| --- | ---: | ---: | ---: | ---: |
| s3graph | 126,083 | 926 / 0 | 11,560,003 / 0 | 1,063,774 |
| lateral | 412,228 | 1,167 / 0 | 11,800,106 / 0 | 598,791 |
| hash | 44 | 179 / 0 | 3,812,953 / 0 | 2,358,702 |

## Where the time went

Q9 alone accounts for about 78% of the adaptive second pass. It produced
2,540 answers and made 117,118 pattern calls on every run. The fourth
join checks whether a student takes the course taught by their advisor.
It accounts for 117,103 of those calls. No reader I/O was required on
the second pass. All 11 input batches at that step chose lateral.

| Q9 step | Input bindings | Batches | Strategy | Pattern calls |
| --- | ---: | ---: | --- | ---: |
| Find students | — | 1 | Scan | 1 |
| Find student advisors | 99,566 | 6 | Hash | 6 |
| Check advisor type | 39,255 | 3 | Hash | 3 |
| Find courses taught by the advisor | 39,255 | 4 | Hash | 4 |
| Check enrollment | 117,103 | 11 | Lateral | 117,103 |
| Check course type | 2,540 | 1 | Hash | 1 |

The first enrollment batch had 10,941 bindings. The planner compared
185,997 relative work units for point probes with 277,450 for scanning
274,699 enrollment facts and probing a hash table. Its decision applies
to one batch. Scanning that relation once per batch would also repeat
substantial work. The separate spareval hash control reads it once
across the whole join, finishes Q9 in 506 ms and has a higher peak RSS.
Simply changing a threshold cannot make the batched executor reuse a scan.

On Q2, 28 graduate students earned their undergraduate degree at their
current university. The fifth join runs here, whereas the previous
fixture exhausted the input before reaching it. At the first join
the 17,811-row batch chose hash and the 6,208-row remainder chose
lateral. At the fourth join only the final 436-row batch chose lateral.
The fixed hash control needed six calls for the query, compared with
6,680 using the adaptive reader.

## Operator selection inside the same executor

The adaptive reader chose the fastest measured fixed combination on
**7 of 12** queries with joins. It missed on Q2, Q8, Q9, Q11 and Q12.
Q6 and Q14 have no join. For Q2 the reader mixed strategies within steps
and a faster fixed combination was found. One university had 12 of 12,
with a near tie on Q8.

We forced every fixed combination of hash and lateral operators per
reached step, preserving the pattern order and batch budget. This
enumerates 124 combinations for ten universities. There are 16 more
than at scale one because Q2 reaches a fifth step. The search excludes
other pattern orders and arbitrary choices per batch. Each query had a
separate reader. After one warm-up per option, five seeded shuffles
produced 690 measured executions including automatic selections. All 138
warm-ups and all 690 measurements matched the SQLite reference.
Measured executions had zero additional reader I/O. Peak RSS for
this diagnostic was 110.27 MiB.

Timings below are forced medians in ms, so both columns use the same
executor. For Q2, the selected time uses the automatic run since no
fixed per-step mask describes M. The fixed hash control in the main
comparison uses a different evaluator that can consume a whole input.

| Query | Combinations | Selected | Selected ms | Fastest fixed | Fastest ms | Gap ms |
| --- | ---: | --- | ---: | --- | ---: | ---: |
| Q1 | 2 | L | 0.066 | L | 0.066 | 0.000 |
| Q2 | 32 | MHHML | 416.662 | HHHHL | 283.319 | 133.343 |
| Q3 | 2 | L | 0.084 | L | 0.084 | 0.000 |
| Q4 | 16 | LLLL | 0.639 | LLLL | 0.639 | 0.000 |
| Q5 | 2 | L | 25.920 | L | 25.920 | 0.000 |
| Q7 | 8 | LLL | 0.599 | LLL | 0.599 | 0.000 |
| Q8 | 16 | LLHH | 238.107 | HLHH | 217.105 | 21.002 |
| Q9 | 32 | HHHLH | 3,296.088 | HHHHH | 2,128.975 | 1,167.113 |
| Q10 | 2 | L | 0.102 | L | 0.102 | 0.000 |
| Q11 | 2 | L | 9.079 | H | 2.456 | 6.623 |
| Q12 | 8 | LLL | 29.477 | HLH | 1.809 | 27.667 |
| Q13 | 2 | L | 0.184 | L | 0.184 | 0.000 |

The Q9 all-hash plan took 2,129 ms versus 3,296 ms for the selected
plan. It made 26 scans, including 11 scans of the 274,699 enrollment
facts. The separate whole-input hash control made six scans in total.
The gap points to repeated work across batches as well as the choice
of operator. On Q12 changing LLL to HLH reduced calls from 795 to 18.

[Plan trials](evidence/lubm/ten/choices.jsonl) ·
[All forced medians](evidence/lubm/ten/choices-summary.json)

## Input and methodology

* UBA 1.7, seed 0, university indices 0–9. All 15 source documents for
  university zero matched the one-university fixture byte for byte.
  The 10 universities contain 189 departments. The generator produced
  1,272,577 distinct triples before the 293 ontology statements. A
  single OWL RL closure over all universities yielded 2,417,972
  statements. The same ground-term filter as [LUBM(1)](ADAPTIVE.md)
  retained 2,160,529 facts. This is 12.45 times the previous fact count.
* Every engine loaded the same 363,539,621-byte N-Triples file into one
  default graph. s3graph used a single segment with a single section.
  The catalog occupied 1,201 compressed bytes. The public row counts
  in the pinned query suite cover one university only. Independent
  SQLite joins over the new facts supplied column names, multiplicity,
  counts and SHA-256 digests of sorted projected RDF bindings. All 14
  SPARQL files retain the exact [original hashes](evidence/lubm/input.json).
* Same [host, engine versions and timing protocol](LUBM.md#inputs-and-limits).
  Five trials rotate the engine order and first query. Each trial
  includes one fresh worker per isolated query pair plus a shared worker
  for two passes through all queries, separately for each configuration.
  Query time includes parsing, evaluation and collecting every binding.
  Import, inference, opening, JSON output and digest checks are outside
  this timer. OS caches are not flushed. Measurements are single-client
  local disk runs.
* Q6 and Q14 return 99,566 and 75,547 rows respectively. This historical
  series used a 131,072-row override and a 16 MiB answer-content ceiling.
  The [current CLI](evidence/streaming-read.json) verified both result
  hashes with default settings after removal of those ceilings. The original
  series used a 64 MiB reader page cache and 32 MiB join budget. No query was truncated or rewritten.
  The same 256 MiB RSS watchdog and 120-second deadline applied to each
  query worker. Generation and database loading are separate from those
  limits.
