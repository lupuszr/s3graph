# Adaptive QR-GAT path ranking

The [router](../../../QSRAG.md#adaptive-ranking) preserved the full-chain
selector's result on the household experiment. On WebQSP the mean gain
over the existing path selector was **0.36 percentage points** with the
usual evidence budget. Its paired interval includes zero. With a fixed
100-fact budget, always diversifying did better than routing.

The rule was frozen before this comparison. Earlier aggregate results on
these same questions informed its design. The questions were held out
from QR-GAT training, so this is a development comparison and needs
independent validation. The run used the same pilot weights trained on
164 graphs. There was no fine-tuning or extra model call for routing.

## Where does Csordas Lena live?

We ran the adaptive retriever on the five [local s3graph snapshots](../dbpedia-people/full-stack/README.md)
and passed exactly 200 numbered facts per case to Qwen3-4B Q4_K_M.
Each supported snapshot contains 107,010,225 distinct triples, including
a synthetic family and 10,001 people labeled Lena. The [name linker](../dbpedia-people/README.md)
assumes the child's surname matches a parent's. The answer follows
`livesWith → hasFamily → residence`. The control removes the first link.
These are counterfactual variants of one English question.

| Ranking | Complete chain | In first 10 | Right country | Right with all 3 citations | Missing link |
| --- | ---: | ---: | ---: | ---: | --- |
| Paths | 1/4 | 0/4 | 0/4 | 0/4 | Germany |
| Whole chains | 4/4 | 4/4 | 3/4 | 0/4 | UNKNOWN |
| Diversity | 4/4 | 0/4 | 2/4 | 1/4 | Switzerland |
| Both switches | 4/4 | 4/4 | 3/4 | 0/4 | UNKNOWN |
| Adaptive ranking | 4/4 | 4/4 | 3/4 | 0/4 | UNKNOWN |

The first four rows come from the [previous experiment](../chain-ablation/README.md).
We verified the input topic, ordered RDF and logit fingerprint, candidate
count, reference answer, read count and bytes against the selected fixed
strategy. The raw shortlist had a single predicate/object pair occupying
190 of 200 positions (191 in the control). All five cases chose whole
chains. Every fact at every position matched that strategy.

| Snapshot | Expected | Qwen output | Required positions | Positions cited |
| --- | --- | --- | --- | --- |
| Robi | Switzerland | Switzerland | 1, 9, 10 | 10, 100 |
| Anna | Norway | UNKNOWN | 1, 5, 6 | none |
| Robi, swapped | Norway | Norway | 1, 5, 6 | 6 |
| Anna, swapped | Switzerland | Switzerland | 1, 9, 10 | 10 |
| Missing link | UNKNOWN | UNKNOWN | none | none |

The graph walk reached 61,087 candidates (61,086 for the control).
Retrieval used the previously exported Qwen3-Embedding-0.6B vectors
and read about 98.54 MB in 7,459 logical reads per case. Median retrieval
including trace export was 7.37 s. Median answer generation including
process startup was 17.37 s. The separate predicate-menu test picked the
supported path once in four sorted menus and 9 times in 20 shuffled cases.
It played no part in the country answers.

[Selected facts, raw answers, citations and routing decisions](household.jsonl)

## WebQSP

We reran the three fixed alternatives and adaptive ranking in four rotated
orders on all 426 [frozen questions](../holdout/README.md) with 788,455
candidate triples. The primary 392 exclude topics and graphs shared
with the pilot. Each question uses the dataset's supplied candidate graph
and linked topics. We checked input and weight digests, repeatability,
identical logits and evidence counts, and exact ordered selection parity
with the chosen strategy. All 1,278 question/budget pairs passed.

Each cell is the average fraction of reference answers reachable in the
selected triples from a topic in either direction. This measures retrieval.
We did not run an answer generator on WebQSP. The default count rule uses
a 0.0001 gate, 90% mass and 50–200 facts, capped at the eligible count.

| Budget, primary 392 | Paths | Whole chains | Diversity | Adaptive ranking | Change vs paths, 95% interval |
| --- | ---: | ---: | ---: | ---: | --- |
| 5 | 44.88% | 33.77% | 42.84% | 44.88% | 0.00 pp [0.00, 0.00] |
| 100 | 83.00% | 82.09% | **84.16%** | 83.22% | +0.22 pp [−0.34, +0.93] |
| Default count | 88.86% | 86.60% | 89.13% | **89.22%** | +0.36 pp [−0.01, +0.79] |

| Budget | Paths chosen | Chains chosen | Diversity chosen | Improved / worse / tied vs paths | Full / partial / zero recall |
| --- | ---: | ---: | ---: | --- | --- |
| 5 | 392 | 0 | 0 | 0 / 0 / 392 | 146 / 81 / 165 |
| 100 | 149 | 5 | 238 | 4 / 5 / 383 | 312 / 37 / 43 |
| Default count | 71 | 0 | 321 | 10 / 2 / 380 | 337 / 27 / 28 |

At the default count, 41 questions had different scores among the three
strategies. Adaptive ranking missed the best available score on 15 of
them. Choosing with hindsight would give 90.55%. With 100 facts the
router missed the best score on 30 of 56 questions where scores differed.
Among the 149 questions routed to paths, six improved and eight
regressed against always diversifying. Those decisions account for
nearly all of the 0.94-point shortfall.

- WebQTest-1583 improved from 9/19 to 18/19 Taylor Lautner films.
- WebQTest-633 fell from 3/3 to 2/3 professions for Claire Danes. The
  television producer fact at position 187 dropped out.
- WebQTest-1004 fell from 9/129 to 6/129 Christopher Plummer films.
  The lost targets were American Tragedy, Emotional Arithmetic and
  Murder by Decree. Repeated actor links can be valid answers to a list
  question.

On all 426 questions at the default count, paths scored 88.52% and
routing 88.91% (+0.39 pp, paired 95% interval +0.03 to +0.81). The
cohorts overlap. Each interval uses 10,000 paired bootstrap resamples
of whole candidate graphs with seed 42, without multiple-test correction.

### Cost

The median of four per-process medians for selecting up to 100 facts
excludes graph loading, encoding and QR-GAT inference. Peak RSS covers
the entire evaluator process including the loaded embedding table.

| Split | Paths | Whole chains | Diversity | Adaptive ranking | Median peak RSS, paths → adaptive |
| --- | ---: | ---: | ---: | ---: | ---: |
| 103 smaller graphs | 0.259 ms | 0.261 ms | 0.343 ms | 0.296 ms | 154.5 → 153.9 MiB |
| 323 larger graphs | 0.428 ms | 0.455 ms | 0.665 ms | 0.528 ms | 637.9 → 676.9 MiB |

Local Qwen inference overlapped part of the run and free disk space was
low. Treat the timings and process RSS as diagnostics. These runs did not
measure S3 or remote inference.

[Summary](summary.json) · [Per-question decisions and metrics](web-questions.jsonl) ·
[Small timings](web-small.json) · [Large timings](web-large.json)

## Reproduce

Follow the [household setup](../dbpedia-people/full-stack/README.md#cost-and-reproduction)
through the first local vector export and keep the shell variables.
Set `holdout` to the [prepared WebQSP directory](../holdout/README.md)
containing `small` and `large`. Run from the repository root. The report
checks the household inputs against the archived controls.

```sh
set -eu
cargo build --release --locked --bin s3graph --example qsrag_snapshot --example qsrag_eval
results=$(mktemp -d "$base/auto.XXXXXXXX")
python3 "$s/chain_bench.py" "$base" "$weights" "$REASONER_GGUF" \
  "$QSRAG_SAVE_VECTORS" "$results/auto" auto
for group in small large; do
  python3 "$s/path_bench.py" --adaptive-ranking "$holdout/$group" "$results/web-$group"
done
python3 "$s/chain_report.py" --adaptive-ranking "$results" "$results/report"
```
