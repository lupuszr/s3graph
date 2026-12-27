# Selecting RDF facts at a zipper focus

A [fact selection](src/zipper/agent/directions/facts.rs) reads actual graph edges and asks the local [Tev1 provider](src/zipper/decision_facts.rs) for one independent yes/no score per edge. Rust retains the edges, resolves endpoint identity, deduplicates and computes the answer. The provider returns numbers. It cannot supply a query, invent an RDF term or follow an IRI over the network.

**On 150 QALD-9 questions the best new hybrid tied the existing search on exact answers (25 each) and fell from 22.26 to 21.56 macro F1. Asking Tev1 about every adjacent triple gave 4 exact answers.** This experiment is opt-in. It changes no stored data, server route, standard SPARQL operation or search default.

## Rust

With an existing snapshot, ontology statements, graph IRI and named entity, select directly as follows. An explicit node needs no ranked seeds.

```rust
use s3graph::zipper::{
    decision::Tev1, FactOptions, FactScope, Ontology, SearchBudget, SemanticZipper, Source,
};
use std::time::Duration;

let tev = Tev1::new("127.0.0.1:11434".parse()?, "tev1:0.8b")?;
let ontology = Ontology::new(&schema);
let mut z = SemanticZipper::new(
    question, &schema, &[], vec![Source::local(&snapshot.reader, graph)?],
    SearchBudget { max_probes: 256, ..Default::default() },
)?.autonomous(&ontology)?;
let selection = z.select_facts(
    FactScope::Node { source: 0, node },
    &tev, FactOptions::default(), Duration::from_secs(30),
)?.unwrap();
for v in &selection.votes {
    println!("{} {:?} {}", v.probability, v.edge.statement, v.accepted);
}
if selection.complete() {
    println!("{:?}", selection.values());
}
```

| Scope | Input to fact scoring |
|---|---|
| `Node` | Incoming and outgoing edges of a named node in the specified source. |
| `Focus` | The next focus in the ranked frontier. Use the same E5 anchors and policy as the [interactive benchmark](EXPLORATION.md). |
| `Predicate` | One specified direction at a named node. Set `inverse` for incoming edges. |
| `Winner` | The pinned, verified one-hop winner after `think`. Returns `None` for joins, ASK and missing winners. |

The first three scopes do not generate an answer query. Local sources use predicate inventories and paged SPO/OSP traversal. A configured HTTP source retains its existing version-pinned SPARQL transport. A fact selection reads a single focus. It does not automatically move to the returned endpoints. The caller can choose another node or combine selection with the existing traversal. Selecting facts does not overwrite the cursor's verified winner.

The model sees the original question, a label for the focus and one textual subject–predicate–object description per vote, always in RDF order. The endpoint of an incoming edge is its subject. For labels we use existing RDF vocabulary and anchor labels or words from IRIs, capped at 96 characters. Literal descriptions use up to 160 characters. Blank nodes have a generic display label. This can hide distinctions from the model. The full RDF terms remain on the Rust side, including datatypes and languages.

- A request has up to 16 independent `noul` questions. Row keys bind scores to their input positions. Missing, extra, invalid and out-of-range scores fail validation. The acceptance rule is strictly greater than 0.5 by default. Scores need not sum to one.
- The batch size limits a single provider call. The default selection has no additional row limit. The zipper still enforces time, I/O, probe and estimated retained-memory budgets. Explicit `FactOptions.limit` bounds the whole selection. The caller owns returned evidence. On interruption, check `stop` and `complete()`. A new selection scans again and uses the remaining cursor budget.
- The ordinary result is a set of accepted endpoints. COUNT returns its cardinality only when the requested scope was exhausted. SELECT can expose partial results. ASK returns true on accepted evidence and otherwise abstains. This is a heuristic answer to a natural-language question, with no general guarantee of semantic correctness. In particular, a rejected edge can be relevant.
- `strongest_values()` uses only the direction with the highest accepted individual score. Ties use the earlier direction. All accepted edges of that direction contribute. COUNT here requires the selected direction to be exhausted. It can differ from a count over the whole neighborhood.
- The [benchmark CLI](examples/public_kb/policy.rs) keeps the earlier verified answer for unsupported or incomplete winner scopes. `narrow` additionally keeps it when all votes are negative. When a stored literal is the selected answer, a verified one-hop filter preserves that literal instead of counting it as one item. An applied filter moves the original query to `candidate_query` because rerunning that query alone cannot reproduce neural filtering. Additional post-search page probes require an explicit `--fact-probes` argument. No runtime answer uses a QALD label.

## Results

All runs used the same 150 English QALD-9 questions, 1,459 frozen anchor hits, multilingual E5 vectors and learned policy as [the previous experiment](EXPLORATION.md). The question-derived DBpedia slice contains 22,666 source rows plus 31,050 ontology rows in 151 sections. A separate whole-graph scan returned 51,551 visible triples. These results measure the answer stage on a reused development set. They exclude fresh anchor retrieval, E5 inference, full DBpedia and network storage outside the machine.

### Tev1 with private HTTPS RustFS

| Treatment | Exact / 150 | Macro F1 (%) | Total s | Model s | P95 ms | Calls | GETs | Read MB | Client RSS MiB | Model RSS MiB | RustFS RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| inspect | 25 | 22.26 | 63.10 | 61.82 | 652.3 | 233 | 939 | 20.14 | 72.0 | 1304.6 | 140.8 |
| winner (before literal fix) | 21 | 18.45 | 84.58 | 83.61 | 1018.1 | 373 | 939 | 20.14 | 89.8 | 1318.0 | 143.0 |
| focus | 10 | 15.42 | 120.84 | 119.28 | 1117.8 | 150 | 1070 | 19.22 | 60.3 | 1279.0 | 117.7 |
| wide | 4 | 9.38 | 644.19 | 642.86 | 8558.3 | 805 | 1038 | 19.21 | 49.0 | 1282.1 | 166.4 |

One live run per treatment, each with a fresh reader and a 64 MiB cache shared by that run's questions. The model and OS caches can stay warm. Each total sums the per-question timers including decision logging, lookup and aggregation. It excludes process setup, output serialization and grading. P95 is sorted question 143 of 150. Each run also fetched the 45,375-byte catalog once at open. The backend held 18,914,844 bytes in 152 objects. Client peak RSS comes from macOS `/usr/bin/time -l`. Model RSS is the peak sampled sum for Ollama and its worker. RustFS is sampled separately. Sampling intervals exceed 230 ms. Shared pages may be counted more than once, GPU memory is not separately measured and peaks are not additive. The host was a shared Apple M3 running macOS 15.5 and Rust 1.93.0. Some compilation and disk checks overlapped. Treat times as indicative.

### Same requests with recorded decisions

| Treatment | Exact / 150 | Macro F1 (%) | Gained / lost vs inspect | Facts accepted / seen | Disk s | RustFS s | GETs | Read MB | Client RSS on RustFS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| rank | 23 | 20.48 | 1 / 3 | — | 0.458 | 0.688 | 946 | 20.18 | 116.0 |
| rank256 | 23 | 20.21 | 1 / 3 | — | 0.965 | 1.316 | 982 | 21.00 | 121.2 |
| inspect | 25 | 22.26 | — | — | 0.471 | 0.753 | 939 | 20.14 | 115.6 |
| winner | 24 | 20.45 | 1 / 2 | 102 / 314 | 0.484 | 0.719 | 939 | 20.14 | 115.5 |
| narrow | 25 | 21.56 | 1 / 1 | 102 / 314 | 0.488 | 0.704 | 939 | 20.14 | 114.4 |
| focus | 10 | 15.42 | 3 / 18 | 501 / 1942 | 0.265 | 0.462 | 1070 | 19.22 | 101.0 |
| strongest | 21 | 17.61 | 6 / 10 | 501 / 1942 | 0.266 | 0.470 | 1070 | 19.22 | 101.6 |
| wide | 4 | 9.38 | 3 / 24 | 2004 / 11642 | 0.361 | 0.566 | 1038 | 19.21 | 107.8 |
| wide-strongest | 20 | 16.32 | 8 / 13 | 2004 / 11642 | 0.362 | 0.602 | 1038 | 19.21 | 105.9 |

Times here are medians of three processes per backend, without live inference. `rank` and `rank256` use the ranked predicate zipper without a decision provider. `inspect` repeats the previous live control including neighbor inspection on initial deferral. It verifies candidates with the ordinary Rust planner. `winner` and `narrow` kept those 64 search probes and allowed one additional page probe after the search. The selected candidate SPARQL was identical to the control for every question. Candidates with more than 16 facts or unsupported shapes keep their previous result. `winner` applied a complete filter on 136 questions. `narrow` did so on 59.

`focus` and `strongest` use up to 16 real edges per question with 64 probes. `wide` and `wide-strongest` remove the edge cap and use 256 probes. Selection always starts with both predicate inventories sorted by the existing planner. Every question has a 30 s deadline. Within each direct pair the same votes are reused, changing only aggregation. Within the winner pair only the empty-selection policy changes. Only the four treatments in the live table paid for a fresh model pass. All four share the same model.

An independent scan of the visible RDF graph matched every incident triple in `wide` for all 150 foci. Repeated foci count once per question. The 16-edge run covered the full neighborhood on only 50 questions. Broader access improved the number of questions with at least one matching answer from 40 in `inspect` to 46 in `wide`. It also cut macro precision from 24.42% to 8.32%. The model accepted multiple directions for 94 questions and at least one `owl:sameAs` edge for 41. For 20 of the 102 IRI-only questions the broad selection contained every required answer, but only one had no extra answer. The local decision calls took 642.86 of 644.19 seconds, including transport and logging. The run fetched 99 more ranges than `inspect`.

As an additional [offline diagnostic](evidence/facts/diagnostics.json), returning all endpoints in the first planner-ranked direction gave 24 exact answers and 21.15 F1. Keeping only the model's accepted endpoints in that same direction gave 21 and 18.00. Both results held for the first 16 and the full scan. Choosing the direction of the single highest score even if below threshold and taking every endpoint in it gave 22 and 18.56 on the limited trace, 20 and 16.88 on the full trace. These are rescored traces with no extra inference. They use the direct aggregation rule, including counts only for an exhausted direction.

Keep `inspect` as the comparison baseline. On this slice the safe fallback in `narrow` recovered a lost answer but still changed nine answer sets. It improved one exact match and lost one. It required 140 additional model calls. The available data does not establish a quality gain for a default switch.

### Why the answer can be missing

| Eligible scope | Questions with at least one reference item | Questions with all reference items | Reference items present / 4,532 |
|---|---:|---:|---:|
| First 16 incident triples | 32 | 22 | 71 |
| Every edge at the chosen node | 36 | 25 | 100 |
| One hop from every seed | 42 | 30 | 109 |
| Up to two hops from every seed | 45 | 32 | 117 |
| Anywhere in this slice | 55 | 36 | 160 |

This diagnostic uses the 102 questions with IRI-only reference answers. It checks exact term identity after execution, with no alias expansion. One hop accepts outgoing and incoming edges. Seed endpoints are the named subjects and objects of the frozen hits. Two hops includes one hop, allowing any named intermediate node. Anywhere counts subjects or objects in the slice. These are reachability bounds within the slice. They say nothing about the quality of a classifier on the full database.

### Counterexample and failure cases

Q73 asks how many gold medals Michael Phelps won at the 2008 Olympics. The full scan offered 128 triples, and the model accepted 37. These included all eight events, six `owl:sameAs` links and several other properties, yielding 31 distinct items. The strongest vote (0.882) went to a newspaper URL with predicate `dbp:isCitedBy`, returning a count of one. Restricting the vote to the planner's incoming `dbo:goldMedalist` direction returned eight. Q99 asks for the time zone of Salt Lake City. The full scan included the right value but also accepted 45 `owl:sameAs` links, returning 51 distinct values.

In Q134 the hybrid narrowed Batman's two names to Bruce Wayne (0.809), rejecting Batman (0.222). In Q40 it lost one of Queen Victoria's parents (0.350) while keeping the other (0.527). Both are valid RDF answers. Q181 lost both countries along the Yenisei when the filter rejected Mongolia (0.418) and Russia (0.468). The empty-selection fallback recovers this last answer. In Q22 the number of children happens to match the expected number of grandchildren. Matching the gold value alone does not prove that the chosen predicate was correct.

The [isolated event test](evidence/facts/perturbation.json) used the eight original race triples and cumulatively inserted three synthetic distractors into a temporary database. The original data was unchanged. The fixed incoming `goldMedalist` direction returned eight at every step. The unrelated event scored 0.163, the other year 0.410 and the same-year world championship 0.497. The last decision was very close to the 0.5 threshold. The test establishes behavior on these inputs only. See the [six question traces](evidence/facts/trace.json) for individual decisions and the [previous unfiltered count](evidence/explore/counterexample.json) that changed from eight to nine.

An early direct run serialized boolean answers as RDF literals without a SPARQL string. Initially the grader treated them as ordinary literals. We corrected the grader to apply the existing ASK key to direct ASK answers and graded the original unchanged rows again. This changed three exact matches, bringing `focus` from 7 to 10. [Regression test](examples/public_kb/qa_metrics.rs). For the hybrid filter we found a second issue. A literal can already contain the required number. The live `winner` run counted that literal as one item even when the verified plan projected the value itself. The final implementation shares the projection rule with the planner. Replaying the same decisions changed the [literal cases](evidence/facts/literal-fix.json) and raised exact matches from 21 to 24. Live `winner` timing and quality above are from before this correction. Use the replay table for final hybrid quality. The direct `focus` and `wide` variants still interpret a count question as a request for the number of distinct accepted endpoints.

## Reproduce

Use the [preparation steps](DIRECTIONS.md#reproduce) and an absolute input directory `D`. Build the example from the repository root. Use fresh output names. The example changes directory to `D`.

```bash
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
weights="$PWD/evidence/policy/model.json"
logs="$PWD/evidence/facts"
"$bin" "$D" policy-replay "$weights" vec direct --arm rank --predicates \
    --choice-only --facts focus --max-probes 256 --decisions "$logs/wide.jsonl"
"$bin" "$D" grade-live qald-test.json direct/rows.jsonl direct/graded

"$bin" "$D" policy-replay "$weights" vec filtered --arm rank --predicates \
    --choice-only --explore backtrack --on-defer inspect --max-probes 64 \
    --facts winner --fact-probes 1 --fact-limit 16 --decisions "$logs/winner.jsonl"
"$bin" "$D" grade-live qald-test.json filtered/rows.jsonl filtered/graded
```

Use the [input hashes and complete flag lists](evidence/facts/summary.json) for other variants. Resolve the decision file names under `evidence/facts`. Replace `--decisions FILE` with `--tev1 127.0.0.1:11434` for a local, already loaded model and add `--rustfs` with the [private loopback setup](ANSWER_COST.md#reproduce) for S3. Measurements used Ollama 0.40.26 with `tev1:0.8b` Q8_0, cloud disabled, and RustFS 1.1.0. The provider uses a loopback socket without redirects or proxy. Keep logs private when working with private data. Frozen logs store ordered request hashes and numeric responses. A changed model, data or prompt requires fresh decisions.

```bash
cargo test --release --locked --test zipper_facts --example public_kb
S3GRAPH_TEV_SOCKET=127.0.0.1:11434 \
S3GRAPH_FACT_FIXTURE="$PWD/evidence/explore/counterexample.json" \
cargo test --release --locked --test zipper_facts -- --ignored --nocapture
```

The [individual runs](evidence/facts/runs.json) and [per-question data](evidence/facts/questions.csv.gz) include times, I/O, decisions, stop coverage and fingerprints. Query and sorted answer digests use compact UTF-8 JSON. The vote digest includes the original statement, direction and acceptance bit in order. The 54 final paired runs and four live runs cover 8,700 graded executions, with identical answers and acceptance decisions across all six final replays of each strategy. All four recorded live treatments match their replays on vote fingerprints, queries and candidates. Answers also match except for the documented change to literal projection. This does not increase the number of distinct questions. See [paired differences](evidence/facts/paired.json), [limited adjacency](evidence/facts/adjacency-focus.json), [full adjacency](evidence/facts/adjacency-wide.json), [endpoint reachability](evidence/facts/reachability.json), [limited votes](evidence/facts/coverage-focus.json) and [full votes](evidence/facts/coverage-wide.json).

For navigation with in-loop fact review, see [zipper tools](ZIPPER_TOOLS.md).
