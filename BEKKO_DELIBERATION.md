# Choosing a path after a zipper walk

See [the paired English question rules experiment](BEKKO_QUESTION_RULES.md) for the same walker with its hand-written question features disabled.

This experiment tests where the [observed answer losses](BEKKO_LOSSES.md) come from. The search space, an extra walk, a last choice between retained paths and the use of negative votes are separate changes. They are opt-in. Ordinary SPARQL, the on-disk representation and the default `think` behavior are unchanged.

## What the model controls

The Rust API is [SemanticZipper::deliberate](src/zipper/agent/deliberation.rs). Start with a fresh autonomous cursor configured for predicate search, backtracking, exploration and fact tools. The benchmark uses Bekko System One 17M, the original ONNX checkpoint. Its output is a probability distribution over a closed menu. Only Rust constructs queries and executes them on the cursor's existing sources.

```rust,ignore
let (progress, trace) = zipper.deliberate(
    std::time::Duration::from_secs(90),
    s3graph::zipper::Deliberation {
        final_choice: true,
        extra_probes: 32,
        negative_feedback: true,
    },
)?;
```

* **More exploration.** If the original allowance of 64 probes expires with work pending, the model can request up to 32 additional probes once. Its observation includes the question, current winner, last four events and up to four alternatives. An abstention or a tie keeps the original allowance. The same cursor resumes with the same deadline, graph, frontier and cumulative resource counters. The initial four interactive turns do not restart.
* **Negative votes.** A direct SELECT path loses 0.30 points only if every fact on a fully observed relation receives a vote strictly below 0.5. The key includes the source and generated query. An incomplete sample, discarded review, tie, nested branch or COUNT cannot establish this condition. The verified answer stays available if a replacement fails.
* **Final choice.** The cursor retains the winner, pending proposals and displaced verified candidates within its beam and memory limits. It compares groups of up to nine challengers against the same leader, including direction, an example value and recent walk events. Each vote must beat every alternative and abstention. A challenger's bonus is 0.30 times the margin over the runner-up, the same scale as the existing Finish action. Only the best adjusted challenger that beats the leader can replace it. Rust reruns that path through normal verification, including any configured shape checks. An empty or invalid result cannot replace the answer.
* **Full index.** The source determines the available edges. The full run uses the 3,080-section English DBpedia snapshot, containing 2,542,400,441 indexed records. The small control uses 151 sections and 51,551 visible triples. The count assertion and catalog pins prevent mixing them. A full source does not imply an exhaustive traversal per question. An edge absent from the retained candidates cannot be chosen at the end.

## Measurement boundaries

Each arm starts a new Rust client and model on the same host as RustFS. RDF index and catalog bytes travel through the HTTPS S3 interface. The verified interleaved filters, ontology, policy, vectors and question-specific E5 seeds are local inputs. The two datasets have different seed files, built for their respective catalogs. The graph comparison therefore includes the difference in initial retrieval. Within each dataset the five arms have identical initial candidates and questions. The predicate policy uses the same frozen vocabulary in both cases. Unknown predicates receive no learned adjustment.

A query includes local ONNX inference, RDF reads and final verification. It excludes indexing, initial candidate generation, E5 encoding, model startup, catalog opening, filter preparation and grading. Reader caches survive between questions within one arm. The service and the OS page cache are shared. One serial pass per arm is useful for quality and physical request counts. Latencies are sensitive to arm order and disk contention. Timing of the small control overlaps staging the full snapshot.

Each question gets a cooperative 90-second deadline, 8,192 GETs, 256 MiB of reads, 4 MiB of retained neighborhood data and 32 verification attempts. An in-flight synchronous operation can exceed the time allowance. A resource stop retains the last verified answer if available. All 150 questions stay in the denominator. The local evaluator compares complete normalized sets, ignoring literal language and datatype as in prior experiments. Matching the expected set need not imply the right explanation. The same questions have guided development, including the choice to limit overrides after a pilot. This is not a held-out generalization estimate.

## Reproduce

Use the prepared snapshot directory for the chosen arm. It contains `data/pin.json`, `filters/pins` and the paired filter files, `english.json`, `ontology.nt`, `frontier.jsonl.gz` and `seeds.jsonl`. For the disk backend it also needs the index under `data/`. The payload directory contains the [frozen policy](evidence/policy/model.json) as `model.json`, `qald-test.json` and the `vec/` directory from [policy preparation](POLICY.md). Install the pinned model locally once using [setup.sh](benches/bekko/setup.sh). Inference never calls a remote model.

```sh
cargo build --locked --release --example public_kb
bash benches/bekko/setup.sh "$RUNTIME" 17
node benches/bekko/deliberation/run.mjs "$PREPARED" "$PAYLOAD" "$RUNTIME" trial full rustfs
node benches/bekko/deliberation/summary.mjs "$PREPARED/trial" > trial.json
```

Use `small` for the control or `disk` for a file-backed run. Use a new directory name each time. RustFS requires the local HTTPS endpoint in `AWS_ENDPOINT_URL_S3`, the private CA in `AWS_CA_BUNDLE`, the credentials in `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, and `AWS_DEFAULT_REGION`, `QA_BUCKET`, `QA_PREFIX`. Never commit credentials. The model adapter only receives PATH and HOME. The [summary](benches/bekko/deliberation/summary.mjs) checks pins, ordered question IDs, costs, option settings and grades, then emits per-question hashes and paired changes.

The original exploration-only behavior is the baseline. The remaining arms add `--final-choice`, `--extra-probes 32`, `--negative-feedback` or all three. [Regression tests](tests/zipper_deliberation.rs) cover isolation across snapshots, weak votes, late groups, one-time extension and incomplete or discarded reviews.

## Scoring the same retained paths

To isolate the terminal choice, add `--relations-only` to the runner for a baseline, margin-weighted final vote and three ranking rules. Use `--relations` to include the three extra rules alongside the original five arms. These rules do not generate SPARQL. All three use the same Bekko-guided walk, the same typed RDF terms and the same Rust verifier. This is a terminal ranking experiment, not an end-to-end model-free baseline.

| Rule | Operation |
| --- | --- |
| `--relation-ranker cosine` | Take the dot product of the normalized E5 question and the last predicate's normalized label vector. |
| `--relation-ranker model` | Ask Bekko about oriented paths with values and recent history. Each menu contains a common reference plus up to nine alternatives. Compare each alternative's probability to the larger of the reference and abstention probabilities. |
| `--relation-ranker fusion` | Add ordinal ranks from cosine and model. Lower wins. Equal values share rank. The original planner order breaks ties. |

The model's relative score is `p / (p + max(reference, abstain))` with the reference at 0.5. This is a ranking heuristic across menus, not a calibrated estimate of correctness. A model that never favors a path over abstention defers. Each arm keeps only candidates with an available final predicate vector. Fewer than two leaves the existing answer intact. The audit checks a digest of the ordered source and SPARQL candidates before comparing outcomes. Cosine alone does not encode relation direction or the type of the endpoint. A high score for a predicate shared between many subjects cannot distinguish those subjects.

The [small disk run](evidence/bekko-deliberation/relations-small-disk.json) had 4,045 eligible candidate paths out of 4,112, with a choice between at least two on 145 questions. The three candidate digests matched at every question. This used the same 150 development questions as the small RustFS run.

| Terminal rule | Exact / 150 | Macro F1 × 100 | Answer sets changed | F1 gains / losses |
| --- | ---: | ---: | ---: | ---: |
| Keep planner | 25 | 21.48 | 0 | 0 / 0 |
| Planner with margin-weighted vote | 27 | 22.81 | 19 | 2 / 0 |
| Cosine | 19 | 17.06 | 78 | 2 / 12 |
| Bekko | 8 | 7.12 | 106 | 3 / 26 |
| Rank sum | 12 | 11.04 | 86 | 4 / 19 |

The three replacement policies discarded useful evidence from the original planner. The better result from a bounded vote is exploratory. An initial pilot that let the winner of a sequence of elimination rounds replace the planner outright achieved only 9 exact sets. This motivated testing the existing Finish margin as a guard. No question IDs or relation names take part in the decision rule.

## Small RustFS control

[Per-question results](evidence/bekko-deliberation/small.json) include decisions and normalized scores. The output and selected query hashes also matched a separate disk run for all 750 question-arm pairs. Each client made one additional catalog GET of 45,375 bytes before the questions.

| Arm | Exact / 150 | Macro F1 × 100 | GETs | Read bytes | Model calls | Sum of question times, s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Planner | 25 | 21.48 | 945 | 20,175,755 | 568 | 81.92 |
| Final choice | 27 | 22.81 | 945 | 20,175,755 | 1,062 | 129.48 |
| More probes | 25 | 21.48 | 967 | 20,186,548 | 699 | 75.09 |
| Negative feedback | 24 | 20.16 | 945 | 20,175,755 | 568 | 71.05 |
| Joint | 26 | 21.37 | 967 | 20,186,548 | 1,203 | 142.29 |

The 83 extensions used 2,614 extra logical probes, 22 additional GETs and 10,793 additional bytes. They changed no output sets. A bounded vote fixed the San Francisco nickname and Mars satellite questions. Negative feedback lost a correct date and reduced two partial scores. This explains how the combined arm increased exact count but lost macro F1. One concurrent upload was writing the full graph during these control runs. Compare quality and GET counts, not the ordering of latency estimates.
