# Adaptive paths by default

The [CLI and Rust retriever](../../../QSRAG.md#adaptive-ranking) now select a path
strategy automatically. `--triples` still gives the original independent scores,
and `--paths` forces the previous suffix strategy. Ordinary SPARQL and vector
search are unaffected. The QR-GAT checkpoint, encoder, graph traversal,
eligibility and default evidence count stayed fixed.

## What changed at 100 facts

A fixed output budget used to double as the sample size for estimating
repetition. Packing paths can introduce edges ranked well below that cutoff.
On the primary 392 questions, the old router chose plain paths 149 times.
A first attempt at inspecting exactly two windows of raw scores gave
[83.16%](two-windows.json), slightly below the previous 83.22%.

The final router looks at up to two windows for fixed budgets of at least
50. For edges away from the topic, each copy of a predicate/object pair
after the first counts as a repeat. If the two windows contain fewer
than two repeats, inspection continues until the second repeat or
the end of the score order. A single group
must fill a strict majority of the inspected positions to trigger full-chain
scoring. The output limit stays intact. No second QR-GAT pass, embedding
call or storage read is needed. IDs for grouping may occupy space
proportional to the candidate count when repeats are rare.

| Dataset | Previous adaptive | New default | Paired change, 95% interval | Better / same / worse |
| --- | ---: | ---: | --- | ---: |
| Primary 392 | 83.22% | 84.16% | +0.94 pp [+0.07, +2.02] | 10 / 376 / 6 |
| All 426, including the 392 | 82.64% | 83.51% | +0.87 pp [−0.19, +2.03] | 11 / 408 / 7 |
| Separate 213 | 76.98% | 78.82% | +1.84 pp [+0.41, +3.63] | 10 / 198 / 5 |

The primary set needed more than 200 inspections on 58 questions (maximum
382). The separate set needed more on 39 questions (maximum 1,494).
Both medians were 200. At a fixed 100 facts, the router chose diversity
on 389/392 and 212/213 questions respectively. Connected recall matched
always using diversity on every question in both sets. This comparison
provides no evidence of a gain over fixed diversity at that budget.

[Paired changes and question IDs](paired.json) · [Primary and extended results](summary.json) ·
[Per-question selections and scores](web-questions.jsonl)

## What the numbers mean

Connected recall averages the fraction of reference answers reachable from
the question's topic via retained triples in either direction. WebQSP
supplies candidate graphs and topics. No answer generator ran on these
questions. The measurement does not establish that a path entails the answer.

| Primary 392 | Original raw CLI | Previous adaptive | New default | Full / partial / zero coverage |
| --- | ---: | ---: | ---: | ---: |
| Up to 5 | 11.15% | 44.88% | 44.88% | 146 / 81 / 165 |
| Up to 100 | 59.92% | 83.22% | 84.16% | 316 / 36 / 40 |
| Default count | 72.47% | 89.22% | 89.22% | 337 / 27 / 28 |

The [raw scores](../holdout/questions.jsonl) and [previous adaptive run](../adaptive-ranking/README.md)
are archived baselines. We checked identical logits, fixed budgets and
unchanged ordered selections for 5 and the default count across 426
questions. The new router and the three manual modes ran on the same
inputs and the selected IDs matched the chosen manual mode in order.

The original questions informed development. The additional check used
the separate RoG-WebQSP validation split after fixing the new rule. Of 246
questions, 32 shared a topic or candidate graph with the pilot or the 426
questions, and one had no linked topic in the graph. The remaining 213
cover 192 candidate graphs and 937,123 triple occurrences. We also screened
for duplicate IDs and normalized question text. The frozen pilot trained
on 164 graphs. This split uses cached FP16 embeddings promoted to FP32 for
both routers. The saved old executable agreed with replay on every question.
At the normal variable count the adaptive score was 88.10% here, slightly
behind fixed diversity at 88.65%. Intervals use 10,000 paired bootstrap
resamples of whole graphs, seed 42, without multiple-comparison correction.

[Validation results](validation.json) · [Validation decisions](validation.jsonl)

## Household check

The [five household variants](../dbpedia-people/full-stack/README.md) ran with
no ranking switch. Every pool fingerprint, numbered prompt fact and Qwen3-4B
response matched the previous adaptive run. The three required steps arrived
within the first ten positions in all four supported snapshots. Qwen got
three countries right but cited all three steps zero times. The missing-link
control returned UNKNOWN. These are variants of one synthetic question.

On the final binary we also compared the first snapshot with fixed 100 and
the default count. Both traversals scored 61,087 candidates and took 7,459
local logical reads (98,540,450 bytes). Both chose full chains and kept
the required facts at positions 1, 9 and 10. The first returned 100 triples,
the second 200. Only the 200-fact prompts went to Qwen.

[Budget check](lena-budgets.json) · [Prompts and responses](household.jsonl)

## Cost of routing

An extra before/after/after/before timing check used the previous adaptive
executable and the new no-flag default, with fixed 100 and cached inputs.
These are medians of two process medians. They exclude graph loading,
encoding and answer generation. The selection step cost an extra 0.04–0.08 ms.
The difference including QR-GAT inference was small and changed sign.
These short local runs do not establish a speedup.

| Questions | Selection before → after | QR-GAT + selection before → after |
| --- | ---: | ---: |
| 103 smaller | 0.2545 → 0.2987 ms | 15.02 → 15.13 ms |
| 323 larger | 0.4891 → 0.5679 ms | 28.74 → 28.65 ms |

[Paired timings](timing.json) · [Final small run](web-small.json) · [Final large run](web-large.json)

Two initial WebQSP runs ran out of temporary storage. The incomplete runs
were excluded. The final checks ran sequentially with batched validation.

## Reproduction

Use the [household inputs](../dbpedia-people/full-stack/README.md#cost-and-reproduction)
through the first vector export, the [holdout](../holdout/README.md) under
`$holdout` and the [full embedding table](../full/README.md) under `$full`.
Set `$pilot` to the pilot training directory.
The validation command checks input hashes and processes 12 questions per
batch. It can optionally cross-check the original binary's JSONL using
`--previous`. The paired report uses the archived adaptive decisions.

```sh
set -eu
cargo build --release --locked --bin s3graph --example qsrag_snapshot --example qsrag_eval
results=$(mktemp -d "$base/default.XXXXXXXX")
python3 "$s/chain_bench.py" "$base" "$weights" "$REASONER_GGUF" \
  "$QSRAG_SAVE_VECTORS" "$results/auto" auto
for group in small large; do
  python3 "$s/path_bench.py" --adaptive-ranking --compact --rounds 1 \
    "$holdout/$group" "$results/web-$group"
done
python3 "$s/chain_report.py" --adaptive-ranking "$results" "$results/report"
python3 "$s/ranking_validation.py" "$full" "$pilot" "$holdout" "$results/validation"
python3 "$s/ranking_report.py" "$results/report" "$results/validation"
```
