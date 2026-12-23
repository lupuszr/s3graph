# All 14 LUBM queries before adaptive joins

This records the original lateral default and the separate hash control.
See [adaptive joins](ADAPTIVE.md) for the current default, both controls
and a new run of all 14 queries on the three engines.

**Oxigraph finished a second pass through the suite fastest.** It took
180 ms, followed by Blazegraph at 302 ms and the default s3graph reader
at 855 ms. s3graph had the lowest RSS and used the least disk space.
Three queries accounted for about 92.5% of s3graph time. A separate
[control](#join-plan-control) traced the difference to the join plan.

All **840 measured executions** matched an independent SQL reference
including projection, RDF terms and duplicate counts. All 14 reference
counts matched the pinned suite. No timeouts, worker failures or RSS
overruns occurred. See [reproduction](benches/lubm/README.md),
[raw runs](evidence/lubm/runs.jsonl), [answers](evidence/lubm/answers.json)
and [aggregates](evidence/lubm/summary.json).

## One open database, two passes

The session process opens its store once, runs all 14 queries and repeats
them in the same order. Each trial rotates the starting query and engine.
Times in ms are medians across five trials. Pass times are sums within a
trial before taking the median. The RSS column is the largest session peak.

| Engine | Open | First pass incl. open | First pass excl. open | Second pass | Second range | RSS MiB | Logical B | Allocated B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| s3graph | 0.21 | 862.49 | 862.27 | 855.25 | 852.80–879.53 | 17.69 | 1,636,066 | 1,646,592 |
| Oxigraph | 2.23 | 187.20 | 185.10 | 179.94 | 176.66–180.50 | 29.30 | 12,803,737 | 12,832,768 |
| Blazegraph | 276.57 | 894.38 | 591.48 | 302.12 | 275.63–327.02 | 178.28 | 90,177,536 | 18,464,768 |

s3graph used one immutable object, a catalog and a trusted pin. The sizes
exclude the build report. The other measurements cover the RocksDB
directory and the Blazegraph journal. Logical journal length includes
unallocated space. The databases provide different update capabilities.

## Isolated queries

Each cell is **first including open / first excluding open / repeat** in
ms. Five workers per engine per query each opened a fresh handle and ran
the query twice. The first and repeat measurements include parsing,
planning and materialization. OS caches were left enabled. Columns of
medians need not add up.

| Query | Rows | s3graph | Oxigraph | Blazegraph | s3graph first reads |
| --- | ---: | ---: | ---: | ---: | ---: |
| Q1 | 4 | 0.790 / 0.588 / 0.160 | 2.507 / 0.190 / 0.051 | 364.537 / 85.614 / 15.238 | 12 |
| Q2 | 0 | 150.679 / 150.483 / 147.541 | 24.547 / 22.122 / 19.377 | 363.053 / 85.929 / 14.880 | 66 |
| Q3 | 6 | 0.963 / 0.768 / 0.229 | 2.665 / 0.237 / 0.065 | 367.969 / 85.006 / 14.889 | 10 |
| Q4 | 34 | 2.742 / 2.409 / 1.624 | 3.302 / 1.058 / 0.581 | 386.022 / 101.442 / 19.235 | 16 |
| Q5 | 719 | 19.769 / 19.552 / 18.689 | 7.620 / 5.286 / 3.066 | 384.885 / 106.267 / 15.101 | 16 |
| Q6 | 7,790 | 9.712 / 9.541 / 8.522 | 14.351 / 11.835 / 10.468 | 461.310 / 150.153 / 30.854 | 11 |
| Q7 | 67 | 2.967 / 2.768 / 2.004 | 3.450 / 1.268 / 0.435 | 379.139 / 98.316 / 19.264 | 15 |
| Q8 | 7,790 | 262.487 / 262.279 / 255.174 | 81.680 / 79.395 / 73.163 | 628.387 / 348.829 / 187.194 | 96 |
| Q9 | 208 | 394.890 / 394.691 / 390.434 | 68.279 / 65.870 / 58.351 | 516.320 / 235.649 / 101.255 | 74 |
| Q10 | 4 | 0.772 / 0.560 / 0.154 | 2.596 / 0.219 / 0.051 | 361.402 / 85.827 / 13.853 | 12 |
| Q11 | 224 | 8.664 / 8.485 / 6.371 | 4.335 / 2.067 / 1.007 | 366.093 / 87.140 / 8.692 | 41 |
| Q12 | 15 | 23.026 / 22.808 / 19.191 | 6.044 / 3.803 / 2.113 | 380.341 / 103.343 / 16.886 | 62 |
| Q13 | 1 | 0.608 / 0.400 / 0.082 | 2.371 / 0.157 / 0.038 | 361.656 / 84.809 / 15.000 | 9 |
| Q14 | 5,916 | 7.623 / 7.429 / 6.747 | 11.481 / 9.242 / 7.762 | 404.146 / 125.499 / 15.905 | 10 |

Including open, s3graph led on eight queries and Oxigraph on six.
Excluding open, Oxigraph led on twelve and s3graph on two. On immediate
repeat, Oxigraph led on eleven, s3graph on two and Blazegraph on one.
The s3graph reader issued zero storage reads on every repeat.

## Join plan control

We ran another 280 verified executions with the same snapshot, query
files, cache and Bloom filter. Five trials alternated the default build
and a build with the s3graph lateral feature disabled. The table uses
each query's median time on pass two of a shared session. All 14
queries used the same build within a pass. These figures are separate
from the three-engine comparison.

| Query | Default ms | Hash ms | Default calls | Hash calls | Default quads yielded | Hash quads yielded |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Q1 | 0.165 | 1.459 | 5 | 2 | 8 | 1,878 |
| Q2 | 145.478 | 12.645 | 7,497 | 5 | 7,496 | 13,096 |
| Q3 | 0.253 | 4.886 | 7 | 2 | 12 | 6,005 |
| Q4 | 1.658 | 29.988 | 144 | 5 | 177 | 33,120 |
| Q5 | 18.906 | 7.453 | 720 | 2 | 1,438 | 9,049 |
| Q6 | 8.584 | 8.518 | 1 | 1 | 7,790 | 7,790 |
| Q7 | 2.047 | 19.345 | 76 | 4 | 142 | 30,910 |
| Q8 | 253.861 | 38.477 | 16,375 | 5 | 24,164 | 24,704 |
| Q9 | 389.409 | 31.916 | 23,542 | 6 | 23,749 | 36,174 |
| Q10 | 0.184 | 5.982 | 5 | 2 | 8 | 7,794 |
| Q11 | 6.413 | 0.577 | 240 | 2 | 463 | 463 |
| Q12 | 19.423 | 1.018 | 795 | 4 | 809 | 809 |
| Q13 | 0.087 | 6.414 | 2 | 2 | 2 | 8,331 |
| Q14 | 6.843 | 6.599 | 1 | 1 | 5,916 | 5,916 |

Whole-pass medians were **853.50 ms default and 175.26 ms hash**.
Peak RSS was 17.44 and 22.97 MiB respectively. This 4.87× speedup
comes with losses on selective patterns. Q13 went from 0.087 to
6.414 ms because both plans made two calls but the hash plan enumerated
8,331 quads instead of two. The margin against Oxigraph in the separate
series is too small to establish a general advantage.

The [default EXPLAIN trees](evidence/lubm/trace-default.jsonl) contain 30
Lateral operators and zero hash joins. The [control](evidence/lubm/trace-hash.jsonl)
has 30 hash joins and zero Lateral operators. The `sparopt` 0.3.10
optimizer uses estimates to pick an order. With SEP-0006 enabled, its
`reorder_joins` chooses Lateral when `is_fit_for_for_loop_join` accepts
the next connected pattern. That test accepts ordinary quad patterns.
It does not compare measured lookup costs on this store against the
cost of building a hash table. The storage adapter supplies no data
distribution statistics to the optimizer. The control can also change
the join order. No production settings changed.

[Control runs](evidence/lubm/plans.jsonl) · [Aggregates](evidence/lubm/plan-summary.json)

### Q9 trace

A separate default-graph adapter counted calls, distinct keys and yielded
quads. It verified the same result as the standard reader. Each call
requests one bound or unbound triple pattern. The trace uses cached
pages and does not contribute to the timings.

| Operation in evaluation order | Calls | Distinct requests | Empty calls | Quads yielded |
| --- | ---: | ---: | ---: | ---: |
| Find all students | 1 | 1 | 0 | 7,790 |
| Look up the student’s advisor | 7,790 | 7,790 | 4,689 | 3,101 |
| Check the advisor is faculty | 3,101 | 445 | 0 | 3,101 |
| Find courses the advisor teaches | 3,101 | 445 | 0 | 9,341 |
| Check student enrollment in that course | 9,341 | 9,341 | 9,133 | 208 |
| Check the course type | 208 | 193 | 0 | 208 |

All 23,542 probes were in-process. Bloom checks (section, predicate).
There is one section here, all queried predicates occur in it, and
there were zero Bloom skips. A negative enrollment test can still use
a present predicate. The hash plan used six scans over 36,174 quads
and joined in memory. Both plans produced 208 rows.

Q2 revisited just 15 departments for 1,874 graduate students. Every
degree check failed, so one of its six patterns never ran in the hash
plan. Zero answers are expected at this scale. Q8 checked 8,330
memberships against the Student class and returned 7,790 bindings.

## Inputs and limits

* [LUBM](https://swat.cse.lehigh.edu/projects/lubm/) with UBA 1.7, one
  university, seed and index zero. The pinned [SPARQL fixtures](https://github.com/sparq-org/sparq/tree/672aa2790faf36c210160c90de8afb63de3f1b5b/bench/lubm)
  use the generator's SWAT namespace. All engines received identical
  SPARQL bytes. [Input and query hashes](evidence/lubm/input.json).
* 100,545 distinct generated triples from 15 departments. One offline
  OWL RL closure of the data and ontology yielded 194,777 statements.
  Keeping ground RDF with IRI subjects and predicates produced 173,606
  triples in a 29,016,648-byte N-Triples file. All queries used that
  same default graph on every engine, with no online inference. The
  generator, closure, imports and SQLite oracle are outside timing.
* Apple M3, macOS arm64, Rust 1.93 release binaries, s3graph 0.1.0,
  Oxigraph 0.5.14 with RocksDB 10.9.1, Blazegraph 2.1.6 RC in OpenJDK
  21.0.9. Both Rust drivers use spareval 0.2.10. The JVM used a 96 MiB
  heap, Serial GC, two active processors and 40 MiB direct memory.
  JVM startup precedes the timer. Repository initialization counts as
  opening. The first query can include class loading and JIT work.
* All results were consumed as RDF strings. Timers exclude worker launch,
  reading query files, JSON output, result verification and shutdown.
  A 120-second deadline and a 256 MiB RSS watchdog applied per query
  worker, including both passes. Memory includes each runtime, with
  OS high-water marks and 2 ms checks. No network or S3 traffic.
  The single-university, single-client workload fits in memory. It
  does not establish performance at larger scales or over remote storage.
