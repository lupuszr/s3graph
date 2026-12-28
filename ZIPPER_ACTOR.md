# Offline actor–critic for the RDF zipper

The [two-hop training experiment](ZIPPER_HOPS.md) tests the same architecture with 522 additional questions, intermediate rewards and a policy limited to choosing neighbors.

The optional [neural driver](src/policy/steering/neural.rs) competes with the [linear steering policy](ZIPPER_STEERING.md) for the same bounded cursor decisions. Both can abstain. Only the Rust planner and RDF reader can verify an answer or move the cursor. Existing defaults are unchanged.

## Full DBpedia experiment

**Keep the neural policy opt-in.** With the same answer evaluator (Judge), the actor used 42.3% fewer GETs and 39.0% fewer transferred bytes than linear steering. It returned four fewer exact answers. The actor intervened mainly to stop walks early. This run provides no evidence that it learned to navigate better.

We ran each of the same 150 English QALD-9 questions through six configurations on the full frozen English DBpedia index, 3,080 sections, over loopback HTTPS RustFS on the NAS. This is the previously inspected development set. The [per-question report](evidence/zipper-actor/full.json) includes score components, hashes, cursor actions, request counts and timing. In the report `steer` and `both` denote the neural runs without and with Judge, respectively. Judge predicts an answer profile used for ranking during traversal. No final answer selector was enabled.

| Policy | Recall | Precision | Macro F1 | Exact | Any hit |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline | 26.28 | 26.20 | 24.84 | 29 | 44 |
| Judge | 27.51 | 26.60 | 25.42 | 30 | 46 |
| Linear | 25.11 | 22.47 | 21.81 | 27 | 42 |
| Linear + Judge | 28.07 | 26.73 | 25.68 | 32 | 47 |
| Actor–Critic | 27.16 | 23.25 | 22.54 | 28 | 45 |
| Actor–Critic + Judge | 27.25 | 23.59 | 22.69 | 28 | 46 |

Recall, precision and F1 average per-question scores on a 0–100 scale. Exact counts matching answer sets and Any hit counts questions with at least one correct result. Compared with Linear alone, Actor–Critic gained 0.73 F1 points (paired 95% interval −2.40 to +4.02). With Judge, it changed 49 answer sets. F1 improved on eight questions and fell on eleven, averaging −2.99 points (−7.46 to +1.22). Both intervals cover zero. They use 10,000 paired bootstrap resamples without a multiple-testing correction.

### Reader cost

| Policy | GETs | MiB transferred | Mean ms | p50 ms | p90 ms | p95 ms | CPU s | Wall s | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 31,340 | 560.72 | 1,146.6 | 651.3 | 1,963.0 | 4,298.6 | 58.8 | 200.4 | 1,981.2 |
| Judge | 28,202 | 488.28 | 1,049.2 | 722.0 | 1,727.2 | 2,749.1 | 56.5 | 184.1 | 1,968.4 |
| Linear | 31,639 | 580.90 | 1,481.4 | 101.0 | 2,891.8 | 9,334.0 | 57.6 | 250.6 | 1,969.9 |
| Linear + Judge | 24,112 | 453.91 | 973.9 | 592.3 | 1,997.8 | 3,405.2 | 52.0 | 173.6 | 1,974.1 |
| Actor–Critic | 29,560 | 480.79 | 1,261.2 | 58.3 | 2,724.6 | 7,141.8 | 51.9 | 215.3 | 2,033.1 |
| Actor–Critic + Judge | 13,902 | 276.91 | 409.7 | 54.5 | 847.9 | 1,679.4 | 39.7 | 92.8 | 1,988.9 |

The mean, median and p90 cover queries from frozen E5 candidates to answers, including RDF execution. The p90 is the 135th sorted latency. Query times and traffic exclude reader setup and grading. Each reader required an additional setup GET of 1,640,266 bytes. Wall and CPU seconds and peak RSS include reader setup. RSS includes resident pages of the 1,839,973,216-byte mapped role filter. The RustFS and offline embedding processes are excluded.

Each arm ran in a fresh reader with a 64 MiB cache shared across its questions. Budgets were 64 probes, 128 exploratory reads, 8,192 GETs, 256 MiB transferred and 90 seconds per question. Verification shares the outer limits. Execution order was Judge, Baseline, Linear, Linear + Judge, Actor–Critic, Actor–Critic + Judge. There was one timed run per arm on a shared NAS, with compilation overlapping some reference runs. Timings are indicative. All 600 control queries reproduced the [earlier run](evidence/zipper-steering/full.json) in answer hashes, query hashes, GETs, physical reads and bytes. Control and neural reader SHA-256 digests were `2999e37286df0ebe47bf708c3f5ca36dbaf9485c330075373ad942b77c9209e3` and `38c6d99fedd9ca249f708c2db1fe8703fafe310f72513a00fc09b8d8efc15616`.

### Decisions on the full index

Counts show direct choices over offered candidates. The planner can still traverse the graph when the policy delegates.

| Policy | Verify | Page | Focus | Follow | Back | Stop | Delegated | Questions with an override |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Linear | 225/1670 | 0/934 | 0/746 | 8/175 | 0/17 | 103/602 | 304 | 127 |
| Linear + Judge | 46/2855 | 0/2446 | 0/692 | 34/517 | 2/88 | 43/981 | 898 | 84 |
| Actor–Critic | 172/1143 | 0/530 | 0/646 | 0/119 | 0/0 | 114/409 | 172 | 130 |
| Actor–Critic + Judge | 80/1151 | 0/750 | 0/506 | 0/184 | 0/0 | 113/409 | 265 | 125 |

With Judge the actor selected zero of 184 offered Follow actions. There was no Back opportunity. By contrast, Linear + Judge chose 34 descents and two explicit returns. Only three of the 256 Follow interventions and four of the 249 Back interventions in training improved final F1. The new networks received little positive supervision for navigation.

On the 113 questions where the neural policy chose Stop with Judge, it saved 12,081 GETs relative to Linear + Judge. The other 37 questions cost 1,871 more GETs. All eleven F1 losses were in the Stop group. Question 23 fell from 1.00 to 0.11 with 30 GETs instead of 158. Question 86 improved from zero to 1.00 with eight GETs instead of 137. This association cannot isolate the effect of Stop on the full graph. The explicit intervention below used only the local control.

### Overlap with training roots

Each cell shows F1 and exact matches in parentheses. The [offline audit](evidence/zipper-steering/overlap.json) compares explicit resources in reference queries with normalized starting entities in training and calibration. Other entities and relation templates may overlap.

| Policy | No shared root (96) | Shared root (42) | No explicit resource (12) |
| --- | ---: | ---: | ---: |
| Baseline | 29.36 (22) | 21.43 (7) | 0.62 (0) |
| Judge | 29.06 (22) | 23.90 (8) | 1.69 (0) |
| Linear | 24.45 (19) | 21.83 (8) | 0.62 (0) |
| Linear + Judge | 29.80 (23) | 23.11 (9) | 1.69 (0) |
| Actor–Critic | 24.47 (20) | 22.49 (8) | 7.25 (0) |
| Actor–Critic + Judge | 24.13 (19) | 23.81 (9) | 7.25 (0) |

## What the networks see

The [cursor](src/zipper/agent/directions/steer.rs) supplies the current legal menu. Each candidate gets a 131-value input.

| Coordinates | Source |
| --- | --- |
| 0–23 | The original steering features, including direction, budget, incumbent and relative rank |
| 24–55 | Centered question embedding |
| 56–87 | Normalized sum of visible candidate vectors and the current frame's sampled edges |
| 88–119 | Candidate vector from available predicate, named endpoint or root, and expected endpoint class |
| 120–127 | Current hidden state of the existing per-question GRU |
| 128–130 | Three pairwise dot products between projected question, neighborhood and candidate |

The encoder is the pinned multilingual E5-base model. A fixed signed hash projection maps its 768 coordinates to 32, using the same map for all channels. This projection trades information for small inputs. Each candidate combines its available centered embeddings before normalization. Class vectors come from the existing ontology domain and range table for the direction of traversal. Missing vectors contribute zero. The state covers the observed neighborhood, which can be a small part of the adjacent graph. The pilot updates its GRU on its own decisions. An early intervention can therefore see zero memory. The model receives no question ID or gold answer at inference.

The two independent networks each have 131 inputs, a 24-unit tanh layer and six action heads. A constant input supplies the hidden bias. Each has 3,294 parameters including six output biases. Together they occupy [78,204 bytes in JSON](evidence/zipper-actor/model.json). The checkpoint includes the critic for inspection. Only the actor scores live actions. Embeddings and the frozen agent weights are separate. There is no change to RDF storage, and building this observation issues no extra RDF requests.

## How the policy learns

1. Reuse the [paired training walks](examples/public_kb/policy/steer.rs) over 62,024 RDF triples. Replay an identical prefix, force one legal move, and let the existing planner finish. Compare final answer-set F1, probes and reads with the reference continuation. The additional Back trial compares staying and returning after the same descent. Its training menu includes just the measured Back action and delegation.
2. Fit the critic for 18 deterministic shuffled passes to predict the terminal reward difference from delegation. The reward is set F1 on a 0–1 scale minus up to 0.03 for probes and up to 0.02 for reads. The [rewards](evidence/zipper-steering/rewards.jsonl.gz) are byte-identical to the linear experiment. Cost penalties saturate at 64 probes and 128 training reads. They omit latency and transfer size.
3. Freeze the critic. For 24 passes, train the separate actor against the critic's estimated gains over observed actions and delegation. Delegation has logit and relative value zero. At each state we compute a softmax over this restricted menu, subtract expected utility and use entropy-regularized policy gradients with temperature 0.08. We apply the action updates sequentially. This is a one-decision offline improvement objective. It does not optimize entire new trajectories end to end.
4. At inference choose the largest temperature-scaled actor logit above the calibrated margin, otherwise delegate. There can be up to 12 interventions per question. The usual read limits, candidate validation and exits remain in force. The post-walk answer selector is disabled.

The [fit receipt](evidence/zipper-actor/fit.json) covers 268 fitting questions, 992 decision states and 5,610 paired trials. Question and neighborhood channels were nonzero in all 992 states. The GRU was nonzero in 768. On 78 separate calibration questions, margin 0.05 maximized reward among seven settings. Calibration F1 was 34.20 against 40.95 for the linear model. Training and calibration have known roots. Evaluation uses retrieved E5 candidates instead. The checkpoint was fixed before the evaluation runs.

Two local runs including replay and calibration took 47.99 and 47.61 seconds with peak RSS of 83.7 and 83.0 MiB. Both produced the same weights and reward log. The model, including its frozen inputs, was never updated from test grades.

## Local diagnostic

The [control](evidence/zipper-actor/control.json) uses 151 sections and 51,551 triples. The [diagnostic](evidence/zipper-actor/diagnostics.json) changes inference only and keeps the fitted margin. The rows below use Judge. The two sets of 150 questions come from the same benchmark. The control does not provide independent validation.

| Driver with Judge | F1 | Exact | Local reads |
| --- | ---: | ---: | ---: |
| No steering | 21.01 | 24 | 769 |
| Linear | 21.19 | 24 | 692 |
| Neural | 19.22 | 22 | 449 |
| Neural without Stop | 20.61 | 24 | 769 |
| Neural with only Stop | 18.89 | 22 | 460 |
| Neural without projected channels and their dot products | 19.52 | 22 | 735 |
| Neural without GRU state | 19.89 | 23 | 500 |

Disabling Stop recovered two exact answers and added 320 reads on this control. The original 24 scalars still include semantic signals when projected channels are masked. These are post-fit interventions on the small control, with no retuning on evaluation questions.

## Reproduction

Check the archived data offline from the repository root.

```bash
node benches/bekko/deliberation/steering.mjs --neural --check
```

Use the [same frozen inputs and environment](ZIPPER_STEERING.md#reproduce). To reproduce training and all six arms, set the following additional variables. For a replay without retraining set ACTOR_CRITIC to the absolute path of the archived evidence/zipper-actor directory.

```bash
cargo build --offline --locked --release --example public_kb
export KB="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/public_kb"
export STEERING="$PWD/evidence/zipper-steering"
export OUT=$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/actor.XXXXXXXX")
export ACTOR_CRITIC="$OUT/fit"
"$KB" "$TRAINING_WORK" fit-steering --actor-critic "$TRAIN" \
  "$PAYLOAD/model.json" "$PAYLOAD/vec" \
  "$PWD/evidence/zipper-transitions/imitation.json" \
  "$PWD/evidence/zipper-learning/all.json" "$TRAIN_NAMES" "$ACTOR_CRITIC"
bash benches/bekko/deliberation/recall.sh
```

Use a fresh output directory for each run. The reader uses loopback RustFS by default. For the disk control set DISK_CONTROL=1 and use the matching small snapshot, names, predicate and route files. Run `bash benches/bekko/deliberation/actor-control.sh` with those local inputs and a separate OUT to reproduce the masks. The replay CLI accepts either `--actor-critic PATH` or `--steering PATH`. In Rust load `ActorCritic::load` and pass a reference to `SemanticZipper::with_steering` on a predicate cursor configured with the matching question policy and learned exploration agent.
