# QSRAG on new WebQSP questions

The [question list](plan.json) and [primary subset](strict.json) were frozen
before scoring. This run kept the QR-GAT weights, path selection algorithm,
budgets, encoder and answer prompt from the [pilot](../../../QSRAG.md#paired-path-experiment).

## Results

Across the **392** primary questions the combined ranking connected at
least one correct answer on **227** questions with five triples, up from
**56**. The table measures the mean fraction of answers connected per
question. The last two columns use the distance to the closest reference
in the full candidate graph.

| Ranking | Top 5 | Top 100 | Adaptive | Top 5, one hop (210) | Top 5, two hops (161) |
| --- | ---: | ---: | ---: | ---: | ---: |
| QR-GAT triples | 11.15% | 59.92% | 72.47% | 17.00% | 3.11% |
| QR-GAT paths | 19.07% | 67.77% | 76.15% | 15.29% | 24.64% |
| QR-GAT + cosine, triples | 34.26% | 80.04% | 86.57% | **52.82%** | 12.67% |
| QR-GAT + cosine, paths | **44.88%** | **83.00%** | **88.86%** | 46.02% | **47.37%** |

The adaptive policy kept 183.65 triples on average. The overall columns
include three questions with a reference at the topic and 18 with no
reachable reference. For one-hop questions, grouping paths cost 6.80
percentage points relative to ranking individual triples with cosine.
The distance to a reference is available only during evaluation.

| Connected answers with five triples | All | Some | None |
| --- | ---: | ---: | ---: |
| QR-GAT triples | 36 | 20 | 336 |
| QR-GAT + cosine, paths | 146 | 81 | 165 |

Connected recall at five improved on 183 questions, fell on five and
stayed the same on 204. The mean gain was 33.73 percentage points
(paired 95% interval 28.92 to 38.51). The 100-question pilot gained
26.83 points. The new set includes larger graphs and starts from a
lower baseline.

### Answers from Qwen3-4B

The primary set contains 93 questions with one reference exactly two
hops away. We generated answers for each of these twice, changing only
the five triples in the prompt.

| Five-triple input | Exact | Exact with a path | Wrong | UNKNOWN |
| --- | ---: | ---: | ---: | ---: |
| QR-GAT triples | 8 | 3 | 11 | 74 |
| QR-GAT + cosine, paths | 29 | 29 | 31 | 33 |

Exact match rose from 8.6% to 31.2%, a gain of 22.58 percentage points
(paired 95% interval 13.27 to 32.63). The model gained 23 correct answers
and lost two. Of the original 74 abstentions, 19 became correct and 24
became wrong. With the combined method, the selected triples connected
the reference in 55 cases. Of these, the model answered 29 correctly,
gave 13 wrong answers and returned UNKNOWN 13 times.

For example, on WebQTest-161 the selected edges connected Gordon Brown
through an education record to the University of Edinburgh. The model
changed from UNKNOWN to the reference answer. On WebQTest-221 both the
Lakers and Rockets were connected to Jeremy Lin through roster records.
The selected triples had no dates. The model chose Houston Rockets and
the dataset expected Los Angeles Lakers.

### Sensitivity to overlap and graph size

| Selection | Questions | Connected recall at 5, original → combined | Exact on eligible two-hop questions |
| --- | ---: | ---: | ---: |
| Primary set | 392 | 11.15% → 44.88% | 8 → 29 of 93 |
| Up to 1,500 triples | 69 | 18.84% → 49.91% | 6 → 13 of 25 |
| 1,501 to 3,000 triples | 323 | 9.50% → 43.80% | 2 → 16 of 68 |
| Topics absent even as training endpoints | 306 | 9.62% → 46.59% | 8 → 28 of 81 |
| All new questions up to 3,000 triples | 426 | 11.85% → 44.40% | 8 → 29 of 103 |

The primary set has 334 distinct candidate graphs. Of the 754,589 triple
occurrences across questions, 193,414 also appear in the 164 training
examples with positive labels. Of 9,482 edges on shortest paths to
references, 254 appeared in those training graphs and six were labeled
as positives. The last two rows above overlap the other groups.

See [aggregate metrics](metrics.json) and [per-question measurements](questions.jsonl).
The latter contains each question ID, graph digest, scores for all four
methods, training overlap counts and both model outputs where applicable.

## Scope

Both test shards of [RoG-WebQSP](https://huggingface.co/datasets/rmanluo/RoG-webqsp/tree/c0632533135a06f8c5d536b420deec5fcb5c58f3/data)
contain 1,628 questions in total. We skipped the 100 pilot questions and
1,102 questions with more than 3,000 input triples. The remaining 426
questions have distinct IDs and normalized question text absent from
the 175 training and 100 pilot examples. Matching uses Unicode NFKC,
case folding and word sequences. It does not detect paraphrases.

The primary subset also excludes 34 questions with a topic or full candidate
graph seen in training or the pilot. Graph equality uses sorted distinct
triples after converting relation dots and underscores to spaces. Shared
entities, predicates and individual facts remain possible. We cannot
establish which questions the Qwen models saw during pretraining.

| Primary subset | Questions | Candidate triples across questions |
| --- | ---: | ---: |
| Up to 1,500 input triples | 69 | 61,295 |
| 1,501 to 3,000 input triples | 323 | 693,294 |
| Total | 392 | 754,589 |

We used complete dataset-supplied candidate graphs and linked topics.
No graph was cut to the CLI default of 2,048 edges. This experiment
measures ranking within a candidate graph. It cannot measure global
entity linking or retrieval from the whole of Freebase.

## Method

Each policy saw the same candidates and frozen embeddings and kept the same
number of triples per question. The evaluator checks raw QR-GAT logits for
equality. The adaptive budget and gate come from the original policy.
We reused vectors from the pilot after checking encoder identity. New
texts used local Qwen3-Embedding-0.6B on MPS in BF16 with a batch size
of 128 and a 128-token cap. Sorting by token length reduced padding.
No fitting or threshold adjustment took place during this run.

Connected recall is the mean fraction of reference entities reachable from
a linked topic via retained edges in either direction. A reference must
occur as an endpoint. Unreachable answers count as misses. Connectivity
does not establish logical entailment. Reference answers never enter the
Rust scorer.

For the answer check we used every question with one distinct reference
exactly two hops from a linked topic. The model received the question,
linked topics and five selected triples. Local Qwen3-4B Q4_K_M (llama.cpp
b10621, greedy, 48 generated tokens) returned one entity label or UNKNOWN.
Exact match ignores case and normalizes whitespace. A supported exact match
also requires a connecting path.

Paired intervals use the 2.5th and 97.5th percentiles of 10,000 bootstrap
samples with seed 42. Each sample resamples whole candidate graphs with
replacement and retains all their questions. Intervals describe variation
within this benchmark. We ran one release pass per policy. Encoding and
generation overlapped other work, so we omit timing comparisons.

## Reproduce

Run the [pilot setup](../../../QSRAG.md#training) first. Keep its data,
checkpoint, vectors and encoder unchanged. Set `REASONER_GGUF` to a local
Qwen3-4B Q4_K_M file. Use a fresh output path and run from the repository
root. The holdout script verifies both Parquet hashes before use.

```sh
set -eu
run=work/qsrag
out=work/qsrag-holdout
mkdir "$out"
part=test-00001-of-00002-773a7b8213e159f5.parquet
curl -fsSL --retry 2 \
  "https://huggingface.co/datasets/rmanluo/RoG-webqsp/resolve/c0632533135a06f8c5d536b420deec5fcb5c58f3/data/$part" \
  -o "$out/$part"
cargo build --release --locked --example qsrag_eval
python3 tools/qsrag/holdout.py "$run" "$out" "$out/data"
cmp "$out/data/strict.json" evidence/qsrag/holdout/strict.json
for group in small large; do
  dir="$out/data/$group"
  python3 tools/qsrag/path_bench.py "$dir" "$dir/paired" --rounds 1
  python3 tools/qsrag/path_answers.py "$dir" "$dir/paired" "$REASONER_GGUF" > "$dir/answers.jsonl"
done
python3 tools/qsrag/holdout_report.py "$run" "$out/data" "$out/report"
```

Add `--split-only` to `holdout.py` to verify the split without encoding.
The checkpoint digest in the plan identifies the exact pilot weights.
Retraining or using different hardware can give different scores.
