# Inspecting RDF neighborhoods before choosing a path

The Rust [graph cursor](src/zipper/walk.rs) can list all visible outgoing and incoming predicates of a named node in a pinned graph. Follow one direction and request more pages until it is exhausted. The [autonomous zipper](src/zipper/agent/directions.rs) can use the same operations and optionally ask [Tev1](TEV1.md) which direction to prefer. Both features are opt-in. The ordinary SPARQL planner, server routes, stored data and existing zipper defaults are unchanged.

## Manual traversal

Given a snapshot, graph IRI, starting IRI and predicate IRI, the following visits one page, temporarily moves to a neighbor, then finishes the original scan.

```rust
use oxrdf::{NamedNode, Term};
use s3graph::zipper::{GraphCursor, SearchBudget, Source};
use std::time::Duration;

let mut cursor = GraphCursor::new(
    Source::local(&snapshot.reader, graph)?,
    NamedNode::new(start)?,
    SearchBudget { fanout: 64, max_probes: 64, ..Default::default() },
)?;
let time = Duration::from_secs(2);
let outgoing = cursor.outgoing_predicates(time)?;
let incoming = cursor.incoming_predicates(time)?;
let p = NamedNode::new(predicate)?;
let first = cursor.follow(&p, time)?;
if let Some(edge) = first.iter().find(|e| matches!(e.end(), Term::NamedNode(_))) {
    cursor.enter(edge)?;
    let nearby = cursor.outgoing_predicates(time)?;
    assert!(cursor.back());
}
while let Some(page) = cursor.expand(time)? {
    // Consume the next page of the same predicate at the original focus.
}
let reverse = cursor.follow_inverse(&p, time)?;
```

- `follow` returns edges. `enter` moves the focus to a named endpoint. Literal and blank endpoints can appear in pages. Only IRIs can be focused. `back` restores the parent and its continuation, costs nothing and returns false at the root. `focus` resets the path. Neither operation resets the budget.
- Each inventory and each page costs one logical probe. A probe can require zero or many physical reads. The two inventories cost two probes even if the node has no predicates. On exhaustion, `grant_probes` can increase this cap without raising the time, byte, memory or request limits. An interrupted read can require a retry. A successful inventory is complete. A memory or I/O error does not mean the list was empty.
- A [local reader](src/query/neighbors.rs) visits routed SPO or OSP pages and applies the section's deletion masks before selecting distinct predicate IDs. IDs are local, so it resolves the predicate terms before merging across sections. It need not materialize every neighbor just to list predicates. A high-degree vertex can still require scanning many rows.
- The [source](src/zipper/source.rs) keeps one suspended local iterator and one lookahead row. Returning after an intervening scan can require reopening and skipping an offset. `Source::http(endpoint, version, graph)` uses DISTINCT for inventories and ordered pages with one lookahead, LIMIT and OFFSET. Every HTTP read checks the requested version. The endpoint must retain that snapshot. Resuming a deep offset may be expensive.
- The search memory budget covers retained payload estimates. It excludes reader caches, caller-owned pages, model processes, allocator overhead and temporary buffers. Deadlines are cooperative. See the [regression tests](tests/zipper_walk.rs) for masked rows, duplicate triples, historical reads, pause/resume and a node with 74 directions. Page size is independent of the number of distinct predicates.

## Model input and backtracking

```rust
let mut z = SemanticZipper::new(question, schema, hits, sources, budget)?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_direction_model(&model, 2, true)?;
let progress = z.think(Duration::from_secs(30))?;
let directions = z.direction_stats();
let navigation = z.navigation();
```

Without a provider the zipper orders directed predicates by its current path utility, lexical matches, ontology endpoint affinity, direction and an optional learned score. It surveys both directions once per selected (source, IRI). A node reached via multiple paths is surveyed on its first selected path. The node frontier still has a beam. All the directed predicates of a completed survey remain eligible until read or the search ends. A nonfinal page keeps its continuation with a small priority penalty.

The provider sees the question and a batch of 2–12 directed paths, with an additional abstention option. A path contains up to the last 96 characters of the starting label and traversed edges, then up to 152 characters for the next edge and expected type or the placeholder `value`. A focus with more than 12 options takes multiple calls. Each batch is judged independently. Only a winning direction receives a priority bonus of 0.30 times the margin over the runner-up, including abstention. Promotion also adds this bonus to the score of the observed proposal. A model preference cannot supply a missing RDF fact. The existing verifier executes SPARQL.

The second argument limits how many foci with multiple options get model calls. These can be different seeds. They need not be successive steps down one path. The independent probe budget can interrupt a survey or leave most directions unread. The third argument controls promotion. `false` still changes navigation. `with_paging()` instead continues the original unbound neighborhood without a predicate inventory. These modes cannot be combined with the older late decision hook.

The scheduler can return to another branch. The [navigation counter](src/zipper/agent.rs) records a shorter or divergent trail at the same root as `backtracked` and a root switch as `jumped`. Neither implies a decision by the model. Tev1 cannot explicitly request `back`. It sees neither previous failed probes nor a summary of sampled values or the remaining budget. The benchmark logs each request and its response in `decisions.jsonl`. It does not feed this history into the next call. Abstaining leaves existing scores alone.

## QALD-9 results

All 150 English questions use the same **question-derived DBpedia slice** as the [earlier late decision study](TEV1.md). It has 22,666 source rows and 31,050 ontology rows in 151 sections, 18,914,844 bytes with the catalog. We kept the same 1,459 frozen anchor hits, multilingual E5 vectors and learned policy. Only the separate anchor planner uses an expanded pool. These exploratory results measure the answer stage on this slice. Full DBpedia, unseen questions and WAN access remain untested here.

**The highest exact count was 25/150.** The two additional exact sets over the paired 16-probe control were the area code of Berlin and the number of moons of Mars. Against the older late decision with 16 probes the net gain was one exact set. More probes alone did not increase the control's exact count. The early model changed final scores when allowed to promote verified proposals. Changing navigation alone did not improve the exact count. Treat this as a small observed difference on a reused development sample.

### Live cost on private HTTPS RustFS

| Strategy | Probe cap | Exact | F1 | Calls | Model s | Total s | P95 ms | GETs | MB | Client MiB | Model MiB | RustFS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Ranked zipper | 16 | 23 | 20.48 | 0 | 0.00 | 0.616 | 11.8 | 480 | 18.72 | 111.5 | — | — |
| Late choice | 16 | 24 | 21.15 | 145 | 25.59 | 26.506 | 214.4 | 480 | 18.72 | 79.9 | 1262.9 | 136.5 |
| Early choice + promotion | 16 | 24 | 21.06 | 619 | 139.29 | 140.303 | 2242.3 | 771 | 19.12 | 51.2 | 1266.8 | 113.9 |
| Ranked zipper | 64 | 23 | 20.21 | 0 | 0.00 | 0.838 | 15.4 | 497 | 18.74 | 117.7 | — | — |
| Early choice + promotion | 64 | 25 | 21.73 | 703 | 159.61 | 161.058 | 2527.4 | 973 | 20.19 | 68.0 | 1269.4 | 160.7 |

Each live model row is one full run. The controls are medians of three fresh processes. F1 is mean answer-set F1 on a 0–100 scale. Time is summed across 150 questions. P95 is nearest rank. One 45,375-byte catalog GET per process is additional. Early choice with 64 probes took 6.1 times as long as late choice with 16. The local provider took 99.1% of that time. At the same 16-probe cap, early choice had the same exact count as late choice and slightly lower macro F1. Keep this experimental.

### Paired controls and frozen decisions

Only this table replays recorded decisions in place of model inference. Use it for ablations, storage costs and quality. Use the live table above for latency with a model. Each configuration had three runs per backend. The SPARQL and answer fingerprints for every question matched across repetitions and backends within each configuration. Replays of the three live configurations matched their respective live fingerprints.

| Strategy | Cap | Exact | F1 | Probes | Disk ms | RustFS ms | GETs | Decoded MB | Client MiB on RustFS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Ranked zipper | 16 | 23 | 20.48 | 2358 | 443.6 | 615.6 | 480 | 53.3 | 111.5 |
| One page of 256 | 16 | 23 | 20.48 | 2358 | 517.8 | 736.4 | 481 | 53.4 | 115.4 |
| Unbound continuation | 16 | 23 | 20.48 | 2396 | 424.0 | 597.7 | 472 | 49.9 | 109.4 |
| Predicate survey | 16 | 22 | 19.81 | 2393 | 309.6 | 492.7 | 773 | 46.4 | 105.8 |
| Late choice | 16 | 24 | 21.15 | 2358 | 449.8 | 595.1 | 480 | 53.3 | 110.6 |
| Early navigation only | 16 | 22 | 19.71 | 2393 | 335.5 | 517.9 | 771 | 46.4 | 106.5 |
| Early + promotion, one focus | 16 | 24 | 21.06 | 2393 | 330.5 | 525.6 | 771 | 46.4 | 106.4 |
| Early + promotion, two foci | 16 | 24 | 21.06 | 2393 | 344.8 | 552.5 | 771 | 46.4 | 105.6 |
| Ranked zipper | 64 | 23 | 20.21 | 5803 | 623.3 | 838.4 | 497 | 55.4 | 117.7 |
| Unbound continuation | 64 | 23 | 20.21 | 8784 | 731.0 | 877.8 | 498 | 56.1 | 115.6 |
| Predicate survey | 64 | 23 | 20.48 | 9087 | 447.9 | 649.7 | 946 | 53.2 | 113.7 |
| Late choice | 64 | 24 | 20.88 | 5801 | 645.0 | 825.6 | 497 | 55.4 | 115.0 |
| Early navigation only | 64 | 23 | 20.38 | 9087 | 485.7 | 705.4 | 973 | 53.2 | 114.7 |
| Early + promotion, one focus | 64 | 25 | 21.73 | 9087 | 507.9 | 709.1 | 973 | 53.2 | 113.6 |
| Early + promotion, two foci | 64 | 25 | 21.73 | 9087 | 485.9 | 709.4 | 973 | 53.2 | 114.2 |

For comparison the separate [expanded anchor planner](ANCHORS.md) returned 24 exact sets, F1 21.67, in 976 ms with 522 GETs. It uses a different pool and planner. No paid inference or cloud services were involved.

### Where decisions went

- At 16 probes, unbound paging continued 100 times across 93 questions. Eight answer sets changed from the control, with no F1 gains or losses. In the predicate-only arm 795 inventory probes found 6,906 directed predicates across the workload. At this budget that left only 1,598 value reads. The old unbound mode could collect many different relations in one probe. Even a complete inventory does not ensure complete value coverage.
- At 16 probes, early choice used 619 requests across 228 foci, compared 6,014 alternatives and recorded 73 positive margins. Only 13 requests included a visible path longer than one edge. At 64 probes it used 703 requests across 295 foci and compared 6,425 alternatives. The search hit the probe cap on 131 questions. Among 10,859 discovered directions it followed 78 of the 82 batch winners. The zipper changed branches within one root 380 times on 96 questions. These are scheduler decisions. Counts of expanded pages differ from those of the older unbound mode.
- At 64 probes, 621 of 703 calls favored abstention. For 95 of the 149 questions presented to Tev1 it abstained on every call. Only 78 requests included a visible prior edge. Comparing the first focus with the first two increased requests from 497 to 703 and changed one answer set without changing F1 or exact count. Repeated choices at different nodes do not necessarily provide feedback after a move.
- For question 122 about President Lincoln's wife, the two early runs showed the same 13 options to the model. One was `President Lincoln -[Wikipage redirect]-> value`. Neither batch showed the spouse. Tev1 abstained both times. At 16 probes the final plan returned Abraham Lincoln. At 64 the scheduler also explored the Abraham Lincoln root and verified Mary Todd Lincoln via spouse. The original ranked zipper already answered this correctly at 16 probes. This recovery cannot be attributed to model backtracking.
- Relative to the ranked 16-probe control, early choice with 64 changed 15 answer sets. Two became exact, the language question about Estonia gained partial credit and the constitutional monarchies question lost partial credit. No previously exact set was lost. The measured experiment does not evaluate a model that receives sampled neighbor values, prior failed branches or instructions to backtrack.

### Measurement details

We ran release binaries with Rust 1.93.0 on a shared Apple M3 with macOS 15.5. Local HTTPS RustFS 1.1.0 used isolated buckets and prefixes, each with 152 objects, cleaned and verified empty. A fresh 64 MiB reader cache served all 150 questions per process. OS and server caches could stay warm. Probe caps were cumulative per question. Page size was 64 except for the 256-row control. The default depth was three, node beam 32 and payload budget 4 MiB. Existing answer verification accepts at most 512 values. The time grant was 30 s per question.

Timers include frozen vector preparation, decision logging, traversal and answer verification. Setup, initial retrieval, model startup, E5 inference, writing final rows and grading are excluded. The client RSS and footprint come from macOS time -l. Live process RSS was sampled roughly every 230 ms. Model RSS sums the isolated Ollama and inference worker at each sample. Process peaks are separate and cannot be added to estimate concurrent memory. CPU times exclude GPU use. Short checks ran during some measurements. Small timing and memory differences are not conclusive.

The local decision model was tev1:0.8b Q8_0 on Ollama 0.40.26. See the [provider](src/zipper/decision.rs) for the exact question format. The evidence contains 96 fresh-client runs with the model disabled or replayed, three main live runs (`final-late`, `final-walk`, `high-walk`) and two earlier pilots (`live-late`, `live-walk`). There were 15,150 scored executions. The pilots preceded a local iterator optimization and a guard against requesting choices with no remaining probes. Their timing is excluded from the tables. The early pilot made three additional calls and matched the final SPARQL and answers. The late and one-focus 64-probe replay controls ran as a separate batch. The late hook uses the `requests` field in the evidence. The early hook uses `calls`.

## Reproduce

Prepare `D` as in the [zipper replay](ZIPPER.md#repeat-the-replay) and [policy preparation](POLICY.md#reproduce). Use the same frozen anchors, E5 vocabulary, ontology, filters and catalog. See [input SHA-256s and exact flags](evidence/directions/summary.json). Run from the repository root with an absolute `D`. The example changes directory into `D`. Choose new output names each round.

```bash
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
weights="$PWD/evidence/policy/model.json"
logs="$PWD/evidence/directions"
storage=() # Or storage=(--rustfs) with the private HTTPS loopback setup
run_direction_case() {
    local out="$1"
    shift
    "$bin" "$D" policy-replay "$weights" vec "$out" --arm rank "${storage[@]}" "$@"
    "$bin" "$D" grade-live qald-test.json "$out/rows.jsonl" "$out/graded"
}
run_direction_case wide --fanout 256
for n in 16 64; do
    decisions="$logs/walk.jsonl"
    if [[ "$n" == 64 ]]; then decisions="$logs/high.jsonl"; fi
    run_direction_case "old-$n" --max-probes "$n"
    run_direction_case "paging-$n" --max-probes "$n" --paging
    run_direction_case "predicates-$n" --max-probes "$n" --predicates
    run_direction_case "late-$n" --max-probes "$n" --choice-only --decisions "$logs/late.jsonl"
    flags=(--max-probes "$n" --predicates --choice-only --decisions "$decisions")
    run_direction_case "first-$n" "${flags[@]}" --direction-rounds 1
    run_direction_case "navigation-$n" "${flags[@]}" --decision-use navigate
    run_direction_case "two-$n" "${flags[@]}" --direction-rounds 2
done

# For the separate expanded-pool control, prepare the label index and pool first.
"$bin" "$D" anchor-replay anchors --ranked --entities --ontology --diversity "${storage[@]}"
"$bin" "$D" grade-live qald-test.json anchors/rows.jsonl anchors/graded

# Live runs require a local Ollama service with tev1:0.8b already loaded.
model=127.0.0.1:11434
run_direction_case live-late --tev1 "$model" --choice-only
for n in 16 64; do
    run_direction_case "live-$n" --predicates --choice-only --direction-rounds 2 \
        --max-probes "$n" --tev1 "$model"
done
```

Use the [private RustFS setup](ANSWER_COST.md#reproduce) and [expanded label pool](ANCHORS.md) as applicable. Keep raw live logs private for private graphs. In replay the provider requires the SHA-256 digest of the full serialized input including ordered alternatives. Missing, malformed or conflicting decisions fail. Multiple identical requests with the same distribution can share a row. The three frozen logs hold only hashes and distributions. A different candidate pool, ordering, model prompt or graph requires fresh decisions.

[Individual runs](evidence/directions/runs.json) and [per-question results](evidence/directions/questions.csv.gz) contain costs and query and answer fingerprints. The latter hash compact UTF-8 JSON for the SPARQL string or null, and the sorted answer strings preserving multiplicity. [Changed plans](evidence/directions/changed.json) cover F1 changes from the 16-probe ranked zipper. [Decision diagnostics](evidence/directions/context.json) include per-question counts and the Lincoln example with their complete model inputs and final queries. A multi-edge prompt here means a displayed alternative with at least two directed edge markers. This is a proxy for prior path context. It does not imply the model saw a history of observations.

See [interactive exploration](EXPLORATION.md) for sampled neighbors, an execution trace and explicit model-directed returns.
