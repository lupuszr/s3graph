# Training the zipper to follow RDF edges

**Keep the existing defaults.** The best exploratory setting let the neural actor select a neighbor or delegate. The planner kept control of verification, backtracking and stopping. With the same answer evaluator, it gave 34 exact answer sets on 150 English QALD-9 questions, compared with 30 for delegation, 32 for linear steering and 28 for the [previous actor](ZIPPER_ACTOR.md). The gain over delegation was small and the tail was slower. Giving the new network control over all six decisions hurt quality substantially.

## Full English DBpedia on RustFS

The [per-question results](evidence/zipper-hops/full.json) cover 1,950 executions over 3,080 sections on the existing NAS snapshot. All 13 configurations used the same frozen executable, catalog, questions, E5 candidates, route and predicate indexes, learned exploration agent, 64 probes, 128 exploration reads, 8,192 GETs, 256 MiB transfer ceiling and 90 seconds per question. The reader used loopback HTTPS RustFS. Only the training command and a default empty first-hop observation hook changed in Rust. The frozen executable can read the two new checkpoints directly. Repeating the old configurations reproduced all 450 answer hashes, selected queries, GET counts and transfer sizes. Each question contributes equally to macro F1, precision and recall on a 0–100 scale. Exact counts equal answer sets using the local grader.

| Policy | Macro F1 | Exact | Recall | Precision | Follow | Back | Verify | Stop |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Linear + Judge | 25.68 | 32 | 28.07 | 26.73 | 34 | 2 | 46 | 43 |
| Previous Actor | 22.54 | 28 | 27.16 | 23.25 | 0 | 0 | 172 | 114 |
| Previous Actor + Judge | 22.69 | 28 | 27.25 | 23.59 | 0 | 0 | 80 | 113 |
| Terminal, calibrated | 24.84 | 29 | 26.28 | 26.20 | 0 | 0 | 0 | 0 |
| Guided, calibrated | 24.84 | 29 | 26.28 | 26.20 | 0 | 0 | 0 | 0 |
| Terminal, calibrated + Judge | 25.42 | 30 | 27.51 | 26.60 | 0 | 0 | 0 | 0 |
| Guided, calibrated + Judge | 25.42 | 30 | 27.51 | 26.60 | 0 | 0 | 0 | 0 |
| Terminal, 0.05 | 14.95 | 19 | 19.51 | 16.15 | 51 | 14 | 60 | 80 |
| Guided, 0.05 | 15.38 | 19 | 19.72 | 16.45 | 79 | 30 | 66 | 70 |
| Terminal, 0.05 + Judge | 11.86 | 14 | 18.02 | 11.85 | 29 | 13 | 161 | 88 |
| Guided, 0.05 + Judge | 13.43 | 16 | 19.49 | 14.52 | 54 | 20 | 155 | 83 |
| Terminal, Follow only + Judge | 26.14 | 34 | 28.83 | 26.89 | 155 | 0 | 0 | 0 |
| Guided, Follow only + Judge | 26.02 | 33 | 28.16 | 26.78 | 203 | 0 | 0 | 0 |

The last four columns count actions selected by the actor or linear driver. Delegation allows the regular planner to continue exploring. Judge is the unchanged answer-profile evaluator. It participates in ranking during traversal.

### Reader cost

| Policy | GETs | MiB | Mean ms | p50 ms | p90 ms | CPU s | Wall s | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Linear + Judge | 24,112 | 453.9 | 835.0 | 576.2 | 1715.1 | 52.44 | 154.20 | 1961.9 |
| Previous Actor | 29,560 | 480.8 | 657.3 | 53.7 | 1705.6 | 49.68 | 126.70 | 1999.2 |
| Previous Actor + Judge | 13,902 | 276.9 | 416.1 | 60.5 | 913.6 | 39.92 | 88.72 | 1988.8 |
| Terminal, calibrated | 31,340 | 560.7 | 1029.1 | 619.1 | 1518.3 | 57.23 | 178.75 | 1941.9 |
| Guided, calibrated | 31,340 | 560.7 | 1137.7 | 617.4 | 1671.8 | 59.04 | 197.25 | 1979.3 |
| Terminal, calibrated + Judge | 28,202 | 488.3 | 829.2 | 592.6 | 1357.4 | 54.84 | 150.77 | 1995.7 |
| Guided, calibrated + Judge | 28,202 | 488.3 | 816.3 | 567.4 | 1215.1 | 53.79 | 149.42 | 1995.9 |
| Terminal, 0.05 | 25,908 | 461.0 | 1265.8 | 440.1 | 3837.0 | 49.68 | 215.25 | 1985.0 |
| Guided, 0.05 | 27,694 | 480.4 | 1300.8 | 679.3 | 3190.2 | 55.20 | 222.81 | 1981.2 |
| Terminal, 0.05 + Judge | 28,912 | 457.2 | 1117.4 | 377.0 | 2017.6 | 51.76 | 192.43 | 1984.7 |
| Guided, 0.05 + Judge | 31,463 | 495.9 | 937.3 | 469.6 | 2254.1 | 53.86 | 169.88 | 1986.8 |
| Terminal, Follow only + Judge | 27,863 | 532.0 | 1392.2 | 844.4 | 3639.8 | 55.83 | 237.76 | 1977.6 |
| Guided, Follow only + Judge | 27,931 | 558.8 | 1322.3 | 955.3 | 2395.9 | 56.98 | 223.48 | 1996.0 |

Requests, transfer and latencies cover the 150 questions after setup. The report lists setup separately. CPU, wall time and peak RSS cover the complete s3graph replay process, including setup, excluding the separate grader, RustFS service and model preparation. The reader has a 64 MiB cache plus the separate index and filters. Replays ran serially in fresh processes on a shared NAS. Each configuration ran once without flushing OS or service caches. Timing differences can include cache and load effects.

### Which decisions helped?

The terminal-reward actor at the old margin chose Follow 155 times across 99 questions when restricted to that action. Relative to the calibrated planner with Judge, F1 rose on six questions and fell on two. The mean change was +0.72 points with a paired 95% bootstrap interval of −1.63 to +3.09. Relative to the previous actor with Judge, the mean change was +3.45 points (−1.04 to +8.15). The corresponding guided model chose Follow 203 times on 121 questions and scored 26.02, just below 26.14. Both gains over delegation are uncertain. The intervals use 10,000 paired resamples of questions with seed 27 and no multiple-comparison correction.

The four newly exact results versus delegation were Q23, Q122, Q181 and Q119. All four selected queries used a single RDF edge, respectively publisher, spouse, country and instrument. On the 50 single-pattern reference questions terminal Follow-only improved F1 from 52.73 to 57.32. On the 96 remaining SELECTs, which include more than just path queries, F1 fell from 12.26 to 10.99. All four ASK questions still missed. The experiment shows a change in navigation and some better direct answers. It leaves improved multi-hop reasoning unproven.

With all heads active under Judge, the terminal actor had 27 F1 losses against the previous actor. It chose Follow on only one of these questions and Verify on 23. Training changed the shared hidden layer and all six heads. The local ablations below isolate which controls matter on the smaller snapshot.

**Cost trade-off.** Against the calibrated terminal run with Judge, Follow-only saved 339 GETs but transferred 43.8 MiB more. Its p90 rose from 1.36 to 3.64 seconds. Against the previous neural driver with Judge it used roughly twice the GETs. This result does not support enabling the new policy by default.

The same QALD-9 set has been examined repeatedly. It is a development benchmark. The [post-hoc overlap audit](evidence/zipper-steering/overlap.json) found 42 questions with an explicit resource matching an original training or calibration root, 96 with other explicit resources and 12 with none. The split does not measure all possible neighbor overlap. The full report groups questions by this audit and by reference query shape. No test reference was supplied to the actor during training or replay. English prompt texts are used for duplicate exclusion.

In the JSON, previous and previous_judge are the old actor, linear_judge is the linear reference, steer and both are terminal calibration, and guided and guided_judge are guided calibration. The fixed and teacher pairs reuse the terminal and guided networks at the previous margin. The two follow_only rows use that same margin with only the Follow head enabled. The per-question field selectedQuery preserves generated plans for Follow-only score changes against delegation. A null step delegates. The arrays of offers follow Verify, Page, Focus, Back, Stop and Follow order.

## Training experiment

The [generator](examples/public_kb/policy/hops.rs) builds two-step paths from 62,024 unique triples in the pinned training graph. It starts from the 268 fitting questions and leaves the 78 calibration questions unchanged. For each distinct fitting root it enumerates pairs of directed predicates, unions all bindings across at most two intermediate resources, and keeps answer sets of one to five resources. It rejects a whole path if even one answer is the root or a direct neighbor in either direction, or a calibration root occurs as an intermediate or an answer. A route is labeled useful only for intermediate nodes that actually have the second edge. These guarantees apply to this finite training graph. The source collection is bounded and can miss real-world edges.

The generator renders questions from the IRI labels and the two directions. It sorts by a deterministic digest, keeps up to three distinct first steps per root and removes duplicate prompts, including normalized matches to English evaluation texts. It uses no test answers or reference queries. The newly generated questions are synthetic and some are linguistically awkward. The 522 questions cover 209 roots and 466 distinct pairs of directed predicates. Of the paths, 204 go forward twice, 154 forward then inverse, 102 inverse then forward and 62 inverse twice. The original seed and E5 ordering of distractors stay in place. The actor never sees the correct edge, the reference path or the answer as an input label.

Both runs used the same frozen multilingual E5 query embeddings. The [training driver](examples/public_kb/policy/steer.rs) intervenes on legal moves, reruns each prefix and compares the resulting answer with ordinary scheduling. For the new questions it adds the first two states offering Follow to the original first, middle and last sampling rule. Original interventions remain byte-identical. Each new run covers 790 fitting questions, 78 for calibration, 28,783 walks, 4,117 decision states and 26,681 interventions. The added examples account for 79% of all interventions, so this is a large change to the mix of training data.

| Variant | Signal for training |
| --- | --- |
| Terminal | Change in final set F1 minus the original probe and read penalties |
| Guided | Same signal plus half the remaining F1 gap after a correct first hop, only when the intervention leaves F1 equal or higher |

The [first-hop observer](src/policy/steering.rs) lets the trainer match the offered predicate, direction and exact RDF neighbor. It has a default empty implementation. It never injects actions. The guided variant added credit to 444 training decisions. Both fits used the same samples, including subsequent automatic planner decisions. Their two saved models and reward logs each reproduced byte for byte in a second fit using the cached query vectors.

The [architecture](src/policy/steering/neural.rs) stays fixed. Both Actor and Critic use 131 scalar inputs including a constant, one 24-unit tanh layer and six linear heads. For a given candidate the network evaluates the head corresponding to its action type. Each network has 3,144 input weights, 144 head weights and six output biases. Together they have 6,588 parameters. Scoring uses only the 3,294 actor parameters, 12.87 KiB of f32 values. The serialized checkpoint also includes the critic and metadata. The upstream encoders and GRU remain frozen.

### Why calibration matters

On the 78 calibration questions both new fits chose a margin of 2.0. The actor clips its score at 2.0 and requires a strict improvement over the margin, so this forces delegation for every decision. At the previous model's margin of 0.05, calibration macro F1 fell to 17.20 for terminal training and 12.95 for guided training. Delegation scored 26.11. We kept the selected checkpoints intact and separately evaluated both at the old margin. Changing the margin never changes the learned parameters.

## What happened after a correct step

| Forced Follow in training | Decisions | Improved F1 | Lower F1 | Tied |
| --- | ---: | ---: | ---: | ---: |
| Original training questions | 256 | 3 | 4 | 249 |
| Added two-hop questions | 1,946 | 99 | 395 | 1,452 |
| Subset on the correct route | 964 | 51 | 344 | 569 |

The [paired audit](evidence/zipper-hops/diagnostic/summary.json) replays the 964 on-route moves from 414 questions. A single question may offer the same edge at multiple turns. It compares each forced move with delegation at that turn. There were 344 losses on 134 distinct questions, including 341 cases where delegation answered exactly. In 314 losses the forced walk returned to a parent. The delegation query mentioned both target predicate IRIs in all 344 cases. The forced query retained both in just 14. This last diagnostic tests IRI presence only.

One example starts in Heraklion and asks for entities with its country as their hometown. Delegation verified a join through Greece. Forcing Follow also reached Greece and exposed the expected edge. The pilot then went back, and the selected query used Heraklion directly as the hometown, dropping the country constraint.

| Same legal first-hop decisions | Better than delegation | Worse | Originally lost cases now exact |
| --- | ---: | ---: | ---: |
| 64 probes | 51 | 344 | 0 |
| 128 probes | 39 | 336 | 0 |
| 64 probes, backtracking disabled | 158 | 198 | 148 |

The last row restores exact answers on 58 distinct questions across those 148 decisions. The unforced outcomes were unchanged in all 964 comparisons at the same budget. Disabling backtracking also changes the later action menus. This training-only intervention does not justify removing Back from the planner.

### Local control

The [control](evidence/zipper-hops/control.json) uses a 151-section local graph of 51,551 triples. The [head ablations](evidence/zipper-hops/masks.json) hold Judge and the previous margin fixed and suppress individual actor heads. Scheduler actions stay available through delegation. Each cell is local macro F1 on the same 150 English questions.

| Enabled actor decisions | Terminal | Guided |
| --- | ---: | ---: |
| All six | 8.90 | 11.17 |
| All except Follow | 9.57 | 11.07 |
| All except Verify | 18.57 | 20.39 |
| All except Stop | 10.38 | 11.71 |
| Only Follow | 21.23 | 21.23 |
| Delegate everything | 21.01 | 21.01 |

Disabling Verify helped most among the single-head exclusions. A decision changes the subsequent walk, so these changes are not additive. We included the Follow-only diagnostic on the full snapshot after inspecting the local results. It is exploratory and uses the same 150 questions. No threshold or model was selected using the full-snapshot score.

## Offline attention experiment

The [independent Follow and Verify training guide](benches/bekko/attention/README.md) describes the optional attention models, training-only export, GPU preflight and Rust replay. The measurements above predate these models.

## Reproduce

Use the [frozen training and evaluation inputs](ZIPPER_STEERING.md#reproduce). Set TRAINING_WORK to the prepared training directory and QUERY to an executable local E5 query encoder matching the model ID in questions.json. The training command accepts a previously exported paths.json in place of the encoder and validates coverage, dimensions and model identity. The exact E5 model was intfloat/multilingual-e5-base at revision d128750597153bb5987e10b1c3493a34e5a4502a with retrieval prefixes, 512-token truncation, mean pooling, L2 normalization and fp16 inference.

```bash
cargo build --offline --locked --release --example public_kb
export KB="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/public_kb"
export STEERING="$PWD/evidence/zipper-steering"
export ACTOR_CRITIC="$PWD/evidence/zipper-actor"
export HOPS=$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/hops.XXXXXXXX")
train=("$TRAIN" "$PAYLOAD/model.json" "$PAYLOAD/vec"
       "$PWD/evidence/zipper-transitions/imitation.json"
       "$PWD/evidence/zipper-learning/all.json" "$TRAIN_NAMES")
fit=("$KB" "$TRAINING_WORK" fit-steering --actor-critic)
"${fit[@]}" --multi-hop-query "$QUERY" "${train[@]}" "$HOPS/fit"
"${fit[@]}" --multi-hop-query "$HOPS/fit/paths.json" --hop-guidance "${train[@]}" "$HOPS/guided"
"${fit[@]}" --multi-hop-query "$HOPS/fit/paths.json" --audit-hops "${train[@]}" "$HOPS/diagnostic"
node benches/bekko/deliberation/hops-audit.mjs "$HOPS"
bash benches/bekko/deliberation/recall.sh
```

For inference alone, set HOPS to the absolute path of evidence/zipper-hops. Use a fresh OUT directory per run. The default benchmark requires the prepared full index over loopback RustFS. For the local graph switch to its matching inputs and set DISK_CONTROL=1. Add HOPS_ABLATE=1 on disk for the eight additional diagnostic runs. The report script checks reference hashes against the frozen experiment and expects identical input snapshots. The stored reports can be checked offline with Node.js.

```bash
node benches/bekko/deliberation/hops.mjs --check
node benches/bekko/deliberation/hops-audit.mjs --check
node benches/bekko/deliberation/hops-mask.mjs --check
```
