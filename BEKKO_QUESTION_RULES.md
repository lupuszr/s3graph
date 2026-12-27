# How much do the English question rules help?

The comparison starts **after candidate retrieval**. Every arm receives the same frozen multilingual E5 anchors in the same order, the same question embeddings, the same trained path policy and the same live Bekko 17M checkpoint. It measures the effect of the hand-written features used during navigation, candidate ranking, verification and stopping. Upstream retrieval may still incorporate English text processing. This is a paired development experiment on QALD-9, with no claim about unseen questions or languages.

## What changes

[QuestionFeatures](src/zipper/mod.rs) is chosen before the first frontier is built. All modes pass the original question to the model. RDF verification runs on the same pinned graph as exploration.

* **English** uses the existing [language features](src/planner/vector/answer/language.rs). These include operator inference, number, interrogatives, type preferences, synonym mapping, suffix reduction, lexical overlap, mentions, predicate direction and the direct and early exit rules. This baseline includes the auxiliary-verb correction.
* **None** skips the question parser and removes lexical and type evidence, name bonuses, passive and inverse penalties, date and long-literal adjustments and the two language-dependent exits. It uses the ordinary endpoint projection. No replacement classifier supplies ASK or COUNT. The model can still choose among the offered directions and review facts. Beam selection, resource limits, depth costs, RDF validation and the initial E5 ranking are shared search mechanics.
* **ExactNames** is a separate diagnostic. It restores only whole sequences of lowercased alphanumeric tokens for named endpoints, using the IRI words or an available English or untagged RDF label. It has no stemming, synonym list, partial match, type inference or operator inference.

The comparison measures this bundle. It cannot isolate the contribution of a particular suffix or synonym. To separate operator effects, the [postprocessor](benches/bekko/deliberation/heuristics.mjs) counts reference questions containing COUNT anywhere, including nested aggregates and HAVING, separately from booleans and remaining queries. The gold file is read after inference. All 150 questions, including empty results and resource stops, stay in the denominator.

## Reproduction

Prepare the pinned inputs and runtime as described in [the deliberation benchmark](BEKKO_DELIBERATION.md#reproduce). Each output directory must be new. For the full run, the verified mirror in the prepared directory builds the entity index at startup. Query reads use the local HTTPS RustFS endpoint. Each arm starts a new reader and model process. The 64 MiB reader cache stays warm across questions in that arm. The filter bank and the exact entity index are separate allocations. The index vocabulary consists of named endpoints from all frozen anchors in this workload. Unknown terms use normal routing. No gold answers enter this index.

```sh
cargo build --locked --release --example public_kb
node benches/bekko/deliberation/run.mjs "$PREPARED" "$PAYLOAD" "$RUNTIME" pair full rustfs --heuristics
node benches/bekko/deliberation/summary.mjs "$PREPARED/pair" > pair.json
node benches/bekko/deliberation/heuristics.mjs pair.json "$PAYLOAD/qald-test.json" > changes.json
```

For the local control use the 151-section fixture as `PREPARED` and replace `full rustfs` with `small disk`. Use `--heuristics-names` to add the third arm or `--heuristics-walk` to turn off the additional routing optimizations in both arms. Pass an earlier summary as the third argument of `heuristics.mjs` to assert repeatability of the two main arms, including selected query and answer hashes, F1, exact matches, read counts and stop reasons.

The default pair enables entity routing, direct-first verification, verified exit, model-guided first direction, batched expansion and a separate cumulative allowance of 128 physical exploration reads. The two text-based exits cannot trigger without the required lexical evidence. Verification can spend additional reads. The overall cooperative budgets are 64 probes, 8,192 GETs, 256 MiB of reads and 90 seconds per question. The runner uses the model during the walk, with no additional terminal vote. Timings exclude setup, index construction, frozen candidate retrieval, E5 inference, model startup and grading.

## Local control

The 51,551-triple control is a small graph. All arms use its own frozen anchors. Its scores cannot establish the result for the full snapshot.

| Mode | Exact / 150 | Macro F1 / 100 | Exact / 134 without ASK or COUNT | Reads | Model calls |
| --- | ---: | ---: | ---: | ---: | ---: |
| English | 25 | 21.03 | 24 | 846 | 1,060 |
| None | 20 | 17.36 | 20 | 733 | 1,181 |
| ExactNames | 20 | 17.93 | 20 | 831 | 1,138 |

Exact name matching alone fixed questions 164 and 174 and lost 25 and 38 relative to None. The two main arms were both exact on 18 questions and both missed 123. For the 134 questions outside the boolean and COUNT groups the English and None arms scored 22.80 and 19.44 macro F1, respectively. All four boolean questions were missed in both arms.

English triggered 12 early exits (three direct, nine lazy). Eight returned the reference answer set. On that subset each arm had one exclusive exact match. The early exits did not by themselves account for the full five-answer advantage.

The answer sets changed on 84 questions. F1 improved on 11 and declined on two when the English rules were enabled. Seven became exact and two lost an exact match. The two-sided exact paired test on these nine discordant outcomes gives p = 0.180. This is weak evidence about the direction of a change on new questions. Repeating the same questions checks reproducibility and does not increase the sample size.

* On question 45 the rules selected Lincoln's place of death. Without them the chosen property was his death date.
* On question 8 the rules followed the inverse of foundedBy from Intel. The other arm correctly returned Gordon Moore and Robert Noyce via founders.
* Question 22 asks about grandchildren. The English arm read a children literal equal to the reference number, 4. This is an accidental exact match. Retain it in the standard answer-set score and treat it as a reasoning error.

A [control without the new routing optimizations](evidence/bekko-deliberation/question-rules-walk.json) also returned 25 versus 20 exact, with macro F1 of 21.48 versus 17.36. The initial [paired runs](evidence/bekko-deliberation/question-rules-small.json) reproduced the same query and answer hashes, stops and read counts for every arm-question pair. [Paired differences](evidence/bekko-deliberation/question-rules-small-paired.json) include IDs and the operator breakdown. These metrics use the project's local answer-set evaluator, which ignores literal datatype and language when comparing values.

## Which information was available?

The offline audit parses the reference SPARQL with the existing QALD repairs and aligns the input by question ID, text, catalog, frontier and ranking digest. It does not modify or re-rank any candidates. The single-pattern group requires one named endpoint and a fixed predicate. Its 49 questions exclude the literal-bound Rodzilla query. A focus match locates the named endpoint on either side of a fact. A directed match also requires the reference predicate and orientation incident to that endpoint.

| Candidate set | Focus present / 49 | Directed relation present / 49 | All expected IRIs present / 102 |
| --- | ---: | ---: | ---: |
| [Control](evidence/bekko-deliberation/coverage-small.json), before ranking | 47 | 28 | 28 |
| Control, top ten | 46 | 21 | 23 |
| [Full index](evidence/bekko-deliberation/coverage-full.json), before ranking | 47 | 28 | 28 |
| Full index, top ten | 46 | 21 | 23 |

On the full input, 25 of those 49 questions had the focus in the top ten without the reference relation in the right direction. This is where walking beyond the seeds can help. These are initial candidate measurements only. Equivalent predicates can answer the question, and the right predicate alone does not establish completeness.

On the control, 123 questions were missed by both main arms. Cross-checking against the [previous RDF census](BEKKO_LOSSES.md) with identical pins, 82 of those 123 expect only IRIs. Of the 82, 47 have no expected IRI anywhere among the subjects and objects of the control graph, 19 have a proper subset and 16 have all. The other 41 questions require a different diagnostic. The reference query itself returned the expected set for eight of the 123 misses. This observation applies only to the small graph.

```sh
# Run after the walk. The reference data is never an input to the model.
target/release/examples/public_kb "$PREPARED" question-coverage "$PAYLOAD/qald-test.json" "$PWD/coverage.json"
node benches/bekko/deliberation/coverage.mjs coverage.json pair.json
# On the matching small fixture only, cross-check the archived full scan of the slice.
node benches/bekko/deliberation/coverage.mjs evidence/bekko-deliberation/coverage-small.json \
  evidence/bekko-deliberation/question-rules-small.json evidence/bekko-losses
```

## UDPipe as extra decision context

The [standalone Rust experiment](benches/bekko/udpipe/src/main.rs) uses [udpipe-rs](https://docs.rs/udpipe-rs/0.2.0/udpipe_rs/) with its native C++ UDPipe 1 engine. [UDPipe](https://ufal.mff.cuni.cz/udpipe/1/users-manual) tags tokens and predicts dependency edges using a neural classifier. It receives only the question text and supplies no RDF predicates, operations or query text. The [UD 2.5 models](https://ufal.mff.cuni.cz/udpipe/1/models) are distributed under CC BY-NC-SA. They stay outside the repository and the database build.

A separate local process parses each question once. The original question and observations stay in the decision state. The [bridge](benches/bekko/serve.mjs) adds a string of `relation(head lemma, dependent lemma)` entries before rendering the model input. Head IDs are local to each sentence. The walker and the E5 embeddings are unchanged. The same parse is reused for every decision about that question. This experiment tests a frozen Bekko checkpoint reading serialized syntax. It does not test a planner trained to use dependency trees.

Use the matching 151-section control and three directories from the reproduction section. The runner checks the input and model digests, verifies that each model call has a parse, and fails if a prefix reaches the tokenizer limit. The following example downloads the model from the [UD 2.5 mirror](https://github.com/jwijffels/udpipe.models.ud.2.5). All inference runs locally.

```sh
model=english-ewt-ud-2.5-191206.udpipe
curl -fsSL "https://raw.githubusercontent.com/jwijffels/udpipe.models.ud.2.5/master/inst/udpipe-ud-2.5-191206/$model" -o "$model"
echo "784bd0fa85e3d831fd02a55290d0acfd05c953159dc38cc33d52e1b28add9957  $model" | shasum -a 256 -c -
cargo run --locked --release --manifest-path benches/bekko/udpipe/Cargo.toml -- \
  "$model" "$PREPARED/english.json" > parse.json
export S3GRAPH_UDPIPE_CONTEXT="$PWD/parse.json"
bench=benches/bekko/deliberation
node "$bench/run.mjs" "$PREPARED" "$PAYLOAD" "$RUNTIME" forward small disk --udpipe
S3GRAPH_UDPIPE_REVERSE=1 node "$bench/run.mjs" "$PREPARED" "$PAYLOAD" "$RUNTIME" reverse small disk --udpipe
node "$bench/summary.mjs" "$PREPARED/forward" > forward.json
node "$bench/summary.mjs" "$PREPARED/reverse" > reverse.json
node "$bench/heuristics.mjs" forward.json "$PAYLOAD/qald-test.json" reverse.json > paired.json
```

The English EWT model occupied 16,309,608 bytes. One invocation on 150 questions took 640 ms to load the model and 342 ms to parse and format 1,291 tokens. Median parse time was 2.13 ms and p95 was 3.76 ms. The separate parser process peaked at 179.05 MiB RSS on macOS. It exited before starting the walk. The walk timings below include the extra inference context. They exclude parsing.

The Serbian SET model was used for two smoke checks only. For “Ko je osnovao Intel?” it returned `nsubj(osnovati, ko)` and `obj(osnovati, Intel)`. For “Gde radi Pera?” it tagged `radi` as a case marker. These two samples give no estimate of Serbian accuracy.

### What the parser predicts

Both pinned models contain a projective transition classifier. The classifier reads embeddings for the word form, universal part of speech, morphological features and dependency label at 18 positions in the parser state. Each position contributes 50 + 20 + 20 + 20 values. Its 1,980 inputs feed one 200-unit tanh layer. One output scores SHIFT and two per label score a left or right arc. Only legal transitions can be taken.

These counts are from the embedded Parsito v2 model blocks in the two UDPipe 1 files. The two dense matrices include the bias rows. The parameter counts cover only the dependency parser, excluding tokenization, tagging and lemmatization.

| File | Labels | Matrix shapes | Embedding parameters | Total parser parameters |
| --- | ---: | --- | ---: | ---: |
| English EWT | 49 | 1,981 × 200 and 201 × 99 | 497,200 | 913,299 |
| Serbian SET | 34 | 1,981 × 200 and 201 × 69 | 345,930 | 755,999 |

The English model SHA-256 is pinned in the runner. The Serbian model was `serbian-set-ud-2.5-191206.udpipe` with SHA-256 `de200d0850339f30d751122242acec1cedf46fa3f0833a14d9d8ce5f308e1590`.

### Decision results on 51,551 triples

The [in-process transition experiment](ZIPPER_TRANSITIONS.md) reuses both controls without UDPipe and trains a small Rust network to choose legal zipper moves.

Each arm ran twice, once in [forward](evidence/bekko-deliberation/udpipe-small.json) and once in [reverse](evidence/bekko-deliberation/udpipe-small-reverse.json) arm order. The [paired checks](evidence/bekko-deliberation/udpipe-small-paired.json) reproduced the query and answer hashes, stop reasons, physical reads and scores on all 600 arm-question pairs.

| Input to the walk | Exact / 150 | Macro F1 | Median ms, forward / reverse | Model calls | Disk reads |
| --- | ---: | ---: | ---: | ---: | ---: |
| No question rules | 20 | 17.36 | 133.7 / 124.9 | 1,181 | 733 |
| No question rules + UDPipe | 19 | 16.83 | 157.7 / 155.2 | 1,198 | 743 |
| English rules | 25 | 21.03 | 132.9 / 122.8 | 1,060 | 846 |
| English rules + UDPipe | 23 | 20.05 | 161.5 / 164.9 | 1,102 | 845 |

The first decision had identical choices, state and instructions within each pair before the bridge added the parse. Counting abstention as an option, the highest-scoring choice changed on 72 of 150 first calls without rules, and on 68 of 140 with rules. Ten questions with rules skipped the model. All 2,300 calls across the two parser arms received the parse in each run. The longest prefix was 466 of 4,096 tokens.

Only six final answer sets changed without rules. Question 122 switched to Lincoln's spouse and became exact. Question 143 switched from Berlin's area code to its postal code, and question 38 reversed a country relation. Both lost exact matches. With the rules active, seven answer sets changed, with two exact losses and zero exact gains. A first vote can change without producing a different final answer after search, ranking and verification. These small paired differences do not establish a general effect of syntactic parsing. The extra context increased median walk time in both orders. It remains an opt-in benchmark.

## Full DBpedia on RustFS, question rules only

This separate [paired run](evidence/bekko-deliberation/question-rules-full.json) completed all 150 questions twice against 3,080 sections with 2,542,400,441 indexed records. Neither arm used UDPipe. Both used the same initial candidates and 128-read exploration policy. The [differences by ID](evidence/bekko-deliberation/question-rules-full-paired.json) use the same local evaluator as the control.

| Question features | Exact / 150 | Macro F1 | Median seconds | Total query seconds | S3 GETs | S3 bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| English | 25 | 20.64 | 2.084 | 505.5 | 30,745 | 558,761,242 |
| None | 21 | 17.41 | 2.880 | 554.9 | 28,645 | 615,796,346 |

Both arms were exact on 20 questions. The English features gained five exact answers and lost one. Both missed 124. This gives a two-sided exact paired p-value of 0.219. The exploration allowance stopped 138 walks with rules and 148 without them. The English arm had ten verified exits and each arm drained two searches. These results therefore depend on the particular search budget.

Startup took 3,068 s with rules and 2,098 s without, including 2,458 s and 1,645 s building the same 29,870,179-byte entity index. The index held 1,169 named endpoints and 299,340 postings. The query figures exclude this one-time setup. A separate workload shared the guest during the experiment. The difference between these single timing passes cannot establish a speedup due to language features.
