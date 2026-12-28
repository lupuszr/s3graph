# Learning when to change a zipper walk

The [neural actor–critic comparison](ZIPPER_ACTOR.md) uses the same paired trials and adds semantic vectors and GRU state to the cursor driver.

This opt-in Rust policy learns the change in final answer quality and work from one alternative cursor operation. It extends the [existing controller](ZIPPER_LEARNING.md), which already sees a short menu of actions. The [answer profile](ZIPPER_RECALL.md) can independently influence proposal ranks. The [post-walk selector](ZIPPER_SELECTOR.md) is off in every arm.

## Full DBpedia through RustFS

**Keep steering opt-in.** Steering with Judge made 23.1% fewer GETs than Baseline and 14.5% fewer than Judge. It returned two more exact answers than Judge. Judge alone had the lowest p90 and mean latency. The observed F1 gain is too small to establish a reliable improvement.

We scored the same 150 English QALD-9 questions four times, once per configuration. Baseline is the existing planner. Judge adds a [learned answer profile](ZIPPER_RECALL.md) while ranking candidates. Steering chooses cursor operations during the walk. The two can be enabled independently. The earlier final selector stays off. [Per-question scores, hashes, moves and costs](evidence/zipper-steering/full.json)

| Policy | Recall | Precision | Macro F1 | Exact | Any hit |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline | 26.28 | 26.20 | 24.84 | 29 | 44 |
| Judge | 27.51 | 26.60 | 25.42 | 30 | 46 |
| Steering | 25.11 | 22.47 | 21.81 | 27 | 42 |
| Steering + Judge | 28.07 | 26.73 | 25.68 | 32 | 47 |

Recall, precision and F1 are per-question averages on a 0–100 scale. Exact counts matching answer sets. Any hit requires at least one correct binding. The local grader includes partial and empty results. These are development measurements on a repeatedly used split. They do not establish transfer to other domains.

Adding Steering to Judge changed 24 answer sets. F1 improved for five questions and fell for three. The mean difference was +0.25 points (−1.96 to +2.63). Against Baseline, the combination gained 0.83 points (−2.05 to +3.70). Steering alone lost 3.04 points (−7.56 to +1.07). We resampled paired question differences 10,000 times with seed 27 for the 95% intervals, without a multiple-testing adjustment.

### Timing and I/O

| Policy | GETs | MiB transferred | Mean ms | p50 ms | p90 ms | p95 ms | CPU s | Wall s | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 31,340 | 560.72 | 936.3 | 548.4 | 1,930.2 | 2,777.9 | 56.5 | 169.8 | 1,951.0 |
| Judge | 28,202 | 488.28 | 861.3 | 570.5 | 1,574.1 | 2,585.3 | 54.0 | 156.6 | 1,967.2 |
| Steering | 31,639 | 580.90 | 1,961.8 | 114.5 | 4,488.7 | 10,424.8 | 56.3 | 323.8 | 1,994.1 |
| Steering + Judge | 24,112 | 453.91 | 939.3 | 644.5 | 1,796.6 | 3,340.6 | 50.8 | 167.5 | 1,989.1 |

Each question starts with prepared E5 candidates. The p50 is the midpoint of the two central values. The p90 and p95 are the 135th and 143rd sorted latencies out of 150. GETs, bytes and question times exclude setup and grading. Setup added one GET of 1,640,266 bytes per reader. Wall time, CPU and peak RSS cover the reader process including initialization and logging. RSS includes resident pages of the 1,839,973,216-byte mapped filter and excludes the separate RustFS and offline E5 processes.

Steering finished faster than Baseline for 95 questions. Its slowest 15 questions accounted for 74.7% of its query time. On those same questions it made 22,694 GETs versus 10,616 for Baseline, selecting 114 of its 225 explicit verifications. Only one of the 15 gained F1. On question 24 about the number of Chinese emperors, Steering chose Verify 12 times and reached the 8,192 GET ceiling in 24.65 seconds. Baseline took 131 GETs and 1.18 seconds. Both scored zero. A verification can require many remote reads even with the exploration budget intact.

### What did the policy choose?

Counts show chosen operations divided by offered candidates. Delegation leaves the planner in charge of a decision.

| Policy | Verify | Page | Focus | Follow | Back | Stop | Delegated | Questions with an override |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Steering | 225/1670 | 0/934 | 0/746 | 8/175 | 0/17 | 103/602 | 304 | 127 |
| Steering + Judge | 46/2855 | 0/2446 | 0/692 | 34/517 | 2/88 | 43/981 | 898 | 84 |

With Judge, the model chose to stop on 43 questions instead of 103, requested fewer explicit verifications and entered more child frames. The slowest 15 took 43.0% of the combined query time. On question 23 a verification and a descent accompanied an improvement from 0.67 to 1.00 F1. On question 27 an early stop left the answer incomplete and F1 fell from 1.00 to 0.35. Only two explicit returns were selected. These traces cannot establish a separate benefit for backtracking. The regular scheduler can still open foci and read pages when the model delegates.

### Generalization check

Each cell gives macro F1 and the number of exact matches in parentheses. We grouped questions by whether an explicit resource in the reference SPARQL matches a fitting or calibration root. The [audit](evidence/zipper-steering/overlap.json) runs outside inference. It cannot establish that other nodes or predicates were unseen.

| Policy | No shared root (96) | Shared root (42) | No explicit resource (12) |
| --- | ---: | ---: | ---: |
| Baseline | 29.36 (22) | 21.43 (7) | 0.62 (0) |
| Judge | 29.06 (22) | 23.90 (8) | 1.69 (0) |
| Steering | 24.45 (19) | 21.83 (8) | 0.62 (0) |
| Steering + Judge | 29.80 (23) | 23.11 (9) | 1.69 (0) |

### Run conditions

The NAS reader used loopback HTTPS RustFS and the complete stored English DBpedia index with 3,080 sections. A bounded walk can access any section. Each configuration starts a new reader, processes questions in the same order, and shares a 64 MiB RDF cache across questions. Per-question limits are 64 probes, 128 exploratory reads, 8,192 GETs, 256 MiB read and 90 seconds. The 128-read limit applies to exploration. Verification remains subject to the outer limits.

The two controls ran with the previous reader build, followed by the two steering arms with the six-head build. A stale five-head build rejected the model before answering any question and contributed no data. The report checks that the controls reproduce every question ID, answer hash, query hash, GET count, read count and transfer size from the [previous single walks](evidence/zipper-selector/full.json). The two builds used the same frozen inputs. Differences in system load and storage caches can affect latencies in this single sequential run.

## One decision at a time

The [cursor](src/zipper/agent/directions/steer.rs) offers only operations that are available on its current snapshot. The policy can intervene at up to 12 checkpoints per question. Pending inventory, staged answers, ordinary direct-first verification and existing verified exits take priority. A low predicted gain delegates that turn to the existing planner. All actions use the same time, depth, probe, memory and read limits.

| Action | What Rust does |
| --- | --- |
| Verify | Try one of up to three queued, unsplit RDF proposals. A valid result can displace the incumbent. Normal validation still applies. |
| Page | Read one of the three highest priority pending directed predicate pages. Ordinary proposal generation consumes the result. |
| Focus | Open one of two queued, previously unseen foci when the interactive pilot is inactive. |
| Follow | Enter a child frame through one of two observed edges with an eligible named endpoint. |
| Back | Release the child frame and resume the parent with the remaining budget. |
| Stop | End the walk with an existing verified answer. The model cannot emit an RDF binding. |

The [model](src/policy/steering.rs) has a separate linear score for each action family and 24 numeric features per candidate. The features cover search progress, incumbent score and cardinality, centered E5 predicate similarity, path direction and length, shared roots, current frontier priority and the frozen path model. It receives no question ID, raw IRI ID, reference SPARQL or answer label. Existing planner features, including English heuristics, remain fixed across the comparison. This is a learned adjustment to a planner. It does not replace the planner or train E5.

## How training works

The [training runner](examples/public_kb/policy/steer.rs) uses a 62,024-triple graph built from DBpedia neighborhoods for the QALD-9 training partition. The known root comes from each training query. The initial hits include one seed and up to nine same-root distractors ordered by predicate cosine. The full evaluation instead starts at frozen E5 retrieval candidates. A training walk has a much easier starting point.

1. Run a reference walk with no intervention. Record the legal moves it encounters.
2. Replay the first, middle and last distinct eligible checkpoints. Try each available move once with the same reader initialization, frozen controller and preceding choices. Verify that the menus and features through the intervention agree. Delegate the remainder of the walk to the old controller.
3. The original pilot rarely enters child frames. For coverage, also force the first eligible descent and compare a return with an ordinary continuation from the same child. This step uses only legal observed edges.
4. Grade each completed training walk. Fit a score for the difference between the alternative and the reference using ridge regression with penalty 2. At inference, pick the highest gain strictly above the calibrated margin. The gain is in reward units.

```text
reward = set_F1 - 0.03 × min(probes / 64, 1) - 0.02 × min(range_reads / 128, 1)
gain   = reward(after intervention) - reward(reference)
```

Set F1 is on a 0–1 scale. The work terms use local training reads, so they approximate the cost of a remote walk. The paired comparisons estimate one intervention at a time. Several interventions in sequence can lead to states missing from the training traces.

### Training evidence

There were 6,669 completed walks across fitting and calibration, 992 decision states and 5,610 paired comparisons. In 832 comparisons the final F1 changed. The [reward log](evidence/zipper-steering/rewards.jsonl.gz) records both outcomes and the action features. Two fits produced identical logs, [training receipts](evidence/zipper-steering/fit.json) and [model files](evidence/zipper-steering/model.json). The additional JSON checkpoint occupies 2,920 bytes for 144 coefficients, encoder identity, format version and margin. The embedding tables and existing models are separate.

| Action | Trials | Higher F1 | Lower F1 | Higher reward including work |
| --- | ---: | ---: | ---: | ---: |
| Verify | 1,975 | 91 | 528 | 118 |
| Page | 1,465 | 1 | 0 | 55 |
| Focus | 993 | 16 | 31 | 89 |
| Follow | 256 | 3 | 4 | 40 |
| Back | 249 | 4 | 0 | 48 |
| Stop | 672 | 89 | 65 | 611 |

These counts describe interventions in training. A large number of useful stops can teach the policy to stop too soon under harder retrieval conditions.

### Evaluation boundaries

The 268 fitting questions and 78 calibration questions have disjoint normalized training roots. Among seven margins (0, 0.005, 0.01, 0.025, 0.05, 0.10 and 2), the largest total calibration reward was at 0.05. On those 78 questions this produced 40.95 F1 versus 26.11 with delegation forced. These calibration numbers participated in model selection.

The [overlap audit](evidence/zipper-steering/overlap.json) parses the 150 English test references in a separate command. None of the normalized test texts occurs in training. In 42 queries an explicit DBpedia resource matches a normalized fitting or calibration root, 96 contain resources with no such match and 12 have no explicit resource. This test checks root overlap only. Shared relations, other entities, templates and repeated development on QALD-9 can still bias results. An independent domain evaluation is outstanding.

The [disk control](evidence/zipper-steering/control.json) uses 51,551 triples in 151 sections. Baseline scored 19.49 F1 with 769 local reads. Steering alone scored 17.42 with 522 reads. Judge scored 21.01 with 769 reads and the combination scored 21.19 with 692 reads. A scripted regression also verifies entry into a child followed by a return to its parent.

### Which actions matter on the disk control?

The [post-fit diagnostic](evidence/zipper-steering/heads.json) masks individual heads at inference, keeping the trained 0.05 margin fixed. With the stop head disabled, the policy made 248 verification choices, 24 descents and one return in the plain arm. Fourteen final answer sets changed. None of these changes affected F1. The stop-only arm lost 2.35 points relative to Baseline. These observations describe the small control.

| Active steering heads | Plain F1 | Local reads | With Judge F1 | Local reads with Judge |
| --- | ---: | ---: | ---: | ---: |
| None | 19.49 | 769 | 21.01 | 769 |
| Stop only | 17.13 | 479 | 19.50 | 676 |
| All except Stop | 19.49 | 746 | 21.01 | 776 |
| All six | 17.42 | 522 | 21.19 | 692 |

Use `bash benches/bekko/deliberation/steering-control.sh` with the control inputs and a fresh `OUT` directory. The script uses the archived weights and verifies the control answers and reads.

## Reproduce

Verify the archived reports, rewards, baseline hashes and input costs locally.

```bash
node benches/bekko/deliberation/steering.mjs --check
```

Prepare the [training graph](BEKKO_WALKS.md#reproduce), [neighborhood embeddings](ZIPPER_LEARNING.md#reproduce) and [reader inputs](ZIPPER_RECALL.md#reproduce). The wider anchor pool is unnecessary here. Use absolute paths. Set `TRAINING_WORK` to the output of `trace-prepare`, `TRAIN` to the original training questions, `TRAIN_NAMES` to the training label vectors, and `NAMES` to the matching evaluation vectors. Set `PREPARED`, `PAYLOAD` and `ROUTES` as for the recall experiment.

```bash
cargo build --locked --release --example public_kb
kb="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/public_kb"
out=$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/steering.XXXXXXXX")
"$kb" "$TRAINING_WORK" fit-steering "$TRAIN" "$PAYLOAD/model.json" "$PAYLOAD/vec" \
  "$PWD/evidence/zipper-transitions/imitation.json" "$PWD/evidence/zipper-learning/all.json" \
  "$TRAIN_NAMES" "$out/fit"
export STEERING="$out/fit"
bash benches/bekko/deliberation/recall.sh
"$kb" "$TRAINING_WORK" audit-roots "$PAYLOAD/qald-test.json" "$out/overlap.json"
```

To skip fitting, export `STEERING="$PWD/evidence/zipper-steering"` before running the script. The default reader targets loopback RustFS. For the smaller control, export `DISK_CONTROL=1` and provide the matching local inputs. The report uses the pinned overlap audit for grouping only, after all four walks have been graded.
