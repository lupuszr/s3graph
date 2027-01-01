# Full-chain ranking and claim diversity

Both switches are experimental. The baseline is the existing QR-GAT plus
predicate cosine path selector. It already packs connected paths. The
[implementation notes](../../../QSRAG.md#full-chain-scoring-and-repeated-claims)
explain what changes and how to enable each option.

- **A** keeps the score of the entire chain when ranking another branch
  and charges for branching at intermediate nodes.
- **B** subtracts the natural log of the occurrence rank within a group
  of equal RDF predicate and object IDs. Different subjects stay distinct.
- **A + B** applies B before A. Neither option changes graph traversal,
  model weights, embedding inputs, eligibility, or the evidence budget.

## Household question

We reran [the two-household experiment](../dbpedia-people/full-stack/README.md)
on local disk with the frozen QR-GAT pilot, the same Qwen3-Embedding-0.6B
vectors and local Qwen3-4B Q4_K_M. No training ran. These are four changes
to one answerable question and a missing-link control. A heuristic links
a child's first name and a parent's surname. Only the scoring script uses
the reference path. The selected facts and original fact IDs go to Qwen
without an additional walk or a predicate filter.

The same linked person, 61,087 ordered triples and raw logits (61,086 for
the control), logical read counts, bytes and 200 selected facts per prompt
were checked across all four modes. The **contents** of the selected facts
can differ. The SHA-256 in each row covers the ordered pool and logits.

| Ranking | Complete chain | All three in first ten | Correct country | Correct with all citations | Missing link |
| --- | ---: | ---: | ---: | ---: | --- |
| Baseline | 1/4 | 0/4 | 0/4 | 0/4 | Germany |
| A | 4/4 | 4/4 | 3/4 | 0/4 | UNKNOWN |
| B | 4/4 | 0/4 | 2/4 | 1/4 | Switzerland |
| A + B | 4/4 | 4/4 | 3/4 | 0/4 | UNKNOWN |

| Cohabitant | Reference | Baseline | A | B | A + B |
| --- | --- | --- | --- | --- | --- |
| Robi | Switzerland | Germany | Switzerland | Switzerland | Switzerland |
| Anna | Norway | Germany | UNKNOWN | Switzerland | UNKNOWN |
| Robi, countries swapped | Norway | UNKNOWN | Norway | Norway | Norway |
| Anna, countries swapped | Switzerland | UNKNOWN | Switzerland | Invalid JSON | Switzerland |

For Robi in the first snapshot, B cited exactly facts 1, 12 and 13.
They identify the cohabitant, his household and that household's country.
A cited 10 and 100, respectively the country and an unrelated surname.
A + B cited only 10. In the second snapshot A + B retained the entire
chain at 1, 5 and 6 but the model still abstained. B's invalid response
started with Austria and ran out of output tokens while listing citations.

| Ranking | Mean copies of the Csordas surname | Mean distinct predicate/object pairs | Sorted path selection | Shuffled rows | Distinct shuffled prompts |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline | 186.25 | 11.00 | 1/4 | 2/20 | 15 |
| A | 190.50 | 8.75 | 1/4 | 9/20 | 15 |
| B | 114.50 | 34.50 | 4/4 | 4/20 | 5 |
| A + B | 185.50 | 13.50 | 2/4 | 9/20 | 15 |

A correct country requires a parseable JSON response with the expected
label or compact entity name. We also count cases where the response
cites all three required fact numbers. The control requires UNKNOWN.
The secondary path chooser sees only numbered predicate sequences
derived from these same 200 facts. A successful choice must yield just
the required sequence of three fact IDs. Identical menus reuse one call
within a run. The shuffled variants use seeds 0–4 and count repeated
menus per case. The four variants all use the same English question.

### Why the two changes can interfere

In the first case the reference chain ends in Switzerland. Baseline
drops the family and country links. A places them at 9 and 10, B at 12
and 13, and A + B at 9 and 10. Meanwhile, the 186th claim with the same
surname has an edge score of 4.029. B reduces this to −1.197 and that
claim misses the cut. With both flags the prefix through the parent and
surname is worth 10.615. Even after subtracting ln(1,000) at the shared
name, the chain scores 2.510 and takes slot 200. The path pays for the
prefix once in tokens but reuses its high score for every sibling.

[Per-edge example](score-example.json) · [All model inputs and outputs](household.jsonl) ·
[Aggregate results](summary.json)

## WebQSP retrieval

We reused the [frozen split](../holdout/README.md). All 426 questions
have IDs and normalized text absent from the training and pilot sets.
The primary 392 additionally exclude shared topics and candidate graphs.
Scores below are connected recall, averaged over questions. For each
question we count the fraction of reference answers reachable from a
topic in the selected edges, traversing either direction. These figures
measure evidence coverage. We did not generate WebQSP answers here.

| Questions | Budget | Baseline | A | B | A + B |
| --- | --- | ---: | ---: | ---: | ---: |
| 392 primary | 5 | 44.88% | 33.77% | 42.84% | 34.18% |
| 392 primary | 100 | 83.00% | 82.09% | 84.16% | 83.13% |
| 392 primary | Adaptive | 88.86% | 86.60% | 89.13% | 87.93% |
| All 426 | 5 | 44.40% | 34.27% | 42.63% | 34.65% |
| All 426 | 100 | 82.44% | 81.86% | 83.51% | 83.05% |
| All 426 | Adaptive | 88.52% | 86.26% | 88.82% | 87.48% |

At 100, B improved 13 primary questions and hurt 10. The paired 95%
interval for its gain was +0.11 to +2.41 percentage points. With an
adaptive budget it was −0.26 to +0.79. At five, A + B lost 10.70 points,
with an interval of −15.09 to −6.56. Intervals resample whole candidate
graphs 10,000 times with seed 42. The primary budget and cohort should
be chosen before interpreting the comparisons. There is no correction
for multiple comparisons.

The adaptive one-hop subset (210 questions) went from 94.22% to 89.76%
with A, while two hops (161 questions) went from 91.60% to 91.90%.
This is a reason to leave both switches off by default.

All four modes were repeated in four rotating orders on 788,455 candidate
triples. The evaluator checked identical logits and per-question budgets
and matched the archived baseline metrics. The median of the four median
selection times for 100 edges on the 323 larger graphs was 0.429 / 0.417 /
0.588 / 0.581 ms in table order. Qwen ran concurrently on the same machine
and available disk space was low. Use these timings and process RSS only
as diagnostics. The snapshot runs include trace export. No S3 timing was
measured.

[Per-question coverage](web-questions.jsonl) · [Small graphs](web-small.json) ·
[Large graphs](web-large.json)

## Reproduction

Use the [household preparation](../dbpedia-people/full-stack/README.md#cost-and-reproduction)
through the first vector export. Keep the same shell variables. Set
`holdout` to the [prepared WebQSP data](../holdout/README.md) containing
`small` and `large`. Use a fresh output directory. The measured household
baseline used a copy of the pre-change binary. The commands below use
the unchanged default path mode of the new snapshot example.

```sh
set -eu
cargo build --release --locked --bin s3graph --example qsrag_snapshot --example qsrag_eval
results=$(mktemp -d "$base/chain.XXXXXXXX")
for mode in paths chains diverse both; do
  python3 "$s/chain_bench.py" "$base" "$weights" "$REASONER_GGUF" \
    "$QSRAG_SAVE_VECTORS" "$results/$mode" "$mode"
done
for group in small large; do
  python3 "$s/path_bench.py" --chains "$holdout/$group" "$results/web-$group"
done
python3 "$s/chain_report.py" "$results" "$results/report"
```
