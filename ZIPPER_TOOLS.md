# Tev1 decisions inside a graph walk

The zipper can give a local decision model a short execution trace, ask it to inspect a relation, score real RDF statements, then let it choose the next step. This is an opt-in Rust API and a benchmark mode. The normal planner, HTTP server and storage format keep their defaults.

On our 150-question QALD-9 development slice, the complete loop returned **23 exact answers**, compared with **25** for the existing exploration policy. Its elapsed question time rose from **62.11 s to 122.59 s**. Supplying context only to a final filter reached 25 exact answers. Its apparent F1 gain includes a correct number obtained by counting the wrong entities.

## How to use it

Given a snapshot, graph IRI, starting node, question and ontology statements, attach a [decision provider](src/zipper/decision.rs) and a [fact scorer](src/zipper/decision_facts.rs) to the same cursor. Both can be the same Tev1 client.

```rust
use s3graph::zipper::{
    Exploration, Ontology, SearchBudget, SemanticZipper, Shapes, Source, decision::Tev1,
};
use std::time::Duration;

let tev = Tev1::new("127.0.0.1:11434".parse()?, "tev1:0.8b")?;
let ontology = Ontology::new(&schema);
let shapes = Shapes::from_ranges(&schema);
let mut z = SemanticZipper::new(
    question, &schema, &[], vec![Source::local(&snapshot.reader, graph)?],
    SearchBudget { max_probes: 64, ..Default::default() },
)?
.autonomous(&ontology)?
.with_predicates()?
.with_exploration(&tev, Exploration::default())?
.with_fact_tools(&tev, Some(&shapes), true)?;
z.focus(node);
let progress = z.think(Duration::from_secs(30))?;
let reviewed = z.reviewed_values();
println!("{:?}", z.exploration_trace());
if let Some(best) = progress.best {
    println!("{:?}", reviewed.as_ref().unwrap_or(&best.values));
}
```

The last argument of `with_fact_tools` controls whether the binary fact scorer sees the cursor state. Action selection sees the observations in either mode. Use `FactScope::ContextualWinner` with [select_facts](FACTS.md) after ordinary exploration to review only the final one-hop candidate. Direct Rust struct initializers for `Observation` and `FactRequest` now need `tools` and `context`, respectively. Use `None` to omit these fields on the wire.

### What the model can see and change

1. Rust pins the RDF source and loads up to four ranked directions at a focus. Each direction shows a predicate, orientation, endpoint example and page count. The model gets the question, current focus, last three path steps, up to four recent events (180 characters each), inspected neighbors, remaining turns and probes. With history disabled the recent event list is empty. The serialized observation limit is 16 KiB.
2. Tev1 chooses from the actions Rust offers on that turn. `Explore` previews an observed neighbor. `Follow` moves to it. `Back` restores the parent, dropping the child's active evidence while retaining recent history. `Discard` abandons current reviews. The model can defer. The benchmark permits one planner-selected lookahead on initial deferral.
3. `Inspect ontology` adds domain, range, inverse and available property implications plus optional SHACL class, datatype or node-kind hints. The benchmark derives hints from ranges and keeps the original ontology configuration. Callers can supply shapes and enable OWL expansion. Hints are advisory and do not certify that an edge conforms.
4. `Inspect` shares up to 16 observed edges of the first page using Rust reference counts. It asks one binary question per statement in a single request. The model receives labeled facts in RDF order. Rust validates the score count and range, accepts scores strictly above 0.5 and reports counts and up to three examples on the next turn. A failed or timed-out review cannot publish a result. A paused review can resume without choosing the same action again.
5. `Finish` requires a complete, nonempty review with an accepted edge. It promotes a candidate to the ordinary planner. Only the same verified, unsplit, one-hop winner can expose a separate reviewed projection. SELECT intersects verified values with accepted RDF endpoints. COUNT uses distinct accepted endpoints. ASK, joins, truncated pages and other winners retain the planner's answer. The original verified answer stays available. When the CLI applies a review it records the original query under `candidate_query`, since executing that query alone cannot reproduce the votes.

The [controller](src/zipper/agent/directions/explore/tools.rs) executes all actions. The model returns numeric decisions. It has no shell, arbitrary SPARQL execution or direct storage access. The default four turns bound action choices. Each inspection also consumes a model call. The controller shares the search deadline and probe budget.

## Measurements

The five variants used the same [DBpedia slice](FACTS.md#results), 150 English QALD-9 questions, 1,459 frozen anchor hits, E5 vectors and ranking policy. The slice has 51,551 visible triples across 151 sections. We reused the development questions. This measures answer selection on a question-derived slice and excludes fresh anchor retrieval, embedding inference and full DBpedia.

| Mode | What changes after the common setup |
|---|---|
| inspect | Existing backtracking explorer with automatic first lookahead on deferral. |
| narrow | Review the final verified direction with question, focus and facts. |
| contextual | Same filter with recent events, schema and the remaining budget. |
| plain | Choose actions and review facts during the walk. Fact scores use only question, focus and facts. |
| context | Same loop with the current observations also supplied to fact scoring. |

Each run had a 30 s per-question deadline, four decision turns and 64 search probes. The two post-search filters received one extra page probe and a 16-fact cap. In every variant 131 searches exhausted their probes, and 19 drained the frontier. The post-search pair saw identical candidate queries, and identical input facts in all 140 batches. The in-loop pair can diverge after the first differing vote. It tests the effect on the full policy.

### Live local Tev1 and isolated HTTPS RustFS

| Mode | Exact / 150 | Macro F1 × 100 | Total s | P95 ms | Action + review calls | Model s | Client RSS MiB | Model RSS MiB | RustFS RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| inspect | 25 | 22.26 | 62.11 | 644 | 233 + 0 | 61.06 | 67.0 | 1287 | 145 |
| narrow | 25 | 21.56 | 92.66 | 1118 | 233 + 140 | 90.11 | 67.8 | 1281 | 106 |
| contextual | 25 | 22.43 | 100.12 | 1102 | 233 + 140 | 98.38 | 69.6 | 1277 | 172 |
| plain | 24 | 20.86 | 115.74 | 1395 | 347 + 104 | 114.73 | 84.5 | 1278 | 118 |
| context | 23 | 21.17 | 122.59 | 1381 | 343 + 97 | 121.43 | 78.4 | 1278 | 136 |

One live run per mode on a shared Mac. Time sums the question timers with decision logging, excluding setup, final output serialization and grading. Model time includes local calls and logging. P95 is question 143 in ascending order. Each client had a fresh 64 MiB reader cache shared across its questions. The OS and model could stay warm. Some compilation overlapped. Client peak RSS comes from macOS time -l. Separate server and model RSS peaks were sampled at intervals of at least 230 ms. Model RSS sums Ollama and its worker at each sample. Memory peaks are not additive and GPU memory was not measured separately. Treat timing and RSS differences as indicative.

All five used 939 question GETs and 20,139,220 bytes plus one 45,375-byte catalog GET at open. The server held 152 objects totaling 18,914,844 bytes. Every isolated run verified the object inventory and removed its private objects and bucket.

### Decisions and errors

The complete loop reviewed 153 facts over 80 questions and accepted 125. It chose Finish 63 times. A reviewed projection applied on 36 questions, sometimes returning the same values. Tev1 followed eight times and requested schema hints three times. It selected Back on zero of seven offers and Discard on zero of 91 offers. Scripted [tests](tests/zipper_tools.rs) exercise both operations, snapshot isolation, malformed scores, interruption and resumption, and incomplete reviews.

The full loop changed 11 answer sets versus inspect. Three F1 scores changed, all downward. The [recorded traces](evidence/zipper-tools/traces.json) distinguish several failure modes.

- Q181 asked which countries the Yenisei flows through. The model selected source country and kept Mongolia alone. The original answer also included Russia.
- Q198 asked who Socrates influenced. The model selected people who influenced him.
- Q135 produced the same calendar date with a different lexical form, 2009-06-25 versus 2009-6-25. The existing grader counted this as a miss. We left scoring unchanged.
- Q101 explains the small apparent advantage of contextual over inspect. It accepted three Facebook founders when asked for the number of companies founded by the founder of Facebook. The number matched accidentally. On Q40 it dropped one of Queen Victoria's parents. A correct endpoint count cannot establish a correct path.
- Q73 inspected eight gold medal events and kept all eight. The baseline already counted eight.

### Replay without inference

Median elapsed seconds over three separate processes per backend and mode. Each request must match its complete recorded input hash. All six replays of each live treatment matched its ordered request hashes, trace and vote fingerprints, candidate queries, emitted queries and sorted answers. The 35 runs contain 5,250 graded executions of 150 distinct questions.

| Mode | Disk s | RustFS s |
|---|---:|---:|
| inspect | 0.462 | 0.718 |
| narrow | 0.479 | 0.676 |
| contextual | 0.474 | 0.692 |
| plain | 0.477 | 0.681 |
| context | 0.475 | 0.683 |

## Reproduce

Prepare an absolute input directory `D` following [the direction benchmark](DIRECTIONS.md#reproduce). From the repository root, use fresh output names. The example changes directory to `D`.

```bash
cargo test --locked --release --test zipper_tools
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
weights="$PWD/evidence/policy/model.json"
logs="$PWD/evidence/zipper-tools"

for mode in inspect narrow contextual plain context; do
    flags=(--arm rank --choice-only)
    case "$mode" in
        narrow|contextual) flags+=(--facts "$mode" --fact-limit 16 --fact-probes 1) ;;
        plain|context) flags+=(--tools "$mode") ;;
    esac
    "$bin" "$D" policy-replay "$weights" vec "replay-$mode" \
        --max-probes 64 --predicates \
        --explore backtrack --on-defer inspect "${flags[@]}" \
        --decisions "$logs/$mode.jsonl"
    "$bin" "$D" grade-live qald-test.json "replay-$mode/rows.jsonl" "replay-$mode/graded"
done
```

For live inference, replace `--decisions FILE` with `--tev1 127.0.0.1:11434` and a locally loaded model. Add `--rustfs` with the [private loopback setup](ANSWER_COST.md#reproduce) to exercise storage. We used Ollama 0.40.26 with tev1:0.8b Q8_0, cloud disabled, and RustFS 1.1.0. Full request logs may contain data from your graph. The compact replay files contain only request hashes and numeric outputs. Regenerate them after changes to prompts or the model.

See [inputs, model hash, flags and medians](evidence/zipper-tools/summary.json), [individual runs](evidence/zipper-tools/runs.json), [question records](evidence/zipper-tools/questions.csv.gz), [action availability](evidence/zipper-tools/usage.json), [paired scores](evidence/zipper-tools/paired.json) and [sample interactions](evidence/zipper-tools/traces.json).

For the same five modes with smaller local decision models, see the [Bekko comparison](BEKKO.md).
