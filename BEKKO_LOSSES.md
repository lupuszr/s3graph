# Where the RDF zipper loses answers

On this DBpedia slice, the six [Bekko choice policies](BEKKO_REWARDS.md) all proposed an exact answer for **the same 36 of 150 questions**. The original returned 25 and the combined policy returned 23. Better selection among existing queries can only address part of the problem.

This is an offline replay of recorded decisions on 51,551 triples, 1,459 frozen E5 hits and 150 English QALD-9 questions already used for development. It measures coverage and decisions. It does not time inference or access the full DBpedia index. The instrumented reader matched the answer, selected query, underlying candidate, action trace, review use and grade of all 2,700 previously recorded question runs (six policies, three repetitions). No production code or weights changed.

## Where the original 125 misses went

| Outcome | Original 17M | Realized + cost |
|---|---:|---:|
| Correct final answer | 25 | 23 |
| Matching query verified, different result won | 1 | 1 |
| Matching query queued, never verified | 10 | 12 |
| No matching proposal, reference query succeeded | 2 | 2 |
| Neither the proposals nor the reference query matched | 112 | 112 |
| Total | 150 | 150 |

The rows are mutually exclusive. A match means the complete normalized answer set equals the QALD key. A matching output can have the wrong explanation. For example, a query for Facebook's Alexa rank happens to return the expected number of companies in question 101. The 36 matches are an optimistic ceiling for selecting one of the **observed unfiltered** proposals. Changing retrieval, changing the walk or filtering values would change this set.

- For 102 questions the expected results are IRIs. In 47 cases no answer IRI occurs as subject or object anywhere on the slice. In another 19 only some occur. All 66 are in the 112 above. This endpoint test cannot diagnose counts, dates or booleans.
- Two missed answers need more than a raw relation. Batman's name query returns both Batman and Bruce Wayne without the reference filter. The death date in question 175 has two lexical forms. The reference casts to a date, dropping the malformed value.
- Of the original ten unverified matches, nine were still queued below the winning score and one was gone. None hit the 32 verification cap. The evaluator checks whether a candidate can beat the winner before executing it. Only two of the ten matched within the winner and first three pending entries. The first seven pending entries plus the winner cover six. Neither count measures a gain from reranking.
- The one verified miss was Fort Knox. The property namespace returned Kentucky alone. The ontology namespace won and included an extra resource.
- Six complete reviews chosen with Finish had the exact set. Five were applied. IBM's revenue used a different winning query with the same answer. **Zero exact results were lost after a correct Finish.** A review also fixed one otherwise inexact winner for Air China.

## Which facts were available

The reference SPARQL ran on five different subsets. Each cell counts questions with the entire expected set. The original query needed the benchmark's existing syntax repairs on 24 questions. An isolated date constructor supports the reference casts. Named facts are exposed as the default graph for reference evaluation. The generated queries use the named graph.

| Available triples | One pattern / 50 | Other SELECT / 96 | ASK / 4 | Total / 150 |
|---|---:|---:|---:|---:|
| Per-question candidate facts before E5 | 23 | 4 | 0 | 27 |
| Top E5 facts | 15 | 2 | 0 | 17 |
| All facts incident to the IRI endpoints of those hits | 24 | 4 | 0 | 28 |
| Up to two steps, either direction | 24 | 4 | 0 | 28 |
| Entire slice | 24 | 4 | 0 | 28 |

One step and the full slice solved the same 28 by reference SPARQL. **This is not a universal ceiling.** The original model missed eight of those 28 and got five other questions right. Snapshot differences, omitted triples, the reference query and grading conventions can all affect coverage. Literal scoring uses lexical values, ignoring datatype and language as in the previous benchmark. Identifiers and predicate direction are compared exactly for navigation.

## A controlled check on 24 answerable single patterns

Each of these questions has a known focus, predicate and direction. The reference query retrieves the complete answer on this slice. The probe budget is 64. The model sees a menu based on up to four sampled directions. Inspect requests votes on up to 16 facts. Reading a page internally does not automatically show it to the model.

| Questions | Original | Combined |
|---|---:|---:|
| Correct focus among seed endpoints | 24 | 24 |
| Planner read the requested relation | 24 | 24 |
| Offered that relation via Inspect | 18 | 18 |
| Inspected it | 10 | 5 |
| Accepted at least one expected value on it | 7 | 4 |
| Chose Finish on it | 4 | 0 |
| Correct final answer by any route | 19 | 18 |

The planner can finish independently of the model. For all six missing directions the first page arrived **after the last model menu**. The planner still solved two. Four of the original five misses therefore had no chance for the model to inspect the intended relation.

| Question | First read relative to last menu | Best matching pending query, winner counted first | Winner |
|---|---|---:|---|
| 37 · San Francisco nicknames | After | 11 | hypernym |
| 173 · Finland joining the EU | After | 7 | foundingDate |
| 126 · Sean Parnell's state | After | 22 (two steps) | inverse governor |
| 145 · Aldi owners | After | 5 | product |
| 136 · Mars moons | Before | 2 | mass |

For Finland the correct date was 1995-01-01. For Mars the model delegated after exploring another relation. The mass score was 1.13118 and the satellites score was 1.13012. These are planner scores, not probabilities.

## Policy comparison

Each column counts questions. A verified match can lose. A review can also recover an answer, so the last two columns need not agree.

| Policy | Proposed match | Verified match | Correct before review | Correct final |
|---|---:|---:|---:|---:|
| Original | 36 | 25 | 24 | 25 |
| Previous matched | 36 | 25 | 24 | 24 |
| Best observed | 36 | 24 | 23 | 23 |
| Realized | 36 | 24 | 23 | 23 |
| Cost | 36 | 24 | 23 | 23 |
| Realized + cost | 36 | 24 | 23 | 23 |

The next experiment should separate two hypotheses. First, expand retrieval beyond the prepared slice for missing entities. Second, on the same slice, allow a final choice over newly read relations after exploration under the same probe budget. Measure improvements and regressions on all questions. The answer key must remain offline.

## Reproduce

Use the [frozen evaluation directory](BEKKO_REWARDS.md#reproduce), Node.js 24, Rust, Bash and patch. The destination must be new. The [runner](benches/bekko/losses/run.sh) instruments a temporary source copy and runs formatting, Clippy and the public benchmark tests. It uses the six archived decision streams without any server or model.

```bash
bash benches/bekko/losses/run.sh "$D" "$PWD/work/new-loss-audit"
```

The [offline evaluator](benches/bekko/losses/losses.rs) independently runs 5,589 distinct menu and planner queries. The [analyzer](benches/bekko/losses/analyze.mjs) checks eligible verification results and compares replay with the [live archive](evidence/bekko-rewards/questions.csv.gz). Only the analysis reads reference results. Each question records the first read and last menu event numbers, any missed matching query, its retained rank when present, and the winning query for inspected failures. Event order is local to each question. The ranks describe the final queue and exclude previously removed entries.

[Aggregate counts and input digests](evidence/bekko-losses/summary.json) · [All 150 questions across six policies](evidence/bekko-losses/questions.jsonl.gz)
