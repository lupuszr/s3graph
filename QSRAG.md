# Query-aware RDF evidence retrieval

Ask a question about one or more known entities. The experimental `tx qsrag`
command returns scored RDF statements from one graph. It uses
[adaptive path ranking](#adaptive-ranking) by default. Use `--prompt` to
produce input for a reasoning model or `--triples` for raw QR-GAT ranking. Normal SPARQL and `vec:search` are unchanged.

This is an independent implementation of [Xu et al., ACL Findings 2026,
sections 4 and 5.1 and Appendix B.1](https://aclanthology.org/2026.findings-acl.398.pdf).
The Rust retriever needs a trained QR-GAT checkpoint and an embedding provider.
The training recipe below produces a **small experimental model**. We do not
distribute the authors' weights or claim their benchmark scores.

## Try it

From the repository root, set `run` to the directory containing your trained
`weights.json` and the local Qwen3 encoder in `model/`. See [Training](#training)
for a reproducible setup. Use the Python environment from that recipe for the
example embedding adapter.

```sh
run=work/qsrag
export QSRAG_ENCODER="$PWD/$run/model"
export QSRAG_DEVICE=cpu  # or mps on Apple Silicon
cargo build --release --locked --bin s3graph
bin=target/release/s3graph
"$bin" tx "$run/demo" update --id demo tools/qsrag/demo.ru
"$bin" tx "$run/demo" --embedder tools/qsrag/embed.py qsrag \
  --weights "$run/weights.json" --graph https://example.org/people \
  --topic https://example.org/Mira --hops 2 'In what country was Mira born?'
```

The [example](tools/qsrag/demo.ru) gives Mira a birthplace and a workplace
in different countries. The two relevant edges are Mira → bornIn → NoviSad
and NoviSad → country → Serbia. Check the actual selected statements before
relying on a generated answer. A confidence is a sigmoid relevance score,
not a probability that an RDF statement is true.

To complete the second stage with an installed llama.cpp and a trusted
local instruct model, set `REASONER_GGUF` to its file path.

```sh
"$bin" tx "$run/demo" --embedder tools/qsrag/embed.py qsrag \
  --weights "$run/weights.json" --graph https://example.org/people \
  --topic https://example.org/Mira --prompt 'In what country was Mira born?' \
  > "$run/prompt.txt"
llama-cli -m "$REASONER_GGUF" -st --reasoning off --temp 0 -n 96 -c 2048 \
  -f "$run/prompt.txt"
```

On the local smoke test Qwen3-4B Q4_K_M answered Serbia with adaptive selection
(all seven triples). With `--triples --top-k 5` the birthplace ranked sixth and the
reasoner correctly reported insufficient evidence. This example illustrates
the risk of removing a bridge between the topic and the answer.

## Rank whole paths

Try the same question with a budget of just two statements.

```sh
"$bin" tx "$run/demo" --embedder tools/qsrag/embed.py qsrag \
  --weights "$run/weights.json" --graph https://example.org/people \
  --topic https://example.org/Mira --paths --top-k 2 --explain \
  'In what country was Mira born?' > "$run/paths.json"
jq '.triples[] | [.subject, .predicate, .object]' "$run/paths.json"
```

Both CPU FP32 and MPS BF16 embeddings yielded these two statements.

```turtle
@prefix ex: <https://example.org/> .
ex:Mira ex:bornIn ex:NoviSad .
ex:NoviSad ex:country ex:Serbia .
```

On the MPS inputs, the local Qwen3-4B reasoner answered Serbia with
either two or five statements. Use `--prompt` in place of `--explain` to
repeat the generation step above.

This is an experimental s3graph extension to the retriever. It runs after
QR-GAT scoring over the same in-memory graph, without extra RDF reads,
embedding calls or retraining.

1. Compute the original evidence count and apply the same eligibility
   gate. Standardize the QR-GAT logits and question–predicate cosines
   independently over eligible triples. Add the two z-scores with equal
   weights. Constant signals contribute zero.
2. Walk from all topics with a multi-source breadth-first search. For
   each edge, keep the highest-scoring shortest prefix to either endpoint
   and append the edge. Follow both directions while preserving each
   statement's RDF orientation. The route score sums its edge scores.
3. Pick the highest-scoring route that fits. Emit new edges from the topic
   outwards. Each shared prefix consumes space and earns its score once.
   The next round scores only the new suffix. Ties between terminals keep
   input order. A shorter prefix can win in its own right.

This greedy policy stores one parent per edge and a priority queue of
unselected branches. It does not enumerate all walks or guarantee a
globally optimal set. A tight gate can disconnect candidates. If all
reachable routes are exhausted, remaining slots go to eligible disconnected
edges in score order. A rejected edge never re-enters the evidence.

In [the trace](evidence/qsrag/mira-paths.json), `rank` and `confidence`
still describe the original classifier. For eligible triples,
`rerank.position` gives the new one-based output position, or null for
omitted triples. `parent_rank` points to the preceding step by original
rank. `score` is the full route score. `terminal_rank` and `gain` identify
the winning suffix and its incremental score. Standalone fallback edges
have zero hops. Here the route to Serbia scores 1.756, ahead of the
single occupation edge at 1.551.

### Full-chain scoring and repeated claims

Use `--paths` to force suffix scoring. Two more switches work separately or together with it.

| Options | Rust ranking | How the next branch wins |
| --- | --- | --- |
| `--paths` | `Ranking::Paths` | Score only the new suffix |
| `--paths --whole-chains` | `Ranking::Chains` | Compare full chains with a branching cost |
| `--paths --diversify` | `Ranking::DiversePaths` | Discount repeated predicate/object pairs in suffix scoring |
| `--paths --whole-chains --diversify` | `Ranking::DiverseChains` | Apply the discount before comparing full chains |

With `--whole-chains`, the path from the topic keeps its score even when
some of its edges have already been emitted. Each intermediate node of
eligible degree `d` subtracts `ln(max(1, d - 1))` from the chain score.
The arrival edge accounts for the subtraction of one. The topic pays
no cost. This makes a route through a common name or other hub less
attractive than an equally scored route with one continuation. The
algorithm still uses the best shortest prefix per node, emits each fact
once, and charges only new facts against the budget. The trace's `gain`
now records the winning chain's full priority. A strong prefix can lift
several weak siblings, especially with a small evidence budget.

With `--diversify`, group eligible facts by their exact RDF predicate and
object IDs. Within each group, put facts touching a topic first, then
sort by descending combined edge score and finally by input order. Subtract
`ln(repeat_rank)` from each edge score, with ranks starting at one. The
trace includes this ordinal. No facts are removed. A query that really
needs many subjects with the same property value can lose recall.

Both switches reuse the original QR-GAT logits and adaptive count.
See the [paired household and WebQSP measurements](evidence/qsrag/chain-ablation/README.md).

### Adaptive ranking

Each question now selects a path strategy automatically. The explicit
`--adaptive-ranking` flag is still accepted, including with `--paths`.
It conflicts with `--triples`, `--whole-chains` and `--diversify`. Use the setup from [Try it](#try-it).

```sh
"$bin" tx "$run/demo" --embedder tools/qsrag/embed.py qsrag \
  --weights "$run/weights.json" --graph https://example.org/people \
  --topic https://example.org/Mira --explain \
  'In what country was Mira born?' > "$run/routed.json"
jq '.decision, .triples' "$run/routed.json"
```

The **budget** is how many facts can be returned. The **ranking** determines
which facts fill it. The default budget follows the score distribution
(50–200 facts when enough qualify). Use `--top-k 100` to return at most
100. Both settings score the entire collected neighborhood.

The router counts repeated pairs of RDF predicate and object IDs in
descending raw QR-GAT order. It skips pairs on edges touching a topic.
Each occurrence after the first counts once. With the default budget it
inspects the selected prefix. With a fixed budget of at least 50, it looks
at up to twice the requested count first. If fewer than two repeats are
visible, it continues until it finds two or exhausts the candidates.
Path packing can use candidates from below the initial score cutoff.
The extra inspection only reads IDs already in memory.

| First matching condition | JSON `decision.chosen` | Behavior |
| --- | --- | --- |
| Budget below 50, every eligible fact fits, or fewer than two repeats | `paths` | Score new suffixes |
| A single group fills more than half the inspected positions | `chains` | Score complete chains |
| Otherwise | `diverse-paths` | Discount repeated claims |

Rust callers can set `Request::ranking` to `Ranking::default()` or
`Ranking::AdaptivePaths`. With precomputed logits, `select_with_decision`
returns the selected indices and statistics. The optional JSON `decision`
reports `budget`, `inspected`, `eligible`, `repeats` and `largest_group`.
Empty graphs can return before ranking. One strategy runs per query.
The counting map holds at most one entry per distinct inspected pair.
Fixed budgets can require a scan of all eligible IDs in the worst case.
The router has no access to reference answers.

[Default ranking measurements](evidence/qsrag/default-ranking/README.md) ·
[Earlier shortlist experiment](evidence/qsrag/adaptive-ranking/README.md)

## Explain the ranking

Use `--explain` with the database and encoder from [Try it](#try-it).

```sh
"$bin" tx "$run/demo" --embedder tools/qsrag/embed.py qsrag \
  --weights "$run/weights.json" --graph https://example.org/people \
  --topic https://example.org/Mira --triples --top-k 5 --explain \
  'In what country was Mira born?' > "$run/explain.json"
jq '.ranking[] | select(.predicate == "<https://example.org/bornIn>")' "$run/explain.json"
```

`triples` contains the usual selection. `ranking` includes every scored
candidate, even those below the gate or outside the budget. It records
one-based rank, selection status, raw logit and sigmoid confidence.
If `truncated` is true, the trace covers only the collected neighborhood.

- `predicate_cosine` compares the input question and predicate embeddings.
- `forward[layer][head]` and `reverse[layer][head]` give the projected
  question–predicate dot product (`alignment`), full attention logit and
  normalized weight. Forward weights sum to one over outgoing edges of
  each subject. Reverse weights sum to one over incoming edges of each
  object. Each head uses these weights to combine messages into a shared
  node representation. A single neighbor always gets weight one.
- `mlp` splits the final logit into question, subject, predicate and object
  contributions for this triple's active ReLU units. They sum to the logit
  within rounding error. Removing an input can change the active units.

The [recorded trace](evidence/qsrag/mira-explain.json) shows why the
highest predicate cosine can still lose. In the last layer the two heads
assign 68.7% and 95.9% of Mira's outgoing attention to `bornIn`. The final
classifier uses the same Mira vector for all three predicates. Compared
with `occupation`, the predicate contributes +0.207 to the difference,
while the object contributes −0.798. The question and subject contributions
cancel. Against fifth place, the subject and predicate together gain
1.151499, almost exactly offset by a 1.151514 loss from the object.

The exact cutoff is sensitive to the encoder run. With `QSRAG_DEVICE=mps`
(BF16), the birthplace ranks sixth, just 0.000015 below the fifth logit.
With [CPU FP32 embeddings](evidence/qsrag/mira-cpu.json) and the same
Rust scorer and weights, it ranks fourth. The Serbia edge then ranks
sixth. Neither top-five set connects Mira to Serbia. Use the same frozen
vectors when comparing scoring changes.

In the [controlled runs](evidence/qsrag/mira-controls.json), uniform
attention leaves the birthplace sixth. Zeroing only the classifier columns
for the object's outgoing neighborhood moves it to first, but the edge
from NoviSad to Serbia drops to sixth. Both top-five sets miss a step.
On the [same 100 held-out graphs](evidence/qsrag/object-control.json)
this change raises connected answer recall at five from 22.4% to 24.3%
while shortest-path edge recall falls from 20.7% to 18.9%. At 100 the
respective changes are 71.8% to 76.4% and 69.2% to 69.3%. These are
diagnostics on one checkpoint. The default scoring function is unchanged.

To reproduce the controls, cache the demo inputs once (MPS for this run), then run the
diagnostic with temporary checkpoint copies. The last command uses
the test split and vectors from [Training](#training).

```sh
echo '["In what country was Mira born?","Mira","born In","Novi Sad","works In","Vienna","occupation","Architect","country","Serbia","river","Danube","Austria"]' \
  | tools/qsrag/embed.py > "$run/demo-vectors.json"
python3 tools/qsrag/diagnose.py "$run" > "$run/controls.json"
cargo build --release --locked --example qsrag_eval
python3 tools/qsrag/diagnose.py "$run" --evaluate target/release/examples/qsrag_eval
```

## Retrieval contract

- Supply a linked IRI with `--topic` and repeat it for more topics. The
  command does not infer a starting entity from free text. Omit `--graph`
  for the default graph. `--version` selects a retained database bookmark.
  Add `--bucket` before `qsrag` for a configured object store.
- The reader follows both outgoing and incoming edges breadth first on one
  snapshot, preserving the original RDF direction. The defaults are two
  hops and 2,048 distinct candidate triples. The cap applies **before**
  scoring, in scan order. A high-degree topic may exhaust the budget.
  Check `truncated` and increase `--max-candidates` when needed. This limits
  the count of candidates, not the byte size of individual literals.
- Each distinct question, entity or predicate text is embedded once in
  one caller batch. The demo adapter internally chunks this batch. IRI
  text uses the existing projection word splitter. Literal text uses its
  lexical value with a rendered fallback for empty strings. Blank nodes
  share a generic input text. Equal texts can share a vector while distinct
  RDF terms, language tags, datatypes and blank-node identities remain intact.
  Opaque IRIs without useful text will have weak semantic features.
- The engine accepts the existing `Embedder` interface or `--vectors FILE`
  in place of `--embedder`. Precomputed inputs must cover every prepared
  string including the question. The encoder identifier and dimensions
  must match the checkpoint. Only use a trusted local executable. It can
  see the question and graph texts. The included adapter loads a local
  model per invocation. A resident provider is preferable for repeated use.
- Use `--top-k N` for a fixed budget. The adaptive defaults use
  `--gate 0.0001 --mass 0.9 --min 50 --max 200`. Only sigmoid scores
  strictly above the gate survive. Softmax uses the remaining raw logits.
  Take the shortest prefix with cumulative mass strictly above the target,
  then clamp to the requested limits and available count. Empty input or an
  empty gated set returns no triples. Equal logits preserve candidate order.
  The gate is a local choice. The paper compares multiple thresholds.
- Independent triple ranking can return disconnected results. Neither a high score nor the
  presence of an answer entity guarantees a supporting chain.

## Rust API

`s3graph::qsrag::Model::load` accepts a reader over the exported JSON
checkpoint. Reuse this immutable model across requests. Call
`GraphDatabase::qsrag(version, &model, &request)` with an encoder registered
via `Database::with_embedder`. For an already pinned snapshot, including a
graph-specific revision, use
`model.retrieve(&snapshot.reader, &encoder, &request)`. Applications that
already have candidates can pass borrowed `Features` to `Model::logits`
and then use `Selection::select`. The CLI and Rust API require no vector
projection, graph migration or new database dependencies.

Set `Request::ranking` to `Ranking::Triples` for `--triples`
or `Ranking::Paths` for `--paths`. With precomputed features, call
`Ranking::Paths.select(&features, &logits, Selection::TopK(5))?`.
`Ranking::Hybrid` and `Ranking::LogitPaths` isolate the two changes for
the [paired experiment](#paired-path-experiment).

For diagnostics use `GraphDatabase::explain_qsrag`, `Model::explain` on a
reader, or `Model::explain_logits` for traces in input order. Each call
scores once. Only explanations retain per-edge attention, proportional
to the number of edges times layers, heads and directions. The CLI
accepts either `--explain` or `--prompt` per invocation.

The model concatenates each node vector, the question vector and a
two-component topic indicator. Each direction has its own stack of layers.
Each attention head combines a learned source, target and predicate score
with the dot product of the projected question and predicate. Per-source
softmax uses a running maximum and a weighted sum over actual edges.
Layer normalization follows concatenation of the heads. A two-layer ReLU
scorer uses the query, both bidirectional endpoints and the predicate.
The first linear transformation is factored by role to reuse per-node and
per-predicate projections. The checkpoint format `s3graph-qr-gat-1` stores
row-major matrices with contiguous head outputs. The Rust loader checks
the format, dimensions and finite values.

## Training

The optional offline tools use PyTorch. The test machine used Python 3.9,
PyTorch 2.8.0, Transformers 4.57.6, NumPy 2.0.2 and PyArrow 21.0.0.
The download script fetches about 1.45 GB of public files and verifies
[the pinned hashes](tools/qsrag/inputs.sha256). It uses
[Qwen3-Embedding-0.6B](https://huggingface.co/Qwen/Qwen3-Embedding-0.6B)
and the first training and test shards of
[RoG-WebQSP](https://huggingface.co/datasets/rmanluo/RoG-webqsp).
All encoding, training and evaluation run locally.

```sh
python3 -m venv work/qsrag-env
. work/qsrag-env/bin/activate
python3 -m pip install torch==2.8.0 transformers==4.57.6 numpy==2.0.2 pyarrow==21.0.0
run=work/qsrag
tools/qsrag/download.sh "$run"
python3 tools/qsrag/webqsp.py "$run"
python3 tools/qsrag/encode.py "$run/model" "$run" --device cpu --batch-size 128
python3 tools/qsrag/train.py "$run"
cargo run --release --locked --example qsrag_eval -- "$run" triples > "$run/rust.jsonl"
python3 tools/qsrag/evaluate.py "$run" > "$run/report.json"
cargo test --locked --test qsrag
python3 tools/qsrag/test_model.py
```

For your own domain, replace the WebQSP extraction step with separate
`train.jsonl` and `test.jsonl` files containing one object per question.
Use disjoint IDs. In this offline interchange, entity strings identify
nodes and double as encoder inputs. Supply distinct, descriptive strings
and match the RDF input recipe at inference. One example follows.

```json
{"id":"example","question":"Where was Mira born?","topics":["Mira"],"answers":["Novi Sad"],"graph":[["Mira","born In","Novi Sad"],["Mira","works In","Vienna"]]}
```

The encoder uses normalized last-token vectors with a 128-token cap.
The frozen vocabulary includes texts from both splits. Training uses only
training questions and graphs. Labels mark the union of all shortest
undirected paths for each topic and answer pair, including parallel edges.
Other edges are negatives. The trainer skips examples without a positive
edge. Binary cross-entropy, dropout 0.1, two layers of two 16-wide heads
per direction, a 32-unit classifier, AdamW at 0.001, eight epochs and seed
42 define this run. These are local choices where the paper leaves details
open. The script exports reference scores from PyTorch for independent
comparison with the Rust scorer.

## Measured pilot

On an Apple M3 the first RoG-WebQSP shards contained 175 training and
100 test questions with at most 1,500 candidate triples per graph.
This subset favors small graphs. We kept all 100 test cases, including
11 whose reference entities never occurred in their candidate graph.
Of the training graphs, 164 had a shortest path with at least one edge.
The dataset supplies topic links and candidate graphs. This experiment
isolates ranking and does not measure an end-to-end Freebase search.

The baseline ranks triples by cosine between the question and the relation
embedding. Both methods see identical candidate statements and frozen
embeddings. The matched control takes exactly as many triples as the adaptive
selector for each question. Dataset relations replace dots and underscores
with spaces, identical triples collapse and ties use sorted input order.

| Method | Mean triples | Shortest-path edge recall | Answer recall | Connected answer recall | All / some / no answers present |
| --- | ---: | ---: | ---: | ---: | ---: |
| All candidates | 936.88 | 89.0% | 88.9% | 88.9% | 88 / 1 / 11 |
| Cosine, top 100 | 98.43 | 61.4% | 82.0% | 73.0% | 82 / 0 / 18 |
| QR-GAT, top 100 | 98.43 | 69.2% | 72.3% | 71.8% | 69 / 6 / 25 |
| Cosine, matched count | 158.17 | 69.2% | 83.8% | 80.6% | 83 / 2 / 15 |
| QR-GAT, adaptive | 158.17 | 77.4% | 78.1% | 77.6% | 77 / 2 / 21 |

Each question has equal weight. Edge recall measures how many edges from
the union of shortest paths survive. Answer recall counts reference entities
present as endpoints. Connected recall also requires an undirected path from
a topic using only retained edges. Missing paths score zero. The summary
counts refer to reference coverage, not generated answer accuracy.
The small model retains more path edges but loses answer coverage at both
budgets. Keep this retriever opt-in until a larger independent evaluation.

Three release passes over 93,688 triples returned identical selections.
The middle run by median took **16.97 ms** per question at p50 and **23.78 ms**
at p95, including both selection policies. These times exclude model loading,
graph extraction, embedding, cosine computation and text generation. Peak
process RSS in that run was 310.2 MiB, including the benchmark's entire
69,009-row embedding table. The maximum absolute difference from PyTorch
was 0.00000763 across all logits. Offline vector preparation took 531 s
on MPS in BF16. The CPU training and reference export took 21 s.

[Summary](evidence/qsrag/report.json) ·
[Scores by question ID](evidence/qsrag/per-question.json) ·
[Run medians and peak RSS in bytes](evidence/qsrag/timing.json)

## Paired path experiment

We subsequently froze the model and selection policy and ran a
[holdout benchmark](evidence/qsrag/holdout/README.md) on 392 new questions
with unseen topics and candidate graphs. With five triples, connected
recall rose from 11.15% to 44.88%. On the 93 two-hop questions with one
reference, Qwen3-4B gave 29 exact answers instead of eight. Wrong answers
also rose from 11 to 31 as the model abstained less often.

### Pilot

Using the same 100 RoG-WebQSP questions as the pilot, we ran four release
processes per method in rotating order. All 93,688 QR-GAT logits matched
the original run. Each question had identical candidate and output counts
across the four methods. Adaptive selection kept 158.17 triples on average.
We refined shared-prefix scoring after seeing an initial run on these
questions, so the results are exploratory. No model weights changed.

The table gives the mean fraction of reference answers connected to a
topic through the selected edges. The last column restricts the top-five
comparison to the 52 questions whose nearest reference is two hops away.
There were 37 one-hop questions and 11 with no reachable answer.

| Ranking | Top 5 | Top 100 | Adaptive | Two hops, top 5 |
| --- | ---: | ---: | ---: | ---: |
| QR-GAT triples | 22.4% | 71.8% | 77.6% | 16.7% |
| QR-GAT paths | 36.6% | 77.1% | 81.4% | 43.3% |
| QR-GAT + cosine, triples | 39.8% | **80.9%** | 84.0% | 31.4% |
| QR-GAT + cosine, paths | **49.2%** | 80.7% | **86.0%** | **53.9%** |

At five triples the combined method improved connected recall on 40
questions and hurt it on four compared with the original. It kept 24.2%
of shortest-path edges, up from 20.7%. On the one-hop subset, combining
the two signals without grouping paths did better (63.3% versus 57.2%).
At 100 triples the two combined-signal methods were close.

| Ranking | Top 100 selection p50 | Scoring + top 100 p50 / p95 | Peak RSS |
| --- | ---: | ---: | ---: |
| QR-GAT triples | 0.017 ms | 16.45 / 23.81 ms | 308.9 MiB |
| QR-GAT paths | 0.109 ms | 16.40 / 25.24 ms | 310.0 MiB |
| QR-GAT + cosine, triples | 0.167 ms | 16.31 / 23.54 ms | 309.0 MiB |
| QR-GAT + cosine, paths | 0.240 ms | 16.81 / 23.60 ms | 311.3 MiB |

Values are medians of four per-process measurements on the M3. Timings
start with the graph and embeddings in memory and exclude generation.
RSS includes the entire vector table and all three selection budgets.
The earlier pilot's timing includes both fixed and adaptive selection.

### Did the reasoner answer correctly?

We ran local Qwen3-4B Q4_K_M through llama.cpp (b10621) on **all 31**
two-hop questions with a single distinct reference answer. Each request
contained the same question, linked topic and instruction to copy one
label from the five selected triples or return `UNKNOWN`. Generation used
temperature zero and a 48-token cap. Exact match ignores case and normalizes
whitespace. No aliases, partial credit or external judge were used.

| Five-triple input | Exact | Exact with a connecting path | Wrong | UNKNOWN |
| --- | ---: | ---: | ---: | ---: |
| QR-GAT triples | 9 | 7 | 5 | 17 |
| QR-GAT + cosine, paths | 14 | 14 | 6 | 11 |

Eight previously missed answers became correct and three previously correct
answers were lost. Two original exact answers lacked a connecting path.
The new evidence contained a path to the reference in 18 cases, and the
model answered 14 of those correctly. Connectivity is undirected and does
not prove logical entailment. This small, answerable subset excludes
missing targets and multi-answer questions. The full 100-question results
above measure retrieval only.

### Reproduce the paired runs

```sh
cargo build --release --locked --example qsrag_eval
python3 tools/qsrag/path_bench.py "$run" "$run/paired"
# Optional local answer check with llama.cpp and Qwen3-4B Q4_K_M
python3 tools/qsrag/path_answers.py "$run" "$run/paired" "$REASONER_GGUF" > "$run/answers.jsonl"
```

Choose a fresh output directory for each run. The script uses macOS
`/usr/bin/time -l` or GNU time on Linux and saves each run's selected
indices, logits and resource log there.

[Paired metrics and timing](evidence/qsrag/paths.json) ·
[Per-question retrieval scores](evidence/qsrag/path-questions.jsonl) ·
[Local model outputs](evidence/qsrag/path-answers.jsonl)

## From a question to real RDF reads

- [Household lookup on 100,000 triples](evidence/qsrag/households/README.md)
  checks name ambiguity and evidence ranking on an isolated synthetic store.
- [DBpedia plus 10,000 people named Lena](evidence/qsrag/dbpedia-people/README.md)
  follows a residence question through an indexed graph of 107 million
  distinct triples. It separates the name lookup, retrieval, model answer
  and a hand-written SPARQL reference.
