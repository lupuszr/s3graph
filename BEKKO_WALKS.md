# Training on executed RDF walks

The [follow-up on stopping decisions](BEKKO_REWARDS.md) compares realized answer quality and the cost of further exploration on the same menus.

The original Bekko 17M checkpoint still produced the most exact answers. Using real walks recovered two exact answers lost by [training on simulated decisions](BEKKO_FIT.md). A follow-up with reweighted decisions recovered a third. All variants are opt-in benchmark configurations.

## Main comparison

We reran the original checkpoint and the previous two-head fit alongside three new variants. Each row summarizes three fresh model processes and three fresh readers on the same isolated HTTPS RustFS 1.1.0 server. Run order varied. This is the same [150-question English QALD-9 development replay](BEKKO.md#experiment) with 1,459 frozen anchor hits, 51,551 visible triples, the same E5 vectors and ranker, 64 probes, four turns and in-loop reviews. The controller and planner were unchanged.

| Training | Exact / 150 | Macro F1 × 100 | Seconds | P95 ms | Calls | GETs | Client / model / storage MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| Original | 25 | 21.48 | 10.961 | 130.3 | 568 | 945 | 105.6 / 298.4 / 122.9 |
| Simulated decisions, both | 21 | 19.70 | 10.662 | 122.5 | 490 | 946 | 103.8 / 306.3 / 123.8 |
| Walks, Choice | 23 | 20.48 | 8.964 | 92.6 | 432 | 938 | 113.4 / 295.0 / 123.4 |
| Walks, Noul | 23 | 20.48 | 11.051 | 120.4 | 566 | 945 | 115.8 / 348.6 / 123.0 |
| Walks, both | 23 | 20.48 | 8.968 | 94.9 | 434 | 938 | 110.6 / 307.8 / 125.6 |

Seconds are the median sum of question timers, including local inference. Startup, initial anchor retrieval, E5 encoding and grading are excluded. P95 is the median of the three per-run P95 values. Each open adds a 45,375-byte catalog GET. Question reads transferred 20,175,755 bytes for the original and 20,127,020 for both new heads. The client column uses peak RSS. Separate model and storage RSS samples every 230 ms can miss peaks and should not be summed. These are small timing samples on a shared Mac.

With both heads trained, elapsed time fell 18.2% relative to the original. The controller followed 183 edges, returned 70 times and voted on 31 facts, versus 90, 6 and 231. It never chose Finish. The original chose Finish 25 times and used the review in 13 final answers. Six answer sets changed, two lost F1 and four tied. The new model actually inspected and accepted Berlin's area code but never finalized that review. The planner returned the city's area. The second regression added China and Shunyi District to Beijing for a question asking for a city.

## Why reweight the decisions

We introduced this diagnostic after observing the first comparison. In training, Defer beat Finish in 353 comparisons while Finish beat Defer in 84. Follow also benefited from having multiple possible continuations. We matched the total training weight of each pair of opposite action preferences to the smaller count. Unopposed comparisons received zero weight. Within-action comparisons kept their weight. We normalized the remaining weights and left validation and the fact head unchanged.

| Second series, 3 runs per variant | Exact / 150 | Macro F1 × 100 | Seconds | P95 ms | Finish | Reviews used | GETs |
|---|---:|---:|---:|---:|---:|---:|---:|
| Original, rerun | 25 | 21.48 | 10.731 | 114.8 | 25 | 13 | 945 |
| Matched Choice | 24 | 21.15 | 9.931 | 118.0 | 10 | 3 | 929 |
| Matched Choice and trained Noul | 24 | 21.15 | 10.187 | 117.6 | 18 | 4 | 929 |

The joint variant recovered Berlin's telephone code. The only remaining F1 loss versus its concurrent control was the Air China question. The matched Choice layer scored 147/226 validation pairs, below the unweighted 164/226 despite the better final result. This diagnostic provides no evidence that training improved QA over the original. See the [training counts](evidence/bekko-walks/matched/training.json), [nine individual runs](evidence/bekko-walks/matched/runs.json), [paired answers](evidence/bekko-walks/matched/paired.json) and [question measurements](evidence/bekko-walks/matched/questions.csv.gz).

## What the model learned from

The [Rust collector](examples/public_kb/policy/walks.rs) excludes normalized matches to evaluation questions and duplicate training texts. It reads the first resource constant in each parsed training query as a privileged starting point. It takes the first outgoing literal when available, otherwise the first outgoing or incoming object edge. The training graph uses only real DBpedia 2016-10 rows. It retains up to 192 object edges per direction at each root, 16 per direction at up to eight adjacent entities per root and 128 outgoing literal edges per root, in source order. A shared graph can expose additional edges collected for other roots.

Of 408 source questions, 354 had a usable start and reference set, 346 had a seed in this graph and 127 had multiple reference answers. Training used 268 questions and validation 78, grouped by normalized starting IRI. Both splits share one 62,024-triple training graph and a preexisting E5 ranker. The split evaluates the decision heads only. The evaluation graph is separate, although both graphs describe DBpedia and facts may overlap. The final 150 questions have been used repeatedly in development.

Each rollout starts a new Rust zipper. The collector records delegation and selected alternatives from its real menu. It explores up to four root reviews, one follow, one lookahead, a possible return, two deeper reviews per focus and an available Finish. For a committed review, it reruns the same path while rejecting one fact at a time. Losing the last accepted fact can remove Finish, in which case the controller delegates. The training driver sees only menu indices and the vote to omit. It receives no reference answers.

We grade the complete returned set by F1. Each move receives the highest observed F1 among its explicit continuations with unchanged votes. We compare only actions tested at the same prefix. Ties and untried moves produce no pair. A fact label requires a change in F1 when omitting that vote. Conflicting labels for the same question, focus and fact are discarded. These are bounded scripted alternatives, not exhaustive search or on-policy rollouts. The best observed continuation can favor actions with more explored descendants.

The run executed 14,639 walks, 3,580 with a return and 8,077 with a vote omitted. Only 168 questions yielded any informative preference or vote. For 52 questions at least one walk did better than initial delegation. The encoder stayed frozen. As in the earlier experiment we fitted two 256-weight layers from the original checkpoint. Choice used 925 training comparisons and 226 validation comparisons. Noul used 516 training votes and 116 validation votes. The unweighted heads improved validation accuracy from 109 to 164 correct choices and from 69 to 77 correct votes. Higher accuracy on these local comparisons did not transfer to higher final answer accuracy.

## Reproduction checks

Preparing the training index took 37.1 s. Executing the training and validation walks took 44.7 s. Feature extraction, fitting and export checks for the first unweighted run took 36.1 s with a peak RSS of 470 MiB.

We repeated all 14,639 walks after removing an extra JSON serialization step. The largest change in a recorded reward was 1.11 × 10⁻¹⁶. The derived training examples and both sets of fitted weights were byte-identical. Replaying the seven distinct policies from disk reproduced the answers, queries and navigation events for all 3,600 live question executions across both series. The [verification record](evidence/bekko-walks/reproduction.json) includes the input and output hashes.

## Reproduce

Prepare the absolute evaluation directory `D` as in [the original benchmark](BEKKO.md#run-locally). Replaying the stored decisions needs only Rust and the frozen inputs.

```bash
cargo build --locked --release --example public_kb
bash benches/bekko/fit/replay.sh --walks "$D" replay-walks
```

To regenerate training inputs, use the [QALD-9 train file](https://github.com/ag-sc/QALD/blob/master/9/data/qald-9-train-multilingual.json), decompressed [object mappings](https://downloads.dbpedia.org/2016-10/core-i18n/en/mappingbased_objects_en.ttl.bz2), compressed [literal mappings](https://downloads.dbpedia.org/2016-10/core-i18n/en/mappingbased_literals_en.ttl.bz2) and the same local [E5 query adapter](POLICY.md#reproduce). Set `TRAIN`, `OBJECTS`, `LITERALS` and `E5_QUERY` to absolute paths. Check the [input hashes](evidence/bekko-walks/inputs.json). Use a new private directory and the Node runtime from the [first fit](BEKKO_FIT.md#reproduce).

```bash
bin="$PWD/target/release/examples/public_kb"
work=$(mktemp -d "$PWD/target/walks.XXXXXXXX")
cp "$D/english.json" "$D/ontology.nt" "$work/"
"$bin" "$work" trace-prepare "$TRAIN" "$OBJECTS" "$LITERALS" "$E5_QUERY"
"$bin" "$work" trace-rollouts "$PWD/evidence/policy/model.json" "$D/vec" trials.jsonl
fit=benches/bekko/fit
node --test "$fit"/*.test.mjs
node "$fit/fit.mjs" "$runtime" "$work/trials.jsonl" "$D/english.json" "$work/learned" --walks
node "$fit/fit.mjs" "$runtime" "$work/trials.jsonl" "$D/english.json" "$work/weighted" --matched
```

For live inference, follow the [same export and serve instructions](BEKKO_FIT.md#reproduce) using [walk weights](evidence/bekko-walks/heads.json) or [reweighted parameters](evidence/bekko-walks/matched/heads.json). Keep the same plain review mode. The runtime verifies the exported checkpoint and the base model. There are no new runtime dependencies for s3graph.

See [training details](evidence/bekko-walks/training.json), [coverage](evidence/bekko-walks/coverage.json), [per-walk outcomes](evidence/bekko-walks/walks.csv.gz), [run order and medians](evidence/bekko-walks/summary.json), [live runs](evidence/bekko-walks/runs.json), [paired differences](evidence/bekko-walks/paired.json), [question measurements](evidence/bekko-walks/questions.csv.gz) and [the separate diagnostic](evidence/bekko-walks/matched/summary.json).
