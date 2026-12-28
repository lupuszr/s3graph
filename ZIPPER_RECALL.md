# Recall in semantic RDF walks

The [learned selector experiment](ZIPPER_SELECTOR.md) measures the value of choosing among verified answers from one or more walks.

**The learned evaluator gave the best observed F1.** It found one more exact answer set and used 10.0% fewer RustFS GETs. Retaining alternatives had the highest recall, with substantially more false positives. Enabling all four changes lost four exact answers compared with the baseline. Keep these options experimental. The quality intervals on this development set include zero.

## Full DBpedia through RustFS

Each row scores the same 150 questions. Scores and changes are in percentage points computed before rounding. Exact counts full answer-set matches. Any counts questions with at least one correct value. [Full report with per-question results](evidence/zipper-recall/full.json) · [Control](evidence/zipper-recall/control.json) · [Reproduction](#reproduce)

| Arm | Recall | Δ recall | Precision | Macro F1 | Δ F1 | Exact | Any |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 26.28 | — | 26.20 | 24.84 | — | 29 | 44 |
| Keep | 29.77 | +3.48 | 23.21 | 23.41 | -1.44 | 27 | 47 |
| Beam | 24.28 | -2.00 | 24.26 | 22.87 | -1.97 | 27 | 41 |
| Pool | 25.00 | -1.28 | 25.19 | 23.68 | -1.16 | 28 | 42 |
| Judge | 27.51 | +1.23 | 26.60 | 25.42 | +0.58 | 30 | 46 |
| Combined | 28.68 | +2.39 | 21.49 | 21.47 | -3.37 | 25 | 47 |
| Repeat | 26.28 | +0.00 | 26.20 | 24.84 | +0.00 | 29 | 44 |

Recall and F1 differences are paired by question. The two counts in each change column show how many questions improved or deteriorated. The intervals below are for the change in the mean in points.

| Arm | Recall ↑ / ↓ | 95% Δ recall | F1 ↑ / ↓ | 95% Δ F1 | Changed sets | Returned values |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | — | — | — | — | — | 1,500 |
| Keep | 12 / 6 | -1.45 to +8.54 | 11 / 9 | -6.11 to +2.91 | 61 | 2,628 |
| Beam | 0 / 3 | -4.67 to +0.00 | 0 / 3 | -4.58 to +0.00 | 17 | 1,893 |
| Pool | 2 / 4 | -4.56 to +2.00 | 3 / 4 | -3.90 to +1.32 | 16 | 1,231 |
| Judge | 5 / 3 | -1.99 to +4.59 | 5 / 3 | -2.38 to +3.62 | 58 | 2,094 |
| Combined | 16 / 10 | -3.71 to +8.25 | 16 / 13 | -8.65 to +1.53 | 85 | 3,171 |
| Repeat | 0 / 0 | +0.00 to +0.00 | 0 / 0 | +0.00 to +0.00 | 0 | 1,500 |

### What the differences mean

- **Judge** improved recall on five questions and lost on three. For the rivers flowing into the North Sea (Q27), it selected the inverse `riverMouth` relation and got 17 of 17, with no extras. The baseline selected `north` and got zero of 11 returned values right. Judge also lost two previously exact answers (Q132 and Q51).
- **Keep** increased returned values from 1,500 to 2,628. On Q187, the baseline selected `spouse` and got the single correct result. Keep selected `wikiPageWikiLink` and returned 188 resources including the correct person. Both received full recall. Precision fell to 1/188. On the 37 questions whose winner changed during final scoring, the contribution to the overall F1 change was −3.36 points. The other 113 contributed +1.92. This breakdown describes the run. It does not isolate the causal effect of the final vote.
- **Beam** reached width two or more on 97 questions. Three questions lost recall, including Q158, which went from 21 correct among 23 results to zero among one. No question gained recall.
- **Pool** recovered 45 expected currency results in 47 returned values for Q29. For Q168, `name` displaced `starring` and lost all ten correct actors. With the same exploration allowance, additional anchors can displace productive branches.
- **Combined** improved recall on 16 questions and lost on ten. It gained five exact answer sets and lost nine. The 1,671 extra values contained a net increase of just 28 matches (137 to 165). The 88 questions with a single expected value accounted for −3.49 points of the overall F1 change. The other 62 accounted for +0.12. This division uses reference answers for retrospective analysis only.

An offline diagnostic selects the best of the baseline and four individual outputs for each question, **using the reference answers**. The separate metric ceilings are 35.24 recall, 30.21 F1 and 35 exact sets. They describe the available alternatives. They require advance knowledge of the answers. A useful next experiment is to keep the baseline candidate as an explicit fallback and learn when a rival is worth accepting, using training-only comparisons that penalize extra values as well as missed ones.

### Reader cost

Each arm spent one additional GET of 1,640,266 bytes on setup. The 128-read allowance is for exploration only. Shared resources and the reader's mapped pages make single-run timings and peak RSS noisy.

| Arm | GETs | MiB read | p50 ms | p95 ms | Query s | Wall s | CPU s | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 31,340 | 560.72 | 1,374 | 6,357 | 347.91 | 392.66 | 64.39 | 1,923 |
| Keep | 32,789 | 592.89 | 1,041 | 6,451 | 300.29 | 328.19 | 67.06 | 1,265 |
| Beam | 31,366 | 605.08 | 2,452 | 7,619 | 449.57 | 478.00 | 74.31 | 1,675 |
| Pool | 31,243 | 573.24 | 1,308 | 8,819 | 393.47 | 421.69 | 70.06 | 1,417 |
| Judge | 28,202 | 488.28 | 928 | 5,107 | 246.78 | 274.44 | 60.71 | 1,143 |
| Combined | 32,453 | 611.75 | 2,327 | 7,536 | 446.02 | 474.68 | 78.67 | 1,679 |
| Repeat | 31,340 | 560.72 | 1,150 | 6,517 | 302.18 | 329.41 | 64.85 | 1,350 |

The first baseline ran the prior binary. The last run used the new executable with all four options off. Both reproduced the earlier predicate experiment's 150 answer sets and queries. The repeat matched the baseline's per-question GETs, bytes and read counts. Its total timed query loop still fell from 347.91 to 302.18 seconds, and peak process RSS fell by 573 MiB. Judge reduced GETs by 3,138 and transfer by 72.44 MiB against either reference. Treat the lower measured latency and RSS as provisional.

### Activation

“Final switches” counts selections that replaced the winner during final scoring. “Scored sets” counts SELECT result sets evaluated after verification. Beam pages count pages selected by the beam itself. “At 128 reads” counts questions that used the full exploration allowance.

| Arm | Anchors | Sets retained | Final switches | Beam foci | Beam pages | Scored sets | At 128 reads |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 1,471 | 0 | 0 | 0 | 0 | 0 | 133 |
| Keep | 1,471 | 285 | 37 | 0 | 0 | 0 | 134 |
| Beam | 1,471 | 0 | 0 | 250 | 133 | 0 | 135 |
| Pool | 4,582 | 0 | 0 | 0 | 0 | 0 | 135 |
| Judge | 1,471 | 0 | 0 | 0 | 0 | 317 | 133 |
| Combined | 4,582 | 306 | 20 | 248 | 130 | 294 | 140 |
| Repeat | 1,471 | 0 | 0 | 0 | 0 | 0 | 133 |

No NAS question stopped at the outer request or time limit. After starting the NAS sequence we corrected how the local beam reports an exhausted frontier. On the slice this changed three stop labels from `Requests` to `Drained` with no changes to answers or reads. Neither full beam run reached that condition. The control data includes the correction.

## What changes in each run

All runs start from the [predicate index configuration](ZIPPER_PREDICATES.md) with the `All` navigation model, entity routes, role filters, verified exits, direct-first and batch expansion. The existing question features are held fixed. These four options add no rules matching words, question IDs or DBpedia predicates. All are opt-in.

| Arm | Additional flags for `public_kb … policy-replay` | Behavior |
| --- | --- | --- |
| Baseline, repeat | None | Frozen E5 top ten and the ordinary verified answer. |
| Keep | `--retain-answers` | Retain several complete verified binding sets. Give one better-supported rival a verification attempt. Rank alternatives at the end. |
| Beam | `--path-beam 3` | Explore up to three distinct continuations from an observed layer, favoring different parent relations. |
| Pool | `--anchor-pool /path/to/pool.jsonl` | Preserve the original top ten. Fill up to 32 places from a wider E5 ranking of at most 64. |
| Judge | `--answer-model /path/to/answer.json` | Predict an answer profile from the question vector. Score the path and the observed bindings against this profile. |
| Combined | All four flags | Share the same query, navigation, verification and memory limits. |

**Keep.** [Answer selection](src/zipper/agent/recall.rs) scores support for a one-hop path using reciprocal ranks of hits with the same source, root IRI, direction and exact predicate. Half of the support influences proposal priority. The final comparison uses the score recorded at verification plus the remaining half. Ties use the query string. A later controller decision can affect traversal without changing the stored score. The cursor shares result sets via `Arc`, charges the memory allowance for retained alternatives and skips split proposals. It preserves the current winner if it cannot retain that winner. Verification still runs against the same snapshot. The result is one selected answer set, never the union of competing queries. Read the final selection from `Progress.best` after the cursor stops. Stream callbacks report intermediate improvements.

**Beam.** [Layer selection](src/zipper/agent/directions/beam.rs) draws from the existing bounded frontier, including learned path scores. It visits distinct source/focus pairs and prioritizes an initial predicate page for each selected branch. The pilot can consume pages before the beam runs. The ordinary scheduler handles remaining work. Width three does not guarantee three independent walks. The report counts beam foci, pages and questions that actually reached width two or greater.

**Pool.** [Anchor diversification](examples/public_kb/policy/recall.rs) uses the same frozen frontier, containing up to 192 RDF statements per question. A greedy pass adds 0.016 for an unseen named endpoint and 0.024 for a new endpoint/predicate/direction combination to the cosine score for selection. It preserves the original scores for inference. On the full snapshot, all 1,471 original hits agreed in position, IRI and evidence with the expanded ranking. The new pool contains 9,030 hits and passes 4,582 to the cursor across 150 questions. The local E5 rerank recorded 18,944 passage embeddings and 485.42 seconds across all questions, outside query timing. The auxiliary directory still covers the original 1,169 entities. New IRIs without a route use the RDF reader. This is a wider search over the same candidates. It cannot recover an entity entirely absent from the initial retrieval.

**Judge.** The [fitted model](src/policy/answer.rs) takes the existing centered and normalized question embedding. Four linear softmax heads predict RDF type (resource, text, numeric, date or boolean), one or multiple values, terminal direction and one or multiple hops. Training uses 32 deterministic passes over 268 training examples, including 199 with usable path labels. The split excludes held-out question texts, duplicates and the entity validation partition. Only training SPARQL supplies path supervision. During search, the model estimates type from the sample for SELECT, then replaces that estimate with the mean type compatibility of the complete result and a cardinality adjustment. ASK and COUNT do not use the SELECT type score. No additional embedding call is required. The [checkpoint](evidence/zipper-recall/answer.json) occupies 104,290 bytes. Two local fits produced identical bytes and [training receipts](evidence/zipper-recall/training.json).

## Measurement boundaries

The full run used 3,080 sections of the frozen English DBpedia index through loopback HTTPS RustFS on the NAS. It queried the complete stored snapshot with a bounded cursor. Each arm used a fresh reader and the same 150 English QALD-9 questions in order. Limits per question were 64 probes, 128 exploratory reads, 8,192 GETs, 256 MiB read volume and 90 seconds. Final verification can read beyond the 128 exploratory reads within those outer limits. The 64 MiB RDF cache is shared across questions in an arm. Training, E5 and index preparation are separate.

Scoring uses the previous local answer-set grader, including empty and partial responses. Precision, recall and F1 each average per-question scores. A question with one correct item and 187 false positives can still have full recall. The intervals resample 150 paired differences 10,000 times with seed 27, without a multiple-testing adjustment. This development set has been inspected repeatedly. Its scores are neither a blind estimate nor an official leaderboard submission.

Query times, GETs and bytes exclude setup and grading. Per-process CPU time, wall time and peak RSS include setup and logging. The reader maps a 1,839,973,216-byte filter. Linux determines how many mapped pages are resident. RustFS and offline E5 run in separate processes and their memory is excluded. Only one reader runs at a time, while other NAS workload and storage caches can change. Treat timing and RSS differences as observations from this sequence.

### Disk control

This separate diagnostic uses the earlier 151-section, 51,551-triple slice. All arms see the same 150 questions and the matching smaller inputs. The [control report](evidence/zipper-recall/control.json) includes a fresh repeat and complete counters.

| Arm | Recall | Precision | Macro F1 | Exact |
| --- | ---: | ---: | ---: | ---: |
| Baseline | 19.75 | 22.09 | 19.49 | 22 |
| Keep | 22.67 | 22.23 | 20.63 | 24 |
| Beam | 19.59 | 21.42 | 19.22 | 22 |
| Pool | 19.75 | 22.09 | 19.49 | 22 |
| Judge | 22.35 | 22.76 | 21.01 | 24 |
| Combined | 20.75 | 19.88 | 18.73 | 21 |
| Repeat | 19.75 | 22.09 | 19.49 | 22 |

## Reproduce

From the repository root, verify the archived checkpoint, answers, metrics, per-question budgets and agreement with the earlier predicate baseline without a database or embedding runtime.

```sh
node benches/bekko/deliberation/check-recall.mjs
```

For a fresh run, reuse the [prepared snapshot, routes and predicate table](ZIPPER_PREDICATES.md#reproduce) with their trusted digests and the [learned payload and neighborhood vectors](ZIPPER_LEARNING.md#reproduce). Export absolute paths for `PREPARED`, `PAYLOAD`, `ROUTES` and `NAMES`. Use the same local E5 passage and query adapters as the original frozen seeds. Generate the wide ranking once per snapshot on the encoder host. Keep the existing seeds in place.

```bash
set -eo pipefail
umask 077
cargo build --locked --release --example public_kb
kb="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/public_kb"
if ! test -f "$PREPARED/pool.jsonl"; then
  "$kb" "$PREPARED" full-rank --pool "$E5_PASSAGE" "$E5_QUERY"
fi
```

The run uses the archived answer model by default. Optionally rebuild it from the [training walk inputs](BEKKO_WALKS.md#reproduce) after `trace-prepare`. Set `TRAINING_WORK` to the resulting directory and `TRAIN` to the pinned QALD-9 training file.

```bash
fit=$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/fit.XXXXXXXX")
export ANSWER="$fit/answer.json" TRAINING_RECEIPT="$fit/training.json"
"$kb" "$TRAINING_WORK" fit-answers "$TRAIN" "$ANSWER" > "$TRAINING_RECEIPT"
```

On the reader host use the same prepared files, the corresponding pool and the [isolated local RustFS settings](BEKKO_DELIBERATION.md#reproduce). Export `POOL` if the ranking lives outside the prepared directory. For a separate predicate file, export `PREDICATES` and `PREDICATE_RECEIPT` pointing to the binary and build JSON. For the small control, substitute the control inputs and export `DISK_CONTROL=1`.

```bash
bash benches/bekko/deliberation/recall.sh
```

The [runner](benches/bekko/deliberation/recall.sh) prints the private output directory and writes each raw replay, grade and resource profile alongside a JSON report generated by [recall.mjs](benches/bekko/deliberation/recall.mjs). The archived NAS run used Linux wait4 for timing. The script uses GNU time on Linux and system time on macOS. The report checks catalog, order, seeds, configuration, activation and grading before computing paired changes. The archived per-question data uses hashes of sorted answer sets and queries.
