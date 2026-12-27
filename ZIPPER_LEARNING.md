# Learning where to move and when to stop

This experiment extends the frozen [Rust movement model](ZIPPER_TRANSITIONS.md) in `public_kb`. The default database, HTTP server, RDF pages and embedding model are unchanged. Rust owns the cursor, the allowed moves, the read budget and query execution. The model chooses from the current menu and can vote on facts it has actually seen.

The [directed predicate experiment](ZIPPER_PREDICATES.md) keeps the combined model fixed and compares an auxiliary index, cosine ranking and a per-relation read allowance.

## What changed

| Arm | Active addition to the 2,451-parameter baseline | Parameters added |
| --- | --- | ---: |
| `context` | [Neighborhood features](src/policy/transition/neighborhood.rs) from the question, focus, visible predicates, endpoint examples and directional schema classes | 36 |
| `memory` | [GRU](src/policy/transition/gru.rs) with eight hidden values and a bilinear readout over available moves | 472 |
| `value` | [Two value heads](src/policy/transition/learning.rs) for the estimated return of a route or a subsequent action | 1,634 |
| `online` | Three residual scoring vectors trained with rewards from [executed walks](examples/public_kb/policy/learn.rs) | 96 |
| `all` | Context, memory and value together, with a separate policy gradient fit under those conditions | 2,238 |

The extension file stores all heads and the selected mode. Disabled weights have no effect. Every arm uses the same baseline checkpoint, fixed path policy and initial E5 candidates. The combined actor is fitted separately because its own choices change the distribution of observed states. We estimate each addition relative to the baseline and the combined effect. Six arms cannot isolate every interaction.

**Neighborhood.** The [local E5 encoder](evidence/zipper-learning/encoder.jsonl) prepared 2,080 training labels in 9.26 s and 7,326 full evaluation labels in 13.28 s. The text sources are the ontology, training observations for training, and unlabeled retrieval frontiers for evaluation. No gold answers or test SPARQL are supplied to the encoder. We center and pool existing embeddings of the focus and visible menu. Twelve values per alternative include question similarity, neighborhood similarity, endpoint similarity and availability indicators. Incoming edges use domain and outgoing edges use range as endpoint hints. Class hints do not prove an individual endpoint's type. Missing labels contribute no vector. This avoids one E5 call per node and does not compute a vector for every instance in DBpedia.

**Memory.** The hidden state starts at zero for each question. After a menu decision it consumes eight scalar features of the chosen option, including action and semantic features. The model can revisit a branch through the existing backtracking actions. We differentiate the full observed prefix and check the gradients numerically for all 472 weights. The recurrent state summarizes choices, so it can differ from the later physical cursor state if the engine cannot execute an option.

**Value.** Each available alternative gets a state-action value, including delegation and return when offered. Two 32 → 24 → 1 networks estimate terminal F1 adjusted for work. Eight input positions reserved in memory for context features stay zero in both critics to keep this arm independent. The policy adds twice the predicted value clipped to [−0.05, 1] to the frozen score. Supervision uses the best observed continuation for previously logged actions, breaking ties by fewer probes. The original traces supply a probe penalty of at most 0.05. New first-choice trials use the combined work penalty below. This is a comparison of moves at the current cursor. We did not add an independent beam of parallel cursors or a calibrated estimate of RustFS latency.

**Execution rewards.** We sample categorical moves, delegation and Bernoulli fact votes with temperature 1.5. Four executions on the same training question form one group. REINFORCE compares each return with the mean of the other three and updates only the 96 actor parameters. A new reader for each execution avoids learning from another trial's cache. Only training uses sampling and gold feedback. Inference has fixed weights.

```text
reward = answer_F1 - 0.03 * min(probes / 64, 1) - 0.02 * min(range_reads / 128, 1)
```

## Training and leakage controls

The [training graph](BEKKO_WALKS.md#what-the-model-learned-from) uses privileged starting entities from QALD-9 training. Of 408 training questions, 346 supplied walks. A split by normalized starting entity assigned 268 to fitting and excluded 78 validation questions. The 150 English test questions are a repeatedly used development benchmark. No gradients use test judgments. Training uses a smaller graph and cleaner starting entities than the full-store search. The difference matters for generalization.

The original traces predate first-direction menus. We executed 1,072 additional training walks, one per first option or delegation, and let the frozen controller finish each. The [fit](evidence/zipper-learning/fit.json) used 6,479 action preferences, including 5,100 with history, 8,779 value targets and 516 fact votes. The first-direction context vector of weights stayed zero. There was no distinguishing pairwise F1 signal there. Context can still change later decisions and fact votes.

The [actor](evidence/zipper-learning/online.jsonl.gz) and [combined](evidence/zipper-learning/all.jsonl.gz) runs executed 2,144 walks each, over two epochs. Out of 536 groups per run, only 95 and 74 respectively contained multiple F1 scores. The cost term produced distinct rewards in 349 and 200 groups including those F1 differences. This leaves many groups where only work, or nothing at all, distinguishes the sampled actions. Repeating the fit with seed 27 reproduced all five weight files and both trajectory logs byte for byte on the training host.

## Benchmark protocol

Each arm answers the same 150 questions in the same order. Scores use the local QALD answer-set grader and report macro F1 in points out of 100. Each run starts a fresh reader with 64 MiB of cache shared across its questions. All arms share the immutable role filters and exact routing directory. The existing English features are on throughout. Each question gets at most 64 probes, 128 speculative range reads, 8,192 GETs, 256 MiB of read data and a 90 s time budget. The cursor can request four exploration turns. All stops and empty outputs stay in the score.

Timing starts after initial candidate retrieval. It covers binding the question, walking, deciding and producing the answer. It excludes E5 preparation, catalog opening, loading filters and models, building the entity directory, grading and writing logs. GETs and bytes cover query reads only. A server, OS and storage cache can stay warm between arms. The first arm pays shared setup in wall time. The query timer excludes that cost in every arm.

The [paired reports](benches/bekko/deliberation/learned.mjs) retain per-question scores, hashes of answer sets, navigation traces and queries, resource counters, stop reasons and elapsed times. `calls` holds extension calls, calls with context, calls with nonzero history, critic invocations, actor calls and options with endpoint or class coverage. History can be present during a fact vote even though only menu choices read the GRU score. Intervals are 2.5th and 97.5th percentiles from 10,000 paired resamples of question IDs with seed 27. They describe sensitivity to this test set. Repeated development on these questions limits claims about unseen questions.

## Disk control

The [control](evidence/zipper-learning/control.json) uses 51,551 visible triples in 151 sections. Reversing the arm order reproduced every answer set, query hash, trace hash, grade and I/O count. The baseline reproduces the previous [imitation control](evidence/zipper-transitions/disk.json) on all 150 questions. This is a reproducibility check on a small graph.

| Arm | Exact | Macro F1 | Reviewed answers used | Range reads | Seconds forward / reverse |
| --- | ---: | ---: | ---: | ---: | ---: |
| Base | 24 | 20.37 | 7 | 859 | 0.840 / 0.674 |
| Context | 25 | 21.15 | 22 | 860 | 0.821 / 1.710 |
| Memory | 24 | 20.70 | 5 | 859 | 0.662 / 0.651 |
| Value | 24 | 20.37 | 6 | 859 | 0.574 / 0.573 |
| Online | 24 | 20.37 | 9 | 861 | 0.572 / 0.528 |
| All | 22 | 19.49 | 37 | 861 | 0.580 / 0.684 |

On this control, the combined controller displaced a planner answer with its own reviewed facts on all four F1 losses. It returned a number instead of the Yangtze (25), a year instead of a spouse (144), the source country alone for the Yenisei (181), and an incomplete instrument list (119). It corrected the Olympic gold medal count (73). These are post-hoc examples. No question-specific branches were added.

## Reusing a verified directory

[Prepared routes](src/reader/entities/prepared.rs) are disposable scratch files derived from the same pinned file-backed copy of the RDF index. The builder selects unique ranked endpoint IRIs without consulting test labels. An unknown endpoint falls back to the ordinary RDF lookup. A fresh RustFS reader checks the supplied directory digest and its snapshot fingerprint before using these entries. Only use a digest from a trusted build. Counts and page boundaries are checked during decoding. Neither a sidecar nor a new field is required in the database.

The layout is little endian with no implicit padding. The header contains eight bytes `S3ENT001`, a 32-byte snapshot fingerprint and a u32 key count. Each sorted key has a u32 byte length, UTF-8 bytes and two lists in outgoing, incoming order. A list starts with a u32 posting count. Each posting has five u32 values for segment, section, ordinal, local ID and page count. Each page stores three u32 values for its first row and the existing 48-byte pin. Loading reconstructs owned tables shared by reference across the arms.

## Reproduce

Keep [the prepared filters and routes](PREPARED_IBF.md) between runs. The commands below give each trial a fresh output directory and keep the index in a separate private directory keyed by the catalog. Set `ROUTES` to reuse an existing directory or to isolate different ranked endpoints on the same snapshot.

Verify the recorded scores, baseline hashes, individual activation counts, training rewards and frozen heads without running inference.

```sh
node benches/bekko/deliberation/check-learned.mjs
```

The original learning comparison predates the directed predicate directory. The commands disable it explicitly to reproduce those scores. Use absolute paths. Follow the [snapshot and payload setup](BEKKO_DELIBERATION.md#reproduce) and prepare a file-backed mirror of the same pinned snapshot, including the role filters. Set `PREPARED` to the snapshot directory, `PAYLOAD` to the model, vectors and grade input directory, and `PASSAGE` to the local E5 passage adapter used by the [path policy](POLICY.md). The original run prepared E5 vectors on the encoder host and transferred the resulting table and frozen checkpoints to the NAS. The NAS RustFS endpoint is loopback HTTPS. Only the query process needs read credentials.

```bash
set -eu
cargo build --release --locked --example public_kb
kb="$PWD/target/release/examples/public_kb"
base="$PWD/evidence/zipper-transitions/imitation.json"
weights="$PWD/evidence/zipper-learning"
run=$(mktemp -d "$PWD/target/learn.XXXXXXXX")
catalog=$(node -p 'require(process.argv[1]).sha256' "$PREPARED/data/pin.json")
routes=${ROUTES:-"$PWD/work/prepared/$catalog"}
mkdir -p -m 700 "$routes"
"$kb" "$PREPARED" transition-context "$PASSAGE" "$run/names.json"
"$kb" "$PREPARED" prepare-routes "$routes" --no-predicate-index
hash=$(node -p 'require(process.argv[1]).digest' "$routes/manifest.json")
"$kb" "$PREPARED" policy-replay "$PAYLOAD/model.json" "$PAYLOAD/vec" "$run/trial" \
  --arm rank --max-probes 64 --predicates --choice-only --explore backtrack \
  --on-defer inspect --tools plain --require-sections 3080 --max-gets 8192 \
  --max-bytes 268435456 --seconds 90 --entity-routes --verified-exit \
  --choose-first --exploration-reads 128 --direct-first --batch-expansion --rustfs \
  --transition-model "$base" --walk-suite "$weights" --neighborhood-vectors "$run/names.json" \
  --prepared-routes "$routes/routes.bin" --routes-sha256 "$hash" --no-predicate-index
for arm in base context memory value online all; do
  out="$run/trial/$arm"
  "$kb" "$PREPARED" grade-live "$PAYLOAD/qald-test.json" "$out/rows.jsonl" "$out/graded"
done
node benches/bekko/deliberation/learned.mjs "$run/trial" "$weights" "$routes/manifest.json" > "$run/report.json"
```

For the disk control, set `PREPARED` to its own mirror, replace 3080 with 151 and remove `--rustfs`. To check order effects use a fresh output directory, add `--reverse`, grade it and pass the directory as the last argument to `learned.mjs`. The report tool checks the exact label vector digest for these frozen experiments. Regenerating floating-point vectors on a different encoder build can require a separate comparison.

To refit, prepare [training rollouts](BEKKO_WALKS.md#reproduce), including `walks.json`, `questions.json`, schema and the training graph in `WORK`. Set `TRACES` to the training rollout JSONL and `TRAIN` to the QALD-9 training JSON.

```bash
"$kb" "$WORK" transition-context "$PASSAGE" "$run/training.json" --train "$TRACES"
"$kb" "$WORK" walk-learn "$TRAIN" "$TRACES" "$PAYLOAD/model.json" "$PAYLOAD/vec" \
  "$base" "$run/training.json" "$run/fitted" --seed 27 --epochs 2 --samples 4
```
