# Choosing among verified answers

The [movement policy experiment](ZIPPER_STEERING.md) tests interventions during exploration, including following an observed edge, returning and stopping.

The zipper proposes paths and verifies their answers against RDF. The [answer profile](src/policy/answer.rs) predicts what an answer should look like from the question embedding. The new [selector](src/policy/answer/select.rs) learns when to replace the current answer with a different complete result. Both options are experimental.

## Full DBpedia through RustFS

**Judge was the most economical way to reach 30 exact answers.** Selection among five walks reached the highest observed F1 but needed 5.49 times as many GETs as Judge for a 0.59 point difference in F1. Its paired 95% interval against Judge spans −2.74 to +3.91 points. Keep the selector opt-in.

Each row covers 150 English QALD-9 questions. Exact counts identical answer sets. Any counts questions with at least one correct result. Changes are measured in percentage points before rounding. [Per-question evidence](evidence/zipper-selector/full.json) · [Method](#measurement-boundaries) · [Reproduction](#reproduce)

| Mode | Recall | Precision | Macro F1 | Δ F1 vs baseline (95% interval) | Exact | Any |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 26.28 | 26.20 | 24.84 | — | 29 | 44 |
| Judge | 27.51 | 26.60 | 25.42 | +0.58 (-2.38 to +3.62) | 30 | 46 |
| Selector · one | 27.62 | 26.24 | 24.90 | +0.06 (-1.93 to +2.04) | 29 | 47 |
| Selector · two | 26.95 | 26.87 | 25.51 | +0.67 (0.00 to +2.00) | 30 | 45 |
| Selector · five | 28.82 | 27.36 | 26.02 | +1.18 (-1.09 to +3.68) | 30 | 48 |
| Keep | 29.77 | 23.21 | 23.41 | -1.44 (-6.11 to +2.91) | 27 | 47 |
| Beam | 24.28 | 24.26 | 22.87 | -1.97 (-4.58 to 0.00) | 27 | 41 |
| Pool | 25.00 | 25.19 | 23.68 | -1.16 (-3.90 to +1.32) | 28 | 42 |

## Reader cost

The last four columns describe per-question latency and per-reader CPU and peak RSS. The two- and five-walk totals combine independent runs, so there is no single reader process to profile for those rows. Each reader also spent one GET of 1,640,266 bytes on setup.

| Mode | GETs | MiB read | Query s | p50 ms | p95 ms | CPU s | Reader peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 31,340 | 560.72 | 252.79 | 986 | 4,345 | 59.53 | 1,974 |
| Judge | 28,202 | 488.28 | 137.11 | 583 | 2,354 | 54.42 | 1,978 |
| Selector · one | 31,340 | 560.72 | 127.67 | 556 | 2,222 | 55.69 | 1,994 |
| Selector · two | 59,542 | 1,049.00 | 389.90 | 1,543 | 5,956 | — | — |
| Selector · five | 154,940 | 2,820.22 | 1,008.74 | 4,694 | 15,795 | — | — |
| Keep | 32,789 | 592.89 | 196.97 | 820 | 3,448 | 61.52 | 1,967 |
| Beam | 31,366 | 605.08 | 229.82 | 1,141 | 3,541 | 61.38 | 1,984 |
| Pool | 31,243 | 573.24 | 192.05 | 686 | 3,786 | 60.63 | 1,972 |

**One walk.** The reader retained 271 verified results across 150 questions. Probes, reads, GETs and bytes matched the baseline question by question. Selection took 7.32 ms in total, including the fast path with no rival. It switched ten answers. F1 improved on three and fell on one. Q25 became exact and Q103 lost its exact result. On Q44 the selector recovered all four expected results among 120, and on Q163 it recovered just one of 119 among 77. These changes explain the +1.34 recall points alongside a +0.06 F1 change.

**Two walks.** The selector accepted Judge 13 times. Only Q25 changed F1. The 0.09 point difference from Judge required a whole extra baseline pass.

**Five walks.** The selector chose Baseline 132 times, Judge 12, Keep three, Pool three and Beam zero. F1 rose on five questions and fell on one relative to Baseline. Recall rose 2.54 points (paired 95% interval +0.54 to +5.21). If allowed to look at the reference answers, choosing the highest F1 of these same five candidates per question would yield 30.21. This is a retrospective upper bound. The measured selector achieved 26.02.

## What the models learn

- **Judge** predicts RDF kind (resource, text, number, date, boolean), one or multiple values, direction of the last edge, and one or multiple hops. These predictions affect the priority of paths and the score of verified SELECT bindings. The navigation policy still chooses which edges to visit.
- **Selector** compares complete answers after exploration. It uses 14 features covering profile compatibility, raw and centered E5 similarity to the last predicate, token overlap, predicate coverage, result size, type diversity and direction. It sees neither the arm name nor the reference answer. A higher score means a preference, with no probabilistic interpretation of the difference.
- **One walk** uses [passive capture](src/zipper/agent/recall.rs). Enable `with_verified_alternatives()` on a fresh autonomous cursor with a question policy. After exploration and any review, call `select_verified(&selector, &profile)`. A borrowed answer replaces the incumbent only if it clears the margin. `None` preserves the current result including any completed review. The cursor shares verified answers via `Arc`, charges retained bytes to the cursor budget, skips split proposals and compares only answers from the same source. It issues no extra verification request for a rival.
- **Two or five walks** select among the final outputs of independent runs. Input zero is always the baseline. Two adds Judge. Five also includes Keep, Beam and Pool from the [recall experiment](ZIPPER_RECALL.md#what-changes-in-each-run). The [streaming replay](examples/public_kb/policy/selector.rs) checks the snapshot, frontier, seeds, policy, input hashes and question order. It processes one question at a time. A tie with the incumbent, an empty rival or equivalent bindings leave the incumbent in place.

## Training

The [receipt](evidence/zipper-selector/fit.json) pins the training inputs, weights and encoder resources. The training graph contains 62,024 indexed triples from bounded neighborhoods. It covers 346 QALD-9 training questions after filtering and deduplication. Exact English test texts are excluded. Each training walk starts at a known training entity. The benchmark uses frozen retrieval candidates instead. This difference can make selection harder on the full graph.

1. Hold out 78 questions by root entity for calibration. Split the other 268 into five entity folds of 48, 49, 55, 65 and 51. Generate profile features for each fold using the other four. Refit the final [profile](evidence/zipper-selector/answer.json) on all 268.
2. Run five policies on each training neighborhood, starting with one seed or up to 32 hits ordered by predicate cosine for Pool. Supplement fitting with directed one-hop answer sets up to 512 values. Calibration uses the walk outputs only. Score each candidate by set F1 against the training reference. The labels distinguish an ASK boolean from a projected boolean literal.
3. Fit a linear pairwise logistic model on 5,692 unequal-F1 pairs from 178 informative questions. Weight pairs by absolute F1 difference and normalize within each question. Use 250 full-gradient updates with step 0.5 and L2 coefficient 0.015. Select a strict improvement margin on the 78 calibration questions, preferring fewer changes on ties. The fitted margin of 1.150025 switched four answers and raised calibration F1 from 37.18 to 38.03.

Two local fits took 7.72 and 6.68 seconds with peak RSS of 87.1 and 74.2 MiB. They produced identical [selector weights](evidence/zipper-selector/selector.json). The serialized selector adds 417 bytes to the existing 104,290-byte profile, path model and embedding inputs. The measurements exclude training graph and embedding preparation.

## Where choosing among five helped and hurt

- **Q25, longest river in China.** The selector replaced two incorrect values with Judge's single `longestRiver` answer, Yangtze.
- **Q29, countries adopting the euro.** Pool found 45 of 45 expected values among 47 results. The selector accepted that answer. The original walk missed every expected value.
- **Q27, rivers flowing into the North Sea.** Judge found exactly the 17 expected values via the incoming `riverMouth` relationship. The selector kept the original 11 incorrect results via the incoming `north` relationship. Knowing the correct direction and expected cardinality alone cannot distinguish these relations.
- **Q103, start of Piccadilly.** The selector preferred Keep's 195 wiki links over an exact single result. Recall stayed at 100% while precision fell to 1/195. The learned preference for a larger set can backfire.

## Measurement boundaries

The six independent reader runs used the complete English DBpedia snapshot through loopback HTTPS RustFS on the NAS. They replayed the same 150 English QALD-9 questions in order with the [same bounded navigation and frozen embeddings](ZIPPER_RECALL.md#measurement-boundaries). All 3,080 sections were available. Each reader had a fresh 64 MiB RDF cache shared across questions. Each question allowed 64 probes, 128 exploration reads, 8,192 GETs, 256 MiB of reads and 90 seconds. Verification can go beyond the exploration budget within the outer limits.

The five input streams were generated with the prior binary. The single-walk selector ran inside the new Rust reader. For two and five walks, selection ran locally on the frozen outputs of those NAS processes. The cost columns sum the measured query times, requests and bytes of all participating walks per question and add the selector timer once. These figures describe serial work with independent caches. They do not measure a parallel or shared-cache deployment. The replay timers exclude reading serialized candidates, output and grading. The chooser itself took 3.71 ms for two inputs and 12.64 ms for five, summed over 150 questions.

Reader peak RSS includes resident pages of the mapped 1,839,973,216-byte filter. It excludes the separate RustFS and embedding processes. Wall time and CPU include setup and logging. Query measurements exclude both setup and grading. A low-priority build overlapped part of the sequence on a shared host. Cache temperature and NAS load vary, so a single pass cannot establish a latency or memory benefit.

Precision, recall and F1 are separate per-question averages from the local answer-set grader. The 95% intervals resample paired differences by question 10,000 times with seed 27. They have no adjustment for multiple comparisons. Repeated inspection makes these development results. Independent evaluation would require a fresh question set.

## Disk control

The [control run](evidence/zipper-selector/control.json) used 151 sections and 51,551 triples. Baseline F1 was 19.49 with 22 exact sets, Judge reached 21.01 with 24, and all three selector variants reached 20.24 with 23. One, two and five walks required 769, 1,538 and 3,806 local reads respectively. The control has different available relationships from the complete snapshot.

## Reproduce

Check both archived reports, the model digests, per-question costs, selected answer hashes and agreement with the previous five independent runs.

```bash
node benches/bekko/deliberation/selector.mjs --check
```

Prepare the [training walks](BEKKO_WALKS.md#reproduce) through `trace-prepare` and the [frozen recall inputs](ZIPPER_RECALL.md#reproduce) including the wider pool. Use absolute paths for `TRAINING_WORK`, `TRAIN`, `PREPARED`, `PAYLOAD`, `NAMES` and `ROUTES`. The first two point to the prepared training directory and the QALD-9 training file.

```bash
cargo build --locked --release --example public_kb
kb="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/public_kb"
fit=$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/fit.XXXXXXXX")
"$kb" "$TRAINING_WORK" fit-selector "$TRAIN" "$PAYLOAD/model.json" "$PAYLOAD/vec" "$fit/selector"
export SELECTOR="$fit/selector"
export ANSWER="$SELECTOR/answer.json"
bash benches/bekko/deliberation/recall.sh
```

To skip training, set `SELECTOR="$PWD/evidence/zipper-selector"` and export it before running the script. The [runner](benches/bekko/deliberation/recall.sh) uses loopback RustFS by default. Set `DISK_CONTROL=1` with the matching smaller inputs for the control. It writes fresh raw rows, grades and a report to a private output directory. The reference answers enter only at grading time during evaluation.
