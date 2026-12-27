# Interactive graph exploration with Tev1

**A separate stay-or-return decision made the zipper turn back on 76 questions. It did not improve the number of exact answers.** Inspecting one neighboring node after an inconclusive first decision tied the previous best of 25/150 in 64.95 seconds instead of 158.02 seconds. The new exact match in that comparison depended on the contents of this slice. Keep exploration opt-in.

## What the model controls

The [interactive zipper](src/zipper/agent/directions/explore.rs) runs one bounded episode at the first surveyed focus, then resumes ordinary best-first search. This is an alternative to the [earlier predicate chooser](DIRECTIONS.md) and the [late proposal scorer](TEV1.md). It changes neither the stored database nor default queries or HTTP behavior.

```rust
use s3graph::zipper::{Exploration, OnDefer, SemanticZipper};
use std::time::Duration;

let mut zipper = SemanticZipper::new(question, schema, hits, sources, budget)?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_exploration(&model, Exploration {
        on_defer: OnDefer::Follow,
        branch_check: true,
        ..Exploration::default()
    })?;
let progress = zipper.think(Duration::from_secs(30))?;
let trace = zipper.exploration_trace();
```

The zipper surveys visible incoming and outgoing predicates using the pinned source. It reads first pages in policy order until it has representatives of four directions, runs out of eligible pages or reaches a budget. Each representative uses one non-blank endpoint outside the current path. The ordinary planner still consumes all rows from those pages. The planner can visit directions that the model never sees.

The [decision input](src/zipper/decision.rs) contains the question, focus, last three steps, remaining turns and probes, and the available actions. Optional observations include a sampled endpoint and page count per direction, summaries of inspected nodes and the last four events. An unfinished page count is a lower bound. An inventory summary contains the direction count and up to four names. History includes the current inventory, so the history comparison also changes first-turn context. The model sees a bounded summary, not an entire log of physical reads or all neighbors. Existing Rust `Request` literals need `context: None` when no observation is supplied. Such requests keep their previous serialized form.

| Action | Effect |
|---|---|
| Explore | Survey a named neighbor without leaving the current node. Save its summary and reuse its inventory on entry. |
| Follow | Enter an observed neighbor, preserving the parent frame. Up to three distinct neighbor choices are available. |
| Back | Restore the parent samples and record the detour. The guided episode does not immediately offer the same followed edge again. Other planner candidates remain eligible. |
| Answer | Increase an existing proposal's score by 0.30 times the winning margin. Ordinary SPARQL execution and verification decide the result. The model cannot invent query text or RDF terms. |
| Defer | Return control to the planner. Optionally inspect or enter one eligible neighbor on the first deferral only. Separate counters record planner and model actions. |

The optional `--branch-check` spends one decision on a binary `noul` question at a newly entered child with a parent and another turn available. Values above 0.5 stay, values below 0.5 return, ties defer. The normal multi-way choice can also include Back. The stack, observations and turn count persist across a pause. Returning does not undo spent probes or remove proposals from the ordinary queue. Decisions default to four turns, with a range of 1–16. Questions over 4,096 bytes skip guided decisions. See [tests](tests/zipper_explore.rs) for inverse traversal, isolation, resuming an interrupted survey and a complete Explore → Follow → Back → Answer sequence.

## Measurements

This is the answer stage of all **150 English QALD-9 questions** on the reused question-derived DBpedia slice. The same 22,666 source rows, 31,050 ontology rows, 151 sections and catalog occupied 18,914,844 bytes in 152 objects. Runs reused 1,459 frozen anchor hits, E5 vectors and the same learned policy. These measurements exclude anchor retrieval and E5 inference. They do not establish full DBpedia performance or out-of-sample accuracy.

Every process starts a fresh reader with a 64 MiB cache shared across that run's questions. The default cap here was 64 probes per question, except names ending in `16`. The fanout was 64, beam 32, maximum depth three and cooperative deadline 30 seconds. Other per-question limits were 256 GETs, 64 MiB read and a 4 MiB estimate of retained neighborhood payload. The estimate excludes caches, model, trace formatting, temporary allocations and runtime overhead. A logical probe may require multiple GETs. On the 64-probe interactive runs, 131 questions stopped at the probe cap.

### One live run per strategy on HTTPS loopback RustFS

| Strategy | Exact | Macro F1 % | Calls | Total s | P95 ms | GETs | MB | Client MiB | Model MiB | RustFS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `late` | 24 | 20.88 | 145 | 25.944 | 200.1 | 497 | 18.74 | 106.7 | 1272.0 | 132.8 |
| `early` | 25 | 21.73 | 703 | 158.015 | 2487.0 | 973 | 20.19 | 87.4 | 1272.4 | 129.1 |
| `blind` | 24 | 21.05 | 146 | 38.029 | 335.6 | 946 | 20.18 | 95.0 | 1269.2 | 116.1 |
| `samples` | 24 | 21.15 | 146 | 36.321 | 305.0 | 946 | 20.18 | 95.0 | 1303.9 | 115.8 |
| `history` | 24 | 21.59 | 146 | 41.394 | 364.8 | 946 | 20.18 | 82.7 | 1304.3 | 120.6 |
| `backtrack` | 24 | 21.59 | 147 | 39.051 | 322.2 | 946 | 20.18 | 80.9 | 1301.2 | 158.1 |
| `noback` | 24 | 21.59 | 174 | 46.043 | 571.4 | 938 | 20.13 | 92.3 | 1272.5 | 123.1 |
| `follow` | 24 | 21.59 | 229 | 55.552 | 583.5 | 938 | 20.13 | 85.4 | 1271.3 | 160.6 |
| `binary` | 24 | 21.59 | 310 | 71.658 | 761.6 | 938 | 20.13 | 104.7 | 1271.9 | 175.5 |
| `inspect` | 25 | 22.26 | 233 | 64.945 | 717.7 | 939 | 20.14 | 81.3 | 1271.9 | 111.1 |
| `backtrack16` | 23 | 20.92 | 148 | 41.809 | 377.8 | 768 | 19.15 | 82.0 | 1269.2 | 87.6 |

- `late` and `early` repeat the two previous controls. The former judges proposed paths and the latter judges batches of directions at up to two foci. `blind` reads the same sample pages as `samples` and hides the endpoint examples and counts on candidate edges. `history` adds event summaries. `backtrack` adds the Back choice. In this last case only one question even offered a return.
- `noback` and `follow` enter the first eligible neighbor on initial deferral, with Back disabled and enabled respectively. The planner entered 81 times and the model followed twice in `follow`. The model selected Back zero times in 83 offers. Both strategies produced identical queries and answers.
- `binary` adds the separate question to `follow`. Of 82 checks, **76 returned and six stayed**. Of the 76 questions with a return, the model subsequently chose Answer on 25. Only 21 received a proposal bonus. The nine changed queries produced seven changed answer sets and two changed grades. All seven changed answers followed a return. Both strategies used 938 data GETs. The extra decisions increased measured time by 29.0%. The model decided to go back, but it could not add a missing restriction to a proposal.
- `inspect` peeks on initial deferral, leaving the parent in focus. The planner initiated 81 peeks. Tev1 initiated one peek and five follows. Compared with `early` it used 66.9% fewer calls and 58.9% less measured time. Macro F1 rose 0.53 points. It gained one exact match and lost another. Compared with `late` it took about 2.5 times as long for one additional exact match.

### Why the scores need inspection

See [paired changes](evidence/explore/paired.json), [model requests, actions and final SPARQL](evidence/explore/trace.json) and the [counterexample](evidence/explore/counterexample.json).

1. Q73 asks how many gold medals Michael Phelps won **at the 2008 Olympics**. The guided query counts all events with Phelps as gold medalist. Both queries returned eight on the original slice. To test the constraint, we replayed the eight matching triples in a separate database and added one synthetic unrelated event. The generated count became nine while the reference stayed at eight. The reference uses a GRAPH wrapper and standard COUNT alias syntax. An attempted full transaction import of the legacy slice hit `term exceeds dictionary contract`, so the perturbation used the extracted eight matches. No original data changed.
2. Q135 asks when Michael Jackson died. The trace shows the planner entering Los Angeles via death place, Tev1 returning to Michael Jackson and selecting a death date. The frozen grader distinguishes `2009-06-25` from `2009-6-25`. They denote the same calendar day. We did not alter the grader or adjust scores. This lost exact match canceled Q73 in `binary` compared with `follow`.
3. Q122 shows why a model choice and the final answer can differ. The model preferred a wiki link. The verified winner used the spouse relation. A real SPARQL result can still omit an essential qualification in the question.

### Replay cost without live inference

Medians of three fresh processes per backend. `old` is the ranked zipper without a decision provider, `survey` adds predicate inventories. Both are measured controls. All other rows use recorded distributions. Replaying a distribution omits inference time.

| Strategy | Exact | Macro F1 % | Disk ms | RustFS ms | Data GETs | Probes |
|---|---:|---:|---:|---:|---:|---:|
| `old` | 23 | 20.21 | 780.7 | 1264.9 | 497 | 5807 |
| `survey` | 23 | 20.48 | 520.8 | 1808.5 | 946 | 9087 |
| `late` | 24 | 20.88 | 709.8 | 1406.8 | 497 | 5804 |
| `early` | 25 | 21.73 | 575.1 | 1948.2 | 973 | 9087 |
| `old16` | 23 | 20.48 | 488.7 | 657.3 | 480 | 2358 |
| `survey16` | 22 | 19.81 | 350.8 | 591.8 | 773 | 2393 |
| `early16` | 24 | 21.06 | 427.5 | 616.5 | 771 | 2393 |
| `blind` | 24 | 21.05 | 532.9 | 966.8 | 946 | 9087 |
| `samples` | 24 | 21.15 | 526.0 | 736.5 | 946 | 9087 |
| `history` | 24 | 21.59 | 572.1 | 708.8 | 946 | 9087 |
| `backtrack` | 24 | 21.59 | 531.3 | 1829.4 | 946 | 9087 |
| `follow` | 24 | 21.59 | 524.9 | 919.6 | 938 | 9087 |
| `noback` | 24 | 21.59 | 528.6 | 778.5 | 938 | 9087 |
| `inspect` | 25 | 22.26 | 541.1 | 792.1 | 939 | 9087 |
| `binary` | 24 | 21.59 | 541.1 | 915.2 | 938 | 9087 |
| `backtrack16` | 23 | 20.92 | 363.8 | 563.4 | 768 | 2393 |

The 96 control and replay runs plus 11 live runs yielded 16,050 scored executions. Every query and sorted answer fingerprint matched across repetitions and both backends within each strategy, including its live run where present. The 150 questions are reused across configurations. No new statistical sample is implied.

Times sum the per-question timers for traversal, decisions and verification. They exclude setup, final output serialization and grading. P95 is the 143rd of 150 sorted question times. One additional catalog GET of 45,375 bytes is counted at open. Live calls include decision logging. Peak client RSS comes from macOS `/usr/bin/time -l`. Model RSS is the maximum simultaneous sample of the private Ollama and runner processes. Storage RSS is sampled separately, with at least 230 ms between samples. Sampled peaks can miss spikes, shared pages may be counted twice and GPU memory is not separately measured. Do not add separate process peaks. Timing and RSS are descriptive on a shared Apple M3 host. Some compilation and disk work overlapped. Model state and OS caches can carry across runs.

The [summary](evidence/explore/summary.json) holds input hashes and command arguments. [Run records](evidence/explore/runs.json) include startup, bytes, probe counts, time and process statistics. [Per-question CSV](evidence/explore/questions.csv.gz) stores query and answer digests and action counters. Some early live runs preceded additional counters. Empty cells for these counters mean unavailable. Use the corresponding matched replay for complete counters. The `navigation.backtracked` statistic tracks scheduler changes and is distinct from `exploration.returns`. [Score changes](evidence/explore/changed.json) use `old` as their baseline.

## Reproduce

Prepare an absolute `D` with the [zipper inputs](ZIPPER.md#repeat-the-replay), [policy vectors](POLICY.md#reproduce) and [direction controls](DIRECTIONS.md#reproduce). Use a fresh output name for each run. The example changes directory to `D`. Replay the binary treatment from the repository root as follows.

```bash
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
weights="$PWD/evidence/policy/model.json"
logs="$PWD/evidence/explore"
"$bin" "$D" policy-replay "$weights" vec run --arm rank --max-probes 64 \
    --predicates --choice-only --explore backtrack --on-defer follow \
    --branch-check --decisions "$logs/binary.jsonl"
"$bin" "$D" grade-live qald-test.json run/rows.jsonl run/graded
```

For `inspect` replace the last two lines of policy flags with `--predicates --choice-only --explore backtrack --on-defer inspect --decisions "$logs/inspect.jsonl"`. For other variants use `configs` from the summary after `--arm rank`. Resolve `high.jsonl`, `walk.jsonl` and `late.jsonl` in `evidence/directions` and the remaining files in `evidence/explore`. The replay provider requires the digest of the complete ordered input. Different prompts, candidates or data require new live decisions. The recorded files contain only hashes and distributions. Keep full decision logs private for private data.

Add `--rustfs` to policy-replay with the [isolated RustFS setup](ANSWER_COST.md#reproduce). Replace `--decisions FILE` with `--tev1 127.0.0.1:11434` when a local Ollama service has the same model loaded. The measured services were RustFS 1.1.0 and Ollama 0.40.26 with `tev1:0.8b` Q8_0, pinned in the summary. No remote model or external storage was used.

To reproduce Q73, save the four strings under `commands` in the counterexample as files of the same names. In a fresh transaction directory run `s3graph tx DIR update --id seed seed.ru`, then `s3graph tx DIR query` with each of `ref.rq` and `model.rq`. Apply `s3graph tx DIR update --id extra extra.ru` and repeat the two queries.

For per-triple voting and Rust aggregation directly on the local indexes, see [selecting facts at a focus](FACTS.md).
