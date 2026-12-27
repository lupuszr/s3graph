# Learning to rank RDF paths

A local, optional policy scores candidate SPARQL plans and prioritizes moves in the [semantic zipper](ZIPPER.md). The most useful result was **two additional exact answer sets out of 150** on a small shared DBpedia index. The independent navigation score cost more time and did not improve the number of exact answers. Both features remain opt-in. Ordinary SPARQL, database layout, reader defaults and the HTTP service are unchanged.

## What the model controls

- The [planner](src/planner/vector/answer.rs) adds a bounded score to each remaining draft in its existing beam of up to 16 and executes candidates in score order. Already accepted early exits stay intact. Explicit queries, answer values, read limits and snapshot selection stay under the engine's control.
- The [autonomous cursor](src/zipper/agent.rs) can rank completed paths, prioritize outgoing and incoming branches, or do both. Priority affects traversal order only. If an unfiltered neighborhood was truncated, the cursor can propose a single extra lookup with a bound predicate. It chooses from the eight nearest centered predicate vectors, excludes predicates already seen in the sample or path, and requires a positive prefix score. Local lookups use a bound RDF pattern. An explicitly configured HTTP source uses a bound VALUES clause. Predicate lookups share the normal read, byte, time, memory and probe budgets. They have distinct cache keys. The cursor still verifies the selected query.
- The [model](src/policy.rs) uses frozen E5 question and predicate embeddings. Sixteen scalar features describe raw and centered cosine similarities, token overlap, length, direction, path history and a label predicate indicator. Two independent 16-unit tanh networks have 288 trainable parameters each. The score adjustment is bounded by ±0.08 for plans and ±0.16 for moves. An unknown predicate gives a zero adjustment. The planner extracts one unambiguous path of one to four relations from parsed SELECT or ASK algebra. Type restrictions stay in the executable query. Ambiguous branches, variable predicates and unsupported algebra receive no adjustment.
- The [trainer](src/policy/fit.rs) learns pairwise order from reference SPARQL in training data. Completed paths and prefixes use separate supervision. Negatives include similar and random competing predicates, reversed directions, and incomplete paths for final ranking. They are synthetic and can include valid alternatives. The model has no question IDs, answer lookup table, per-instance embeddings or generative component. Cost controls, backtracking, ontology checks, aggregates and verification remain procedural. No training reward uses measured I/O.

## QALD-9 results

These are exploratory measurements on 150 English questions already used during development. This sample cannot establish performance on unseen questions, other ontologies, the full DBpedia index or a networked S3 deployment. Macro F1 uses the existing answer-set scorer on a 0–100 scale. An exact result requires the complete reference set. A missing prediction scores zero. Gold answers enter only during grading.

### Select from the same five candidates

The [earlier per-question graphs](examples/public_kb/SEARCH.md#executable-answer-plans) retained 707 executed plans across 150 questions, at most five each. The diagnostic reorders that exact trace. Its records lack numeric plan scores, so the prior is −0.04 times the zero-based position. The learned score uses the question and candidate query alone. The selected answer is taken from the old trace. There is no new RDF access in this diagnostic.

| Selection | F1 | Exact | At least one correct value |
|---|---:|---:|---:|
| Original first plan | 30.05 | 39 | 52 |
| Learned reranking | 31.31 | 39 | 54 |
| Best of five using the answer key, diagnostic only | 37.14 | 46 | 67 |

Ten answers changed. Four improved and two regressed on F1. Two newly exact sets were offset by two losses. The improvement included the languages of Pakistan and the creators of English Wikipedia. The Baghdad nickname question lost its correct answer. See [changed queries](evidence/policy/changes.json).

### Execute on the same shared index

The [routing replay](ANSWER_COST.md#pilot-on-dbpedia) uses 53,716 physical triples, 151 sections and 18,914,844 bytes including the catalog. All variants see identical frozen E5 anchors, ontology, role filters and read cache settings. This shared graph and candidate generation differ from the archived experiment. Compare within each group. In this replay, an answer-key choice from five unadjusted planner candidates would give 26.03 F1 and 30 exact sets.

| Strategy | F1 | Exact | Disk ms | RustFS ms | P95 ms | GETs | MB | RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Planner | 19.21 | 21 | 258.1 | 414.4 | 6.67 | 492 | 18.60 | 100.1 |
| Planner + rank | 20.55 | 23 | 268.3 | 408.5 | 6.68 | 494 | 18.62 | 111.4 |
| Autonomous zipper | 20.21 | 23 | 403.2 | 558.5 | 11.53 | 471 | 18.71 | 105.5 |
| Zipper + rank | 20.48 | 23 | 420.0 | 584.7 | 11.66 | 480 | 18.72 | 110.6 |
| Zipper + moves | 20.31 | 23 | 521.4 | 688.3 | 13.92 | 490 | 18.71 | 110.6 |
| Zipper + both | 20.31 | 23 | 527.5 | 711.8 | 13.16 | 493 | 18.73 | 111.6 |

The planner adjusted 1,767 draft scores and changed 28 top plans and 26 answer multisets. Only questions 108 and 132 changed F1. Both became exact. For example, the model selected the independence date of Paraguay instead of a demographic year. The 1.33 point gain is small. RustFS times overlapped across rounds. Opening and loading took a further 69.5 ms for the planner and 103.9 ms with ranking. For a single replay there is no demonstrated speed gain.

The zipper took 2,358 uncached probes with and without navigation. Navigation spent 149 of them on targeted probes. It changed only three answer multisets on its own. Only question 27 improved, from 0.111 to 0.250 F1. The combined run lost the partial improvement of ranking alone on question 44. More exploration therefore had little effect on useful evidence.

### Probe budget control

The normal zipper exhausted its 16-probe limit on 141 questions. Increasing the limit to 64 used the same weights and all other settings. The combined variant exhausted the higher limit on 11 questions on RustFS and used 6,071 probes in total. Extra exploration did not improve overall quality. At 64 probes the unmodified zipper replaced a correct time zone with an unrelated city path on question 99. The learned variants retained the correct answer.

| 64 probes, RustFS | F1 | Exact | Total ms | GETs | RSS MiB |
|---|---:|---:|---:|---:|---:|
| Zipper | 19.55 | 22 | 758.6 | 497 | 105.1 |
| + rank | 20.21 | 23 | 764.3 | 497 | 113.5 |
| + moves | 20.21 | 23 | 1,042.1 | 504 | 115.7 |
| + both | 20.21 | 23 | 1,070.2 | 507 | 116.3 |

Each row uses three independent processes per backend, rotated arm order, an initially cold reader, and cache reuse across the 150 questions. The OS and local HTTPS RustFS 1.1.0 caches can stay warm. Timings are medians of summed per-question answer times. P95 is the median nearest-rank per-question P95 on RustFS. GETs, transferred MB and median peak client RSS are for RustFS. One catalog GET of 45,375 bytes per process is additional. Server RSS and the model worker are excluded. This was a shared Mac. The first deep disk series overlapped the end of regression tests, so its variable timings are retained in the raw evidence only. Answer multisets matched between rounds and backends for each configuration.

Initial retrieval, anchor ranking, setup and grading are outside the timers. The policy uses frozen question vectors in the table. A separate disk pass calling the local query encoder once per question gave identical answers. It took 2,437 ms for the ranked planner including 2,067 ms preparing questions, and 2,477 ms for both zipper options including 1,897 ms preparing questions. These calls include adapter overhead. Reuse a matching vector with Ranker::from_vector when possible. The two network heads and normalization parameters occupy 25,937 bytes in JSON. The raw and centered FP32 vectors for 1,198 predicate IRIs use 7,360,512 bytes in RAM before containers, strings and temporary loads. Model, vocabulary and per-question features are outside the neighborhood memory budget.

## Reproduce

Use the [frozen replay inputs](ZIPPER.md#repeat-the-replay) and the [QALD-9 training file](https://github.com/ag-sc/QALD/blob/master/9/data/qald-9-train-multilingual.json). The [input hashes](evidence/policy/summary.json) pin the files. Use new output directories. The E5 query and passage adapters must share the exact model ID and dimension. The measured run uses multilingual-e5-base at revision d128750597153bb5987e10b1c3493a34e5a4502a, retrieval-512-mean-l2-f16, 768 dimensions. Only the 408 English training records supply target SPARQL. Removing non-alphanumeric characters and lowercasing excluded nine matches to the test texts and three duplicates. Six training queries failed parsing and 116 had unsupported shapes. The remaining 274 demonstrations included 44 multi-hop paths. Training used seed 27, 14 epochs, 3,088 ranking pairs and 3,435 navigation pairs.

```sh
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
evidence="$PWD/evidence/policy"
# D, E5_QUERY, E5_PASSAGE and TRAIN are absolute paths.
"$bin" "$D" policy-fit "$TRAIN" learned.json --query "$E5_QUERY" --passage "$E5_PASSAGE"
"$bin" "$D" policy-prepare vec --query "$E5_QUERY" --passage "$E5_PASSAGE" \
    --predicates "$evidence/predicates.txt"
test -d "$D/filters" || "$bin" "$D" full-filters
for arm in auto ranked zipper rank move both; do
    "$bin" "$D" policy-replay "$evidence/model.json" vec "$arm" --arm "$arm"
    "$bin" "$D" grade-live qald-test.json "$arm/rows.jsonl" "$arm/graded"
done
```

Substitute learned.json for the frozen weights to test retraining. The predicate file contains sorted distinct N-Triples predicate IRIs from the slice. The adapter produces 1,039 distinct label embeddings. Add --live-query with the query adapter to encode questions inside a timed learned run. Add --max-probes 64 for the four zipper arms, or --rustfs to read an isolated HTTPS loopback prefix as described in the routing replay. Use --archived with an absolute path to an earlier plans JSONL and --arm auto or --arm ranked to compare choices without accessing storage. The five arm exports the planner's five choices with their executed answers for offline diagnostics.

Rust callers can load [the fitted model](evidence/policy/model.json) with Policy::load, build a Vocabulary with a passage Embedder and optional ontology labels, and call Vocabulary::attach. Create one Question for each text. Pass it to Reader::rank_answer_plans or SemanticZipper::autonomous followed by with_policy. Existing callers do not load weights or contact a model. See [training and inference](examples/public_kb/policy.rs), [tests](tests/policy.rs), [training counts](evidence/policy/fit.json), [encoding counts](evidence/policy/prepare.json), [individual runs](evidence/policy/runs.json), and [9,600 question measurements](evidence/policy/questions.csv.gz). The CSV records per-query answer and query digests, scores, timings and counters. The answer digest hashes sorted RDF strings serialized as a compact UTF-8 JSON array.

## Candidate generation

See [Generating RDF candidates before planning](ANCHORS.md) for the follow-up replay of all 16 combinations of entity lookup, ontology retrieval, bidirectional traversal and diversity with both the original planner and the learned ranker.

See [choosing paths with Tev1](TEV1.md) for an optional local decision model, a paired comparison against the ranked zipper and recorded decisions for offline replay.
