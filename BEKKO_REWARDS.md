# Learning when to stop an RDF walk

The original Bekko 17M model still returned the most exact answers. Training on actual continuations and charging for exploration reduced total time by 27.9% against the original and lost two exact answers. Against the new best-observed control it saved 6.5% with exactly the same 150 answer sets. The default model and the production planner are unchanged.

The [answer coverage audit](BEKKO_LOSSES.md) follows each question from seed facts through the model's menu and the planner's verification queue.

## Live QALD-9 results

All six variants ran three times in varied order against the same isolated HTTPS RustFS 1.1.0 instance. Each run started a fresh model process and a fresh s3graph reader. All had the same [frozen inputs](BEKKO.md#experiment), 150 English development questions, 1,459 anchor hits and 51,551 visible triples. This measures answer selection on a DBpedia slice. It excludes initial candidate retrieval, E5 encoding, model startup, warmup, catalog opening and grading. The evaluation questions have been used repeatedly during development.

| Choice model | Exact / 150 | Macro F1 × 100 | Total s | P95 ms | Requests to model | Fact votes | GETs | Client / model / storage MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Original 17M | 25 | 21.48 | 10.921 | 120.5 | 568 | 231 | 945 | 102.9 / 291.4 / 120.5 |
| Previous matched Choice | 24 | 21.15 | 9.861 | 120.0 | 517 | 150 | 929 | 101.2 / 300.1 / 123.3 |
| Best observed | 23 | 20.48 | 8.416 | 99.5 | 385 | 82 | 945 | 103.2 / 306.5 / 117.7 |
| Realized only | 23 | 20.48 | 8.883 | 108.1 | 406 | 109 | 944 | 114.3 / 296.9 / 120.3 |
| Cost only | 23 | 20.48 | 8.268 | 95.7 | 369 | 68 | 945 | 107.9 / 303.5 / 123.2 |
| Realized and cost | 23 | 20.48 | 7.869 | 91.0 | 352 | 48 | 945 | 108.4 / 308.1 / 123.5 |

Times are medians of the three sums of question timers, with P95 calculated per run before taking the median. The client uses peak RSS. Model and storage use peak RSS sampled about every 230 ms and can miss peaks. Each open added one 45,375-byte catalog GET. A single model request may contain multiple fact votes. The effects below use the new best-observed control, which shares the same training data and frozen voter as the other three new arms.

| Change from best observed | Total time | Calls | GETs | Different paths | Different answer sets | F1 gains / losses |
|---|---:|---:|---:|---:|---:|---:|
| Realized only | +5.5% | +21 | -1 | 41 | 1 | 0 / 0 |
| Cost only | -1.8% | -16 | +0 | 32 | 1 | 0 / 0 |
| Realized and cost | -6.5% | -33 | +0 | 45 | 0 | 0 / 0 |

All four reward variants had the same F1 for each question. The combined rule reduced model work from 653 individual decisions to 372 against the original, but logical probes changed from 9,077 to 9,087. The Rust planner keeps searching when the model delegates. Both versions made 945 query GETs. These short runs on a shared Mac do not establish a stable speed difference for small timing deltas.

## Where the speed came from

| Model | First choice was Defer / 146 | Menus offering Finish | Finish chosen | Reviews used |
|---|---:|---:|---:|---:|
| Original 17M | 4 | 60 | 25 | 13 |
| Previous matched Choice | 10 | 40 | 10 | 3 |
| Best observed | 107 | 26 | 2 | 1 |
| Realized only | 93 | 28 | 2 | 0 |
| Cost only | 124 | 21 | 1 | 0 |
| Realized and cost | 128 | 15 | 1 | 0 |

The combined model handed the first decision to the planner on 128 questions. It chose Finish once, and no reviewed fact set reached the final answer. On 119 of those first handoffs, the planner did its own lookahead. Both the original and the combined variant exhausted their RDF probe budget on 131 questions. All four newly trained models lost the same two answers compared with the original.

- For Berlin's area code, the combined model immediately delegated. The planner returned the city's area, 891.7. The original inspected three relations and finished on the area code, 030.
- For the city hosting Air China's headquarters, the combined model followed an airport edge and then delegated. It returned Beijing, China and Shunyi District. The original used a review to keep just Beijing.

[Decision traces for every question with a change in F1](evidence/bekko-rewards/behavior.json) · [Paired changes against the original](evidence/bekko-rewards/paired.json) · [Effects between variants](evidence/bekko-rewards/effects.json)

## Verification

All 18 live executions completed. Each variant reproduced its answer sets, queries and decisions in all three runs. Disk replay of all six decision logs reproduced the answers, selected and candidate queries, review flags and navigation events for every one of the 2,700 live question executions. The separate RustFS process and its 152 temporary objects were removed after verifying that the isolated bucket was empty.

[Input hashes, run order and medians](evidence/bekko-rewards/summary.json) · [All runs](evidence/bekko-rewards/runs.json) · [Per-question measurements](evidence/bekko-rewards/questions.csv.gz)

## How much could stopping change?

We collected 15,713 training and validation walks at 6,500 menus. The original model already answered 118 of these 346 questions exactly with the supplied training starts. Across all alternatives there were only **eight additional questions** where an exact answer appeared at least once. Other neighborhoods, starting points or longer walks could reveal more answers.

| Diagnostic over the original model's choices | Train | Validation |
|---|---:|---:|
| Questions | 268 | 78 |
| Same answer F1 for every tested walk | 243 | 64 |
| Every tested walk had F1 = 0 | 133 | 41 |
| At least one walk improved F1 | 9 | 6 |
| At least one alternative recovered an exact answer | 7 | 1 |
| Choosing Finish on the original route could improve F1 | 2 | 0 |
| Choosing Finish on the original route could reduce F1 | 4 | 1 |

Only 25 training questions supplied any quality preference. The price gave 267 training questions a nonzero preference, mostly by breaking ties. Some trials earned identical scores because the same verified plan survived different decisions. The scores alone do not say whether missing answers were caused by the start entity, the available subgraph, the menus or final plan selection.

| Arm | Training pairs | Questions contributing | Validation pairs | Original → fitted weighted validation loss |
|---|---:|---:|---:|---:|
| best | 298 | 25 | 50 | 1.097 → 0.811 |
| actual | 383 | 25 | 61 | 0.814 → 0.669 |
| cost | 7,121 | 267 | 2,095 | 1.105 → 0.784 |
| joint | 7,529 | 267 | 2,213 | 0.858 → 0.667 |

Collection took 511.8 s on the shared Mac, with 12,494 loopback model requests after caching repeated training prefixes. The trainer streamed the records as they became available. Its elapsed time of 397.1 s includes waiting for the collector and overlaps that run. The trainer's peak RSS was 378.5 MiB. The largest absolute logit check error before fitting was below 0.000004. Running the old scripted collector without the new option separately reproduced the previous 14,639 walks byte for byte.

[Coverage by split](evidence/bekko-rewards/coverage.json) · [Individual training trials](evidence/bekko-rewards/trials.csv.gz) · [Weights and checkpoint hashes](evidence/bekko-rewards/weights/training.json)

## How the comparison works

The [training collector](examples/public_kb/policy/continuations.rs) runs the original local Bekko 17M model on the separate [training graph](BEKKO_WALKS.md#what-the-model-learned-from) with four turns, 64 probes and the Rust planner used in evaluation. Each of 346 questions starts from one training entity supplied by the training query. Each run uses a fresh zipper. Neither the driver's decision prompts nor its fact requests contain the expected answers.

1. Record the model's own walk. At each menu it visited, execute every other offered action, including delegation. Reproduce the prefix and check the entire observation before forcing a choice. Swap the winning probability with that of the alternative to preserve the confidence margin used by the planner. A tie normally delegates. Forcing a different choice from an exact tie uses a margin of 10⁻¹².
2. Let the original model control all subsequent actions and all binary votes. Score the complete answer set after the planner runs. A review can change the answer only when the winning plan matches it. Choosing Finish does not guarantee the review will be applied. Delegating on the first turn can still trigger the planner's one automatic lookahead.
3. At the next menu, also try an immediate Finish for each eligible review and a handoff to the planner. This gives an optimistic alternative to what the model did on its own. At these additional states, the training comparison is between the model's own decision and the available stops. All variants get the same menus. No action outside the menu is generated.

The original model stays fixed during collection. We cache identical model inputs within a training question, count all logical work and never use this cache for live evaluation. This is a single round of policy improvement. It does not sample subsequent trajectories under the newly fitted weights.

### Four reward rules

For each state, compare the original move with each tested alternative. The [reward function](benches/bekko/fit/rewards.mjs) uses the following rules. F1 is on a 0–1 scale.

| Arm | Continuation | Reward |
|---|---|---|
| best | Best observed result across the natural continuation and next-turn stops | F1 |
| actual | Natural continuation only | F1 |
| cost | Best observed result after deducting cost from each completion | F1 − cost |
| joint | Natural continuation only | F1 − cost |

The price is 0.001 per action decision or individual fact vote and 0.0001 per logical RDF probe. For example, one more action, three fact votes and ten additional probes cost 0.005 F1. These experimental prices express a preference for less work. Actual elapsed time and physical GETs are measured separately. Shared prefix costs cancel. This objective permits a small loss in F1 in return for less work.

The [trainer](benches/bekko/fit/reward-fit.mjs) weights each preference by the absolute reward difference, drops ties within 10⁻¹² and normalizes weights to mean one per split and arm. The model sees the full menu once per state. Only the 256 weights of the Choice layer change. We check the exposed features against the original ONNX logits and verify exported checkpoints with the unchanged Noul and Score outputs. The trainer uses the [previous optimizer](BEKKO_FIT.md#training) and selects by weighted validation loss on a fixed split of 268 training and 78 validation questions. Because the reward changes which comparisons are tied, the number of training pairs differs. Use the final answers on the same questions for comparison across objectives.

The matched control is the previous balanced Choice layer with the original binary voter. Its training data used scripted exploration, accepted all facts by default and reweighted action families. The four new arms isolate the two reward changes from each other. Comparing them to the previous control also changes the states used for training.

## Reproduce

Use the frozen evaluation directory `D` and the separate prepared training directory `work` from [the executed walk benchmark](BEKKO_WALKS.md#reproduce). Include the local interleaved filters in `D/filters`. The training graph and evaluation slice share no reader cache. From the repository root, the recorded decisions support replay without installing any model.

```bash
cargo build --locked --release --example public_kb
bash benches/bekko/fit/replay.sh --rewards "$D" replay-rewards
```

For a new fit, follow the [runtime setup](BEKKO_FIT.md#reproduce) with Node.js 24. In a separate shell start the original model on an unused loopback port.

```bash
node "$runtime/serve.mjs" "$runtime" "$runtime/17" 18171
```

With absolute paths to the training and evaluation directories, collect and fit all four arms. Use fresh output paths. The trainer reads the previous split IDs to prevent reassignment. The test question text file is used only to screen for overlap.

```bash
bin="$PWD/target/release/examples/public_kb"
fit=benches/bekko/fit
node --test "$fit"/*.test.mjs
"$bin" "$work" trace-rollouts "$PWD/evidence/policy/model.json" "$D/vec" policy.jsonl \
  --bekko-17m 127.0.0.1:18171
node "$fit/reward-fit.mjs" "$runtime" "$work/policy.jsonl" "$D/english.json" \
  evidence/bekko-walks/training.json "$work/rewards"
```

For a live derivative, choose `best`, `actual`, `cost` or `joint`. Use the freshly fitted directory or the saved weights under `evidence/bekko-rewards/weights`. Start each run with a fresh adapter and reader. The [original](BEKKO_FIT.md#reproduce) needs no digest. The matched control uses `evidence/bekko-walks/matched/heads.json` with `choice`.

```bash
arm=joint
digest=$(node "$fit/export.mjs" "$runtime/17" "$work/rewards/$arm.json" choice)
node "$runtime/serve.mjs" "$runtime" "$runtime/17" 18172 "$digest"
```

In a second shell, use the [isolated local RustFS setup](ANSWER_COST.md#reproduce) and a new output name per run. Omit `--rustfs` for a disk check.

```bash
out=live-joint-1
"$bin" "$D" policy-replay "$PWD/evidence/policy/model.json" vec "$out" \
  --arm rank --max-probes 64 --predicates --choice-only --explore backtrack \
  --on-defer inspect --tools plain --bekko-17m 127.0.0.1:18172 --rustfs
"$bin" "$D" grade-live qald-test.json "$out/rows.jsonl" "$out/graded"
```
