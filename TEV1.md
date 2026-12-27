# Choosing RDF paths with a local decision model

The [autonomous zipper](ZIPPER.md) can ask a model to choose among paths it has already found. The model gets a question and oriented path descriptions. It can abstain. Only SPARQL execution on a configured source can produce values. This option does not affect ordinary SPARQL, the storage format, or the server.

See [predicate discovery and backtracking](DIRECTIONS.md) for manual graph traversal and an optional earlier choice of directions. Both approaches were evaluated on the same RDF slice.

## Rust API

Attach a provider before starting a cursor. The existing [learned policy](POLICY.md) can be enabled independently. See the [tests](tests/zipper_decisions.rs) for executable examples using a deterministic provider.

```rust
use s3graph::zipper::{Ontology, SearchBudget, SemanticZipper, Source};
use s3graph::zipper::decision::{DecisionOptions, Tev1};
use std::time::Duration;

let model = Tev1::new("127.0.0.1:11434".parse()?, "tev1:0.8b")?;
let ontology = Ontology::new(schema);
let mut cursor = SemanticZipper::new(
    question, schema, hits, vec![Source::local(reader, graph)?], SearchBudget::default()
)?
.autonomous(&ontology)?
.with_decisions(&model, DecisionOptions {
    assess: false,
    ..Default::default()
})?;
let progress = cursor.think(Duration::from_secs(2))?;
let stats = cursor.decision_stats();
```

The [provider](src/zipper/decision.rs) uses [Ollama's Tev1](https://ollama.com/library/tev1) on a loopback socket with no proxy or redirects. Use a local model and disable cloud access in the serving process. The application does not download a model. Model weights and the serving process are outside the zipper cache budget. A custom DecisionModel can run entirely in process.

## Decision and execution

1. After two neighborhood expansions, or earlier if out of moves or probes, consider pending proposals and the verified incumbent in score order. Keep up to six distinct descriptions. Each includes the starting node, edge labels, directions and a schema endpoint type or datatype when available. Equal descriptions share a bonus. No proposed result set or reference answer is supplied. A path description may still expose entity names from the graph. Skip the model with fewer than two descriptions or questions longer than 4,096 bytes.
2. One Choice request returns a distribution over the listed paths and abstention. A tie or winning abstention leaves scores alone. Otherwise the bonus is 0.30 times the difference between first and second probability, counting abstention as a competitor.
3. Optional assessment sends the winning path and question in a second request. It checks relevance with a Noul and completeness with a three-level Score. Divide the score by two. Both quantities must exceed 0.5. Multiply the bonus by their product. These are model outputs without calibration on QALD.
4. The [cursor](src/zipper/agent/decide.rs) adds the bonus to the selected proposals, the priority of matching moves, or both. It makes no new path from the model response. The read budget, existing verification rules and graph scope still apply. A preference for an absent edge cannot fabricate an answer. A path discovered later can still win.
5. The provider shares the cooperative time budget, with a 30 s ceiling per HTTP call and a 64 KiB response limit. A paused cursor retains a completed choice while assessment is outstanding. An interrupted call can be retried on resume. Invalid responses and non-timeout transport failures surface as errors. Request count includes attempts. The model is off unless explicitly attached.

## Experiment

The paired control is the autonomous zipper with the learned E5 path score, 16 probes and a 30 s budget per question. All 150 English QALD-9 test questions use the same shared **question-derived DBpedia slice**, 22,666 source rows plus 31,050 ontology rows in 151 sections, 18,914,844 bytes including the catalog. This is exploratory development data. Results do not establish generalization or performance on full DBpedia or a remote object store.

Initial retrieval, the 1,459 frozen anchor hits, question embeddings and training are shared with [the policy replay](POLICY.md#reproduce). No weights changed. The additional [anchor planner](ANCHORS.md) control expands the pool with entities, ontology and diversity before learned planning. Its candidate access and planner differ from the paired control. The answer key is only used after inference.

The local model was tev1:0.8b, Q8_0, 833,594,080 bytes, Ollama 0.40.26. The [digests](evidence/tev1/summary.json) pin the weights and replay inputs. The original prompt asks explicitly about entity, direction and relation. We also tried a shorter lookup instruction with lettered options after seeing frequent abstentions. Both offer a none option. Both assessments use the same wording. See the exact requests in the provider source.

### Live model on local HTTPS RustFS

Each row gives the median of three fresh clients. F1 is the mean answer-set F1 on a 0–100 scale. Exact requires the whole reference set. Time is summed over 150 questions. P95 is the nearest-rank per-question value. GETs and bytes exclude one 45,375-byte catalog GET per process.

| Strategy | F1 | Exact | Time s | P95 ms | GETs | Bytes | Client RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| Autonomous zipper | 20.21 | 23 | 0.572 | 11.49 | 471 | 18,709,042 | 105 |
| Zipper + rank, paired control | 20.48 | 23 | 0.588 | 11.47 | 480 | 18,721,408 | 112 |
| Control + Choice | 21.15 | 24 | 27.262 | 212.31 | 480 | 18,721,408 | 79 |
| Control + Choice + assessment | 21.15 | 24 | 29.753 | 355.85 | 480 | 18,721,408 | 81 |
| Control + compact Choice | 20.88 | 24 | 23.271 | 185.52 | 476 | 18,720,772 | 91 |
| Control + compact Choice + assessment | 20.88 | 24 | 45.477 | 357.16 | 477 | 18,720,772 | 69 |
| Separate ranked planner | 20.55 | 23 | 0.414 | 6.54 | 494 | 18,616,132 | 109 |
| Separate ranked planner + expanded anchors | 21.67 | 24 | 0.997 | 13.95 | 522 | 18,689,762 | 151 |

The highest scoring Tev1 configuration gained one exact set and 0.67 F1 points over the paired control. Choice alone took 46.4 times the control's elapsed time. The separate anchor planner also found Berlin and the highest mountain in Germany, but lost one other exact set (question 8). The data favor leaving Tev1 opt-in.

| Live configuration | Calls | Path chosen | Bonus applied | Different answer sets¹ | Provider s | Model RSS MiB | RustFS RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| Choice | 145 | 17 | 17 | 3 | 26.09 | 1,265 | 116 |
| Choice + assessment | 162 | 17 | 9 | 2 | 28.83 | 1,267 | 119 |
| Compact Choice | 145 | 129 | 129 | 18 | 22.43 | 1,268 | 116 |
| Compact Choice + assessment | 274 | 129 | 41 | 3 | 44.59 | 1,268 | 120 |

¹ Sorted RDF strings, counting multiplicity, compared with the paired control. Five questions had fewer than two distinct options. A bonus can strengthen the current leader without changing the result. Query and answer hashes agreed for every live RustFS run and its matching recorded replay. No question timed out.

[Candidate lists and model outputs](evidence/tev1/cases.json) illustrate how these choices work.

- **Berlin, question 143.** The question asks for the area code. The original plan read the area, 891.7. Choice assigned 0.664 to the area code, ahead of 0.287 for abstention. The graph returned 030. This was the only F1 gain.
- **Constitutional monarchies, question 44.** Both compact variants lost partial credit, from 0.40 to zero. A text annotation displaced the government type relation. The original Choice kept the partial result.
- **Highest mountain in Germany, question 86.** The sixth option followed a redirect to Zugspitze. The original model preferred a page ID and the assessment gave that path 0.94 relevance. The model can be confident about a relation with the wrong answer type.

### Isolating the effect

The two live disk captures with assessment took 28.66 and 45.64 seconds for original and compact prompts respectively. We then replayed their recorded decisions for three fresh clients per arm and storage backend. This isolates the ranking and navigation effects without paying for inference again. Every replay still ran the RDF queries. Do not use these replay times as live model latency.

| Compact Choice replay | Changed move priorities | Different queries | Different answers | F1 | Disk ms | RustFS ms | GETs |
|---|---:|---:|---:|---:|---:|---:|---:|
| Control | 0 | 0 | 0 | 20.48 | 424.7 | 587.9 | 480 |
| Navigation only | 321 | 0 | 0 | 20.48 | 427.7 | 586.5 | 479 |
| Ranking only | 0 | 24 | 18 | 20.88 | 429.0 | 644.2 | 477 |
| Both | 321 | 24 | 18 | 20.88 | 422.0 | 583.2 | 476 |

We also forced each of the six positions in turn on disk. For every Choice request in the replay log, set probability one for the chosen position or abstain if that position is missing. Use the ranking-only arm, no assessment and the same maximum bonus of 0.30. Then grade each output independently. **Only as a diagnostic**, take the best F1 per question among the paired control and the six alternatives. This gives 23.18 F1 and 26 exact sets. Of 150 questions, 36 have any F1 variation across these seven outcomes, ten can improve and three can become newly exact. The three are Berlin, the highest mountain in Germany and the owners of Aldi. For Aldi the founders happen to match the key, which does not establish ownership. This [diagnostic](evidence/tev1/diagnostic.json) describes these specific interventions. It is neither a model result nor an upper bound on a search that generates different candidates.

### Measurement scope

There were 74 complete runs, 11,100 question executions, plus 900 separate forced-position trials. We used an Apple M3 running macOS 15.5, Rust 1.93.0 release builds and private HTTPS RustFS 1.1.0 servers on loopback. Each process used a fresh 64 MiB reader and reused it across questions. OS and service caches could remain hot. The two temporary storage instances each contained 152 objects. Both were emptied, checked and stopped. Control and recorded runs rotated order. The live configurations ran in separate batches on a shared machine, so small timing differences can reflect drift.

The timer includes question preparation with frozen vectors, traversal, model requests and decision logging, planning and verification. It excludes initialization, initial retrieval, E5 inference, model startup, output row serialization and grading. Median setup cost was 104 ms for the paired control and 201 ms for original Choice. Provider time includes the local HTTP exchange. The client peak RSS and physical footprint are from macOS time -l. Service RSS and CPU were sampled about every 230 ms during live runs. Model RSS sums the isolated Ollama process and its inference worker at each sample. These are separate, non-additive process measurements on unified memory. CPU time excludes GPU use. Lower client RSS in the longer model runs does not establish a memory saving. The control and original Choice client peak physical footprints were 93 and 103 MiB respectively.

After timing, we added a thread-safe log lock and ensured that granting extra probes between Choice and assessment cannot change the pending candidate list. With the final binary, all six recorded decision configurations reproduced the selected SPARQL, answer multisets, read counts and byte counts on disk across all 150 questions. These 900 regression checks are separate from the timing series.

## Reproduce

Prepare a fresh shared directory D using [the replay inputs](ZIPPER.md#repeat-the-replay) and [policy preparation](POLICY.md#reproduce). It should contain the RDF index and filters, ontology, questions, frozen anchors and vec directory. Set D to an absolute path. The extra anchor control needs the [wider pool and labels](ANCHORS.md) as well. All commands below are Bash. Use fresh output directories for each round.

```sh
cargo build --release --locked --example public_kb
bin="$PWD/target/release/examples/public_kb"
weights="$PWD/evidence/policy/model.json"
logs="$PWD/evidence/tev1"
backend=() # For local HTTPS RustFS, use backend=(--rustfs) with the routing setup.
run() {
    local out="$1"
    shift
    "$bin" "$D" policy-replay "$weights" vec "$out" --arm rank "${backend[@]}" "$@"
    "$bin" "$D" grade-live qald-test.json "$out/rows.jsonl" "$out/graded"
}
run baseline
run replay-long --decisions "$logs/long.jsonl" --choice-only
run replay-long-checked --decisions "$logs/long.jsonl"
run replay-short --decisions "$logs/short.jsonl" --choice-only
run replay-short-checked --decisions "$logs/short.jsonl"
for use in navigate rank; do
    run "only-$use" --decisions "$logs/short.jsonl" --choice-only --decision-use "$use"
done

# With the model already loaded on a private local Ollama server
endpoint=127.0.0.1:11434
run live-long --tev1 "$endpoint" --choice-only
run live-long-checked --tev1 "$endpoint"
run live-short --tev1 "$endpoint" --compact-prompt --choice-only
run live-short-checked --tev1 "$endpoint" --compact-prompt
```

Use [the private loopback setup](ANSWER_COST.md#reproduce) for RustFS. Run each storage configuration three times in fresh processes. The benchmark CLI records the question text, path descriptions, elapsed time and response in each output directory. Keep these logs private for private graphs. The supplied [original](evidence/tev1/long.jsonl) and [compact](evidence/tev1/short.jsonl) logs contain only input digests and typed decisions. Replay requires an exact SHA-256 match on the serialized Request including ordered paths and the optional assessment index. Missing keys, conflicting decisions for the same key and malformed distributions fail the run.

[Run records](evidence/tev1/runs.json) include process CPU, memory, setup, time, requests, reads, bytes, and changes relative to the paired control. [Per-question records](evidence/tev1/questions.csv.gz) use SHA-256 over compact UTF-8 JSON for a query string or null and the sorted answer strings preserving multiplicity. [Changed queries](evidence/tev1/changed.json) include the other control planners. [Aggregate metrics](evidence/tev1/summary.json) use online for live RustFS, live-disk for the two initial live captures and disk or rustfs for the repeated storage and replay controls. Only online and live-disk runs invoke a decision model.
