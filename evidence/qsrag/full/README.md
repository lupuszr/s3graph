# QR-GAT on the full RoG-WebQSP splits

## Protocol

Use all five [RoG-WebQSP shards](https://huggingface.co/datasets/rmanluo/RoG-webqsp/tree/c0632533135a06f8c5d536b420deec5fcb5c58f3/data).
Each question gets the linked topics and candidate graph supplied by
the dataset. The evaluation measures retrieval inside that graph.
Normalize predicate separators and sort distinct triples per question
exactly as in the [pilot](../../../QSRAG.md#measured-pilot). Apply no
graph size filter. Question IDs and normalized question text are disjoint
between splits. Topics, predicates and facts can recur.

| Split | Questions | Input triples | After deduplication | Questions with positive edges |
| --- | ---: | ---: | ---: | ---: |
| Train | 2,826 | 11,951,780 | 11,719,793 | 2,708 |
| Validation | 246 | 1,018,852 | 1,001,024 | 234 |
| Test | 1,628 | 7,015,502 | 6,882,392 | 1,552 |

Train on all 2,826 questions. The positives are the union of edges on
shortest undirected paths from topics to references. The 118 training
graphs with no positive edges contribute negative labels only. The pilot
skipped such examples. No validation or test answer enters fitting. The
empty validation graph and all unreachable test cases count toward the
denominator. We previously used 100 test questions for exploratory work,
and then measured a further 426. We report the other 1,102 questions
separately, along with the exact [prior 392](../holdout/strict.json).

The frozen Qwen3-Embedding-0.6B encoder produced 1,309,100 distinct vectors.
Reuse 218,062 previously encoded strings with matching encoder IDs and
encode the remaining 1,091,038 locally. Each normalized vector occupies
2,048 bytes (1,024 binary16 values). Convert to float32 for training and
Rust scoring. All three checkpoints see these same inputs, so the pilot
scores here can differ slightly from earlier float32 runs. Neither Qwen
model is fine-tuned. Their pretraining overlap with WebQSP is unknown.

### Validation rule

Train four runs with AdamW, seed 42, dropout 0.1, two layers, two heads
per direction, head width 16, MLP width 32 and gradient norm cap 1.
Cross learning rates 0.001 and 0.0003 with positive weights 1 and 16.
Save epochs 2, 4 and 8 of each run for 12 candidates. The validation
objective is mean Answer Recall@100 with combined path ranking. Break
ties by connected recall at five, then by earlier epoch and grid order.
Lock the winner before scoring any test checkpoint.

- **Pilot** uses the existing checkpoint fitted on 164 small training graphs.
- **Full** uses the pilot hyperparameters on all training graphs, with
  learning rate 0.001, positive weight 1 and eight epochs.
- **Tuned** uses the validation winner with no additional fitting.

The Rust scorer receives question vectors, topic flags, graph edges,
entity vectors and predicate vectors. It sees no reference answers.
All four ranking policies share its logits and the same output count
at a given budget within each checkpoint. Adaptive counts can change
across checkpoints. The fixed budgets isolate ranking quality.

Answer recall measures the fraction of distinct reference entities
present among selected edges, averaged over questions. Connected recall
additionally requires a path to a topic through the retained edges.
Connectivity alone cannot establish that a fact answers the question.
Paired 95% intervals resample whole candidate graphs 10,000 times with
seed 42. They capture question variability within this dataset. The
training runs share a single seed.

We also report the [SubgraphRAG evaluator's](https://github.com/Graph-COM/SubgraphRAG/blob/main/retrieve/eval.py)
answer recall convention. It counts only reference entities in each input
graph, skipping questions that have none. On this split 1,557 questions
qualify, including 56 with only some references available. With the
original denominator, even retaining every triple gives 94.05% recall.
This secondary calculation changes no selections or validation decisions.
The [SubgraphRAG paper](https://arxiv.org/pdf/2410.20724#page=6) reports
94.4% at 100 triples. [QSRAG Table 3](https://aclanthology.org/2026.findings-acl.398.pdf#page=8)
reports 92.7% at the same budget. These are published figures from
separate runs. The QSRAG paper does not specify how it treats absent
reference entities.

Repeat the [five-triple Qwen3-4B check](../holdout/README.md#method)
on all 267 test cases with one reference exactly two hops away. Within
each question identical selections reuse the same greedy completion.
This tests the answer generator on a subset. The retrieval benchmark
covers all 1,628 questions.

## Reproduce

Start with the [pilot](../../../QSRAG.md#training) including its weights
and the [previous run](../holdout/README.md#reproduce) for the embedding
cache. Use the same Python environment and a local Qwen3-4B Q4_K_M
`REASONER_GGUF`. The measured run used an M3 and MPS for encoding,
two CPU threads per training run and two training runs concurrently.
Executing the same fits sequentially also works.

```sh
set -eu
pilot=work/qsrag
old=work/qsrag-holdout
dir=work/qsrag-full
out="$dir/report"
mkdir "$dir"
s=tools/qsrag
base=https://huggingface.co/datasets/rmanluo/RoG-webqsp/resolve/c0632533135a06f8c5d536b420deec5fcb5c58f3/data
while read -r sha name; do
    if [ -f "$pilot/$name" ]; then
        ln -s "$PWD/$pilot/$name" "$dir/$name"
    elif [ -f "$old/$name" ]; then
        ln -s "$PWD/$old/$name" "$dir/$name"
    else
        curl -fsSL --retry 3 "$base/$name" -o "$dir/$name"
    fi
done < "$s/full.sha256"
cargo build --locked --release --example qsrag_sweep
bin=target/release/examples/qsrag_sweep
python3 "$s/full_data.py" "$dir" "$pilot/model" --cache "$pilot" \
    --cache "$old/data/small" --cache "$old/data/large"
python3 "$s/full_graphs.py" "$dir"
for run in fast-1 fast-16 slow-1 slow-16; do
    python3 "$s/sweep_train.py" "$dir" "$run"
done
export RAYON_NUM_THREADS=3
python3 "$s/sweep_eval.py" "$dir" "$bin" "$out"
python3 "$s/sweep_eval.py" "$dir" "$bin" "$out" --test "$pilot"
python3 "$s/sweep_answers.py" "$dir" "$out" "$REASONER_GGUF"
python3 "$s/sweep_report.py" "$dir" "$out"
```

The cache arguments are optional. Fresh encoding changes batch shapes
and can affect scores through floating-point rounding. The selected
checkpoint path is the value of `winner` in `selection.json` with
`.json` appended, relative to the run directory. It loads with the
existing `tx qsrag --weights` option. Production defaults are unchanged.
