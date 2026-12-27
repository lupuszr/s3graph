# Semantic RDF zipper

A zipper keeps the current RDF paths, other moves worth trying and the neighborhoods already read. Give it an IRI or ranked projection hits, a question and a time slice. It can pause on the first candidate and keep exploring later. Each update carries an executed SPARQL query or an RDF trail with the source, graph and direction of each edge.

The API is experimental and opt-in. Ordinary SPARQL, automatic question answering and the HTTP server keep their existing defaults. The client can combine local readers with explicitly configured s3graph HTTP endpoints.

## Try a three-hop question

Run this from the repository root in a new scratch directory.

```sh
cargo build --locked --release --bin s3graph --example zipper
d=$(mktemp -d)
cat > "$d/people.ru" <<'EOF'
INSERT DATA { GRAPH <urn:people> {
  <urn:Pera> <urn:employer> <urn:Acme> .
  <urn:Acme> <urn:headquarters> <urn:Berlin> .
  <urn:Berlin> <urn:country> <urn:Germany> .
} }
EOF
target/release/s3graph tx "$d/db" update --id one "$d/people.ru"
target/release/examples/zipper --database "$d/db" --version 1 \
  --graph urn:people --focus urn:Pera \
  --question "Which country hosts the headquarters of Pera's employer?" \
  --thinking-ms 0,100,900 --max-depth 3 --max-probes 16
```

The zero slice returns two pending moves and zero reads. On this graph the search proposes Acme, then Berlin, then Germany. Inspect the final trail to see why. An early candidate can be an intermediate entity. Scores rank hypotheses. They do not measure the probability of a correct answer.

Add `--endpoint http://127.0.0.1:7878/sparql --remote-version 7 --remote-graph urn:org` for a second source. Omit `--database` and `--version` to use HTTP alone. The HTTP server must retain the requested version for the entire traversal. A missing or mismatched version fails the operation. Each source has its own pinned snapshot. There is no distributed snapshot transaction across services. The cursor follows named IRIs across sources only. It never opens a URL found in an RDF term. HTTP redirects and automatic retries are disabled.

Pass `--ontology vocabulary.nt --query-model /absolute/query --passage-model /absolute/passage` to use local model adapters. The ontology is N-Triples. Each executable reads a JSON array of strings on stdin and returns the existing s3graph Vectors object. Both must identify the same model revision and dimensions. Only use trusted adapters since they receive question text and source facts.

## Embed in Rust

```rust
use s3graph::zipper::{SearchBudget, SemanticZipper, Source};
use std::time::Duration;

// Keep snapshot, ontology, hits and providers alive for the whole cursor.
let mut search = SemanticZipper::new(
    question, &ontology, &hits,
    vec![Source::local(&snapshot.reader, "urn:people")?],
    SearchBudget { max_gets: 64, max_bytes: 8 << 20, ..Default::default() },
)?.with_planner()?.with_embeddings(&query_model, &passage_model)?.selective();

let first = search.stream(Duration::from_millis(100), |answer, cost| {
    println!("{:?} after {} requests", answer.values, cost.requests());
    false // Pause on the first answer.
})?;
let later = search.think(Duration::from_millis(900))?;
```

- Use ranked hits from the same snapshot and named graph as the first reader. The caller owns the provenance of those hits. The optional planner runs on that reader. An empty hit list with `focus(NamedNode)` works for direct traversal. A reader backed by S3 uses the same API.
- `neighborhood(source_index, &iri, inverse)` exposes cached edges. Outgoing probes bind the subject. Incoming probes bind the object. The zipper shares edges across paths with `Arc`. Materialized RDF terms, HTTP parsing, model inputs and outputs, and the frontier still allocate.
- Moves compete by relevance discounted by observed source latency. Cached neighborhoods are cheap. Every fourth move favors raw relevance to allow exploration of slower sources. Each path excludes cycles and skips blank-node pivots. Beam width, depth and fan-out limit coverage. A search can miss a correct answer even after draining its frontier.
- The lexical planner uses English wording. The semantic pass uses available English or untagged RDFS labels with IRI words as fallback. It encodes the question once, then batches a summary of up to four local facts with the previous path and the leading individual moves. The neighborhood score and the relative score of each move guide exploration. This is on-demand inference. No new fields or vectors are written to the RDF snapshot.
- A native plan is preserved for ASK, aggregates, plural and multi-value answers. A replacement needs a higher score, an explicitly mentioned root and additional supporting evidence. This includes a more precise date for a temporal question or a further relation supported by a new question term. A recorded path proves the RDF edges, not the interpretation of the question. Partial exploration never establishes a count or a negative ASK.
- `selective()` prunes roots and stops expanding fixed answer shapes. Before embedding a neighborhood it tests whether a candidate could beat the current score even with the largest possible cosine bonus. This can change subsequent branch order. It is a heuristic. Model calls are optional even when providers are configured.

## Autonomous search

Use `--autonomous` with the three-hop example above to see successive SPARQL plans and the navigation counters. To use the same policy from Rust, replace the planner setup with the following code.

```rust
use s3graph::zipper::{Ontology, SearchBudget, SemanticZipper, Source, Stop};
use std::time::Duration;

let vocabulary = Ontology::new(&ontology);
let mut cursor = SemanticZipper::new(
    question, &ontology, &hits,
    vec![Source::local(&snapshot.reader, "urn:people")?],
    SearchBudget { max_probes: 16, max_depth: 3, ..Default::default() },
)?.autonomous(&vocabulary)?;
// Optionally attach the two local adapters before the first time slice.
// cursor = cursor.with_embeddings(&query_model, &passage_model)?;
let initial = cursor.think(Duration::from_millis(50))?;
if initial.stop == Stop::Probes {
    cursor.grant_probes(16)?;
}
let later = cursor.think(Duration::from_millis(200))?;
println!("{:?} {:?}", later.best, cursor.navigation());
```

The agent controls search from the beginning. The planner-first policy remains available separately. The examples and benchmark use opt-in modes. There is no change to normal SPARQL or to the default HTTP query path.

1. Start from `focus` IRIs or both orientations of supplied ranked hits. Treat hits as hints. `jump(source, hits)` can supply more roots from the same pinned source later. It checks the graph and finite scores. The application supplies the ranked hits and ensures their snapshot provenance. The agent never initiates a new global vector search by itself.
2. Cache directed neighborhoods in the cursor. Score outgoing and incoming relations using term mentions, English lexical evidence, answer type, direction and additional evidence along the path. A move competes with alternatives across sources, using the observed cost of each source. Following a path, returning to another branch and switching roots share the same time and I/O budgets.
3. Reuse a borrowed vocabulary across questions. Direct RDFS domains and ranges, the reverse direction of an OWL inverse property and a cycle-safe traversal of up to 32 class nodes inform the score. The first named domain, range and inverse per property are hints. This policy performs neither full OWL entailment nor SHACL validation.
4. Turn competing paths into graph patterns with variable intermediate nodes. When enabled, rerank at 2, 8, 32 and 128 expansions or on an empty frontier, subject to remaining budget. Batch a summary of up to four candidate paths with individual path descriptions, target types and inverse names. The cosine adjustment is `clamp(1.6 * (path_similarity - summary_similarity), -0.20, 0.20)`. It can change the next move and displace the incumbent. The query vector is reused. Beam width bounds both the pending proposal queue and the number of distinct verification attempts.
5. Run the proposed SPARQL against the pinned source before emitting any values. A fan-out sample only suggests a path. Local and HTTP verification reject empty SELECTs, blank-node answers and sets exceeding 512 distinct values, using a 513th result as the overflow marker. This is a candidate policy, independent of streaming normal SPARQL results. Count questions can use a numeric property directly or a count over distinct entities. Boolean proposals require explicit endpoint mentions and independent lexical support for each relation. A missing proposal means no answer. A false ASK describes only that graph pattern on the supplied snapshot.
6. Within one source, verify the complete path as one query. Across sources, retain a witnessed prefix and issue a terminal SELECT from the bound IRI. This answers only that prefix. There is no exhaustive federated join or cross-source ASK or COUNT. For mixed paths keep both `Answer.trails` and `Answer.sparql`.

The tests cover competing branches, a three-hop continuation across a graph replacement, partial neighborhood samples, the result cap, an explicit probe grant, ontology labels on an opaque predicate, an inverse with cyclic subclass declarations, and a second HTTP source pinned to an older version. See [agent implementation](src/zipper/agent.rs), [verification](src/zipper/source.rs) and [tests](tests/zipper_agent.rs).

## OWL and SHACL in autonomous search

All rules are optional. The data, indexes and default query policy are unchanged. Explicit SPARQL uses the stored graph. The zipper can use an ontology to rank candidate paths and shapes to check the bindings that an executed SELECT would publish.

### Try an opaque predicate

This small fixture deliberately hides the meaning of the properties. The data graph states that Acme is a company. The vocabulary says a company is an organization and that `p1` means employer. The shape requires a string code on the organization.

```sh
cargo build --release --locked --bin s3graph --example zipper
dir=$(mktemp -d)
cat > "$dir/input.ru" <<'DATA'
PREFIX : <urn:>
INSERT DATA {GRAPH :g {
    :Pera :p1 :Acme ; :p0 :Library .
    :Acme a :Company ; :code "A01" .
    :Library a :Building .
}}
DATA
cat > "$dir/vocabulary.nt" <<'VOCAB'
<urn:p1> <http://www.w3.org/2002/07/owl#equivalentProperty> <urn:employer> .
<urn:Company> <http://www.w3.org/2002/07/owl#equivalentClass> <urn:Organization> .
<urn:p1> <http://www.w3.org/2000/01/rdf-schema#range> <urn:Organization> .
VOCAB
cat > "$dir/rules.ttl" <<'SHAPES'
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix : <urn:> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:Employer a sh:NodeShape ;
    sh:targetObjectsOf :p1 ;
    sh:class :Organization ;
    sh:property [ sh:path :code ; sh:minCount 1 ; sh:datatype xsd:string ] .
SHAPES
target/release/s3graph tx "$dir/db" update --id one "$dir/input.ru"
target/release/examples/zipper --database "$dir/db" --version 1 \
    --graph urn:g --autonomous --focus urn:Pera --max-depth 1 \
    --question "Who is Pera's employer?" --ontology "$dir/vocabulary.nt" \
    --owl --shapes "$dir/rules.ttl" --strict-shapes
```

The example returns `urn:Acme` with a query using the original `urn:p1` property. Removing `--owl` while keeping strict validation leaves the type unproven. With neither option, the two opaque properties tie and the first wins. This is an integration fixture, separate from the QALD evaluation.

### API and supported rules

```rust
use s3graph::zipper::{Ontology, SearchBudget, SemanticZipper, ShapePolicy, Shapes, Source};

let vocabulary = Ontology::new(&schema).with_owl();
let shapes = Shapes::from_turtle(std::fs::File::open("rules.ttl")?)?;
let cursor = SemanticZipper::new(
    question, &schema, &hits,
    vec![Source::local(&snapshot.reader, "urn:g")?],
    SearchBudget::default(),
)?.autonomous(&vocabulary)?.with_shapes(&shapes, ShapePolicy::Strict)?;
```

The two indexes can be built once and borrowed across questions. Pin the vocabulary and shapes to the intended dataset revision in the caller. Shape queries use the same source, named graph, snapshot, cooperative deadline, byte and request counters as the terminal verification. Additional lookups count as `shape_queries`. They do not consume the separate directional expansion quota. They can hit the reader cache. The vocabulary, shape index, answer buffer and temporary terms are outside the retained-neighborhood counter.

- **OWL.** The control already understands direct named domains and ranges, subclasses and inverse hints. `with_owl()` adds named equivalent classes and properties, superproperty traversal, composed inverses, symmetric properties and explicit disjointness inherited through class parents. Cycles are visited once per class or oriented property. Accessible property labels can support a move. Adjacent compatible types gain 0.05 and explicitly disjoint transitions lose 0.20. `property_consequences`, `subclass_of` and `disjoint` expose these checks. Original predicates remain the witnesses. The profile does not implement unrestricted OWL entailment, anonymous restrictions, property chains or identity merging.
- **SHACL.** The focus nodes are terminal SELECT values. `sh:targetObjectsOf` and `sh:targetSubjectsOf` apply to the final forward and reverse predicate respectively. `sh:targetClass` and `sh:targetNode` select returned terms directly. A node shape can specify `sh:class`, `sh:nodeKind`, `sh:datatype`, `sh:hasValue`, and property shapes with a direct IRI `sh:path`. Property shapes can additionally use `sh:minCount` and `sh:maxCount`. Counts use distinct values in the pinned graph, including those outside the sampled fan-out. The implementation checks entire candidate sets. It never publishes a subset to make a rule pass. This is a terminal binding check, with no global validation pass. Unsupported SHACL predicates, nested shapes and complex paths fail during loading.
- **Type evidence.** A class check needs an explicit `rdf:type` with the expected class or a subclass in the supplied vocabulary. OWL mode allows equivalent named classes. A range declaration alone cannot prove its own constraint. Missing class evidence or overflow beyond 512 lookup values yields unknown. A disjoint observed type can establish a violation. Ranking checks datatype IRIs. Strict mode additionally checks lexical forms for booleans, integers, non-negative integers, decimals, floating-point values, dates, times, date-times, gYear, gYearMonth and durations. Other datatypes use IRI equality.
- **Derived shapes.** `--range-shapes` uses `Shapes::from_ranges`. Each distinct named, non-universal range supplies an object shape. XML Schema types, language strings and declared datatype properties supply a datatype constraint. `rdfs:Literal` supplies a literal node-kind constraint. Other ranges supply a class constraint. This is an explicit heuristic for datasets without shape files. It adds no required cardinalities. Shapes are compiled in memory. Supply `--shapes file.ttl` instead to use a separate shape graph.
- **Policies.** Advisory adds 0.06 for conformance and subtracts 0.15 for violations. Unknown and inapplicable checks are neutral. `--grounded-shapes` limits that adjustment to properties with a normalized question word in their label or IRI beyond the words matched by the root. This uses the existing English lexical model. A lower-ranked path can be verified while its maximum bonus could beat the winner. `--strict-shapes` requires explicit Turtle shapes and refuses unvalidated values, unknowns and violations. Strict mode requires a SELECT question. Advisory checks skip boolean and count questions. Search can abstain.

The supported fragments are defined in [owl.rs](src/zipper/owl.rs) and [shapes.rs](src/zipper/shapes.rs). See the [tests](tests/zipper_rules.rs) for positive and negative cases. For the standards, see [OWL 2](https://www.w3.org/TR/owl2-rdf-based-semantics/) and [SHACL Core](https://www.w3.org/TR/shacl/).

## Time and resource accounting

Each call adds a new wall-time allowance. Other counters are cumulative. Returning false pauses delivery. A cursor is an in-memory continuation and cannot survive a process restart. Deadlines are cooperative. An already running model or storage call can overrun. Late candidates are staged until the next time slice. A partially interrupted probe or initial plan can need another attempt. Completed neighborhoods and successful query embeddings remain available. A blocked synchronous provider has no hard kill timer.

| Default | Scope |
|---|---|
| 256 requests | Reader-accounted S3 ranges and outgoing SPARQL HTTP attempts. A server's internal GETs and opening the snapshot are outside this count. |
| 64 MiB | Accounted reader bytes plus HTTP body bytes consumed, excluding transport headers and model inputs. |
| 4 MiB | Estimated retained edge and key payload plus the question vector. Configurable independently of the reader cache. Excludes allocator overhead, other cursor data, temporary buffers and model memory. |
| 16 probes | Uncached directional neighborhood attempts. The native initial plan also consumes the shared I/O budget. |
| 49 vectors | Question, contextual summaries and individual moves, up to seven moves in one batch. Exhaustion permits lexical exploration. |
| 3 edges, 64 neighbors, 32 moves | Depth per trail, fan-out per probe, and frontier size. The cost record reports truncation and dropped moves. |

Use `stop`, `pending` and `cost` alongside the returned candidate. A resource stop indicates incomplete exploration. `Drained` only covers work admitted by this search policy.

## QALD-9 pilot

The question set consists of 150 English questions. The frozen DBpedia pilot has 53,716 physical triples in 151 sections, 18,914,844 bytes of objects and catalog, and a 64 MiB reader cache. All strategies reuse the same ranked candidates, projected ontology and local IBF. This isolates the answer phase. Candidate discovery, initial E5 ranking, opening the snapshot and offline filter construction are excluded. The model for additional inference was `intfloat/multilingual-e5-base` revision `d128750597153bb5987e10b1c3493a34e5a4502a` with retrieval prefixes, 512-token truncation, mean pooling, L2 normalization and FP16 on Apple MPS.

Each of three rounds per backend starts a fresh process per strategy. Within a process the reader retains its cache across the 150 questions. The orders were planner / symbolic / semantic / selective, the reverse, and symbolic / selective / planner / semantic. The benchmark records answers as they become available over a single traversal with up to 30 seconds per question. The 100 ms, 1 s, 5 s and 30 s scores take the latest candidate available by that instant. They are observations of a stream, not four separate timed executions. Grading runs afterwards using the existing local QALD set scorer. The planner and every extension share initial seeds, including the symbolic variant. Additional model work starts after the plan.

Median per-run totals are in ms for 150 questions. P50 and P95 are per-question completion times in ms. Read counts are client S3 ranges or file reads after opening. RSS is peak client process memory in MiB. Vectors count additional model inputs, including the question and contextual summaries.

| Backend | Strategy | Exact | Macro F1 / 100 | Sum ms | P50 | P95 | Reads | MB | Vectors | RSS |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| RustFS | planner | 21 | 19.21 | 391.0 | 1.37 | 6.37 | 492 | 18.60 | 0 | 99.2 |
| RustFS | symbolic | 21 | 19.21 | 659.8 | 2.98 | 11.33 | 515 | 18.74 | 0 | 101.8 |
| RustFS | semantic | 22 | 19.88 | 31199.3 | 191.04 | 486.16 | 512 | 18.73 | 4495 | 72.1 |
| RustFS | selective | 22 | 19.88 | 652.4 | 2.56 | 9.46 | 507 | 18.71 | 9 | 101.6 |
| Disk | planner | 21 | 19.21 | 255.2 | 1.17 | 3.74 | 492 | 18.60 | 0 | 91.0 |
| Disk | symbolic | 21 | 19.21 | 469.7 | 2.68 | 5.75 | 515 | 18.74 | 0 | 92.7 |
| Disk | semantic | 22 | 19.88 | 22511.5 | 138.23 | 307.97 | 512 | 18.73 | 4048 | 81.8 |
| Disk | selective | 22 | 19.88 | 525.9 | 2.56 | 5.64 | 507 | 18.71 | 9 | 93.6 |

The two E5 strategies returned identical final answer sets with multiplicities on every question. The same holds between the planner and symbolic traversal. Only question 108 changed. On the question about Paraguayan independence the planner selected an unrelated year, 2000. Traversal found the two established dates, May 14 and 15, 1811. The change was available after 49.6–66.4 ms with selective E5 on RustFS. Median exact count and F1 were already at their final values by 100 ms for every strategy on both backends. Longer time grants cannot recover missing seed entities or remove the independent search caps. On RustFS, 35 selective searches and 123 eager searches reached the probe cap.

The first unguarded prototype regressed from 21 to 18 exact with E5. We inspected errors on this same set before protecting multi-value answers and requiring evidence for replacement. The measured gain is exploratory. It needs independent questions and a larger graph for validation. A 22/150 exact score is low in absolute terms. Selective E5 invoked the model for just one question here. This run gives no basis to enable it by default.

The two E5 modes had different inference loads. On RustFS the eager median includes 30,376 ms of additional model time across 131 questions. The selective median includes 56 ms across one. Differences in timing-dependent branch order also change the number of vectors between disk and RustFS. The highest separately sampled RSS across the three RustFS rounds was 157.9 MiB for RustFS and 399.4 MiB for the existing E5 worker. These 30 ms samples span each entire round and include already resident memory. They exclude any separately attributed accelerator memory. Client RSS varied substantially, especially on the longer eager runs. Do not sum process peaks as simultaneous memory usage.

The local Mac was shared. The first RustFS round overlapped other tests and had an 865 ms outlier in the planner. Its total was 1,244 ms versus 391 ms in each other round. All three were retained. The RustFS server was a private HTTPS loopback process, with the bucket verified empty after deleting 152 objects. Client request counts exclude the catalog open (one GET of 45,375 bytes). This does not measure cross-machine latency or the full DBpedia index.

### Repeat the replay

Use an existing frozen public_kb input directory with `english.json`, `ontology.nt`, `data/pin.json`, the catalog and RDF objects, `frontier.jsonl.gz`, `seeds.jsonl` and `qald-test.json`. File hashes, grading checkpoints, input model revision, initial experiments, raw per-run statistics and median summaries are in [the evidence](evidence/zipper/summary.json). The [per-question data](evidence/zipper/queries.csv) include timing, reads and final answer scores. The raw data and model weights are separate from the crate.

```sh
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
# D, E5_QUERY and E5_PASSAGE are absolute paths. Use new output names.
test -d "$D/filters" || "$bin" "$D" full-filters
for arm in planner symbolic semantic selective; do
    dest="example-$arm"
    /usr/bin/time -l "$bin" "$D" zipper "$dest" --mode "$arm" \
        --query "$E5_QUERY" --passage "$E5_PASSAGE"
    for ms in 100 1000 5000 30000; do
        "$bin" "$D" grade-live qald-test.json "$dest/$ms.jsonl" "$dest/grade-$ms"
    done
done
```

The example above uses macOS time. For the RustFS arm, add `--rustfs` to the zipper command and give each run a new output directory. The driver checks that `AWS_ENDPOINT_URL_S3` uses HTTPS on 127.0.0.1. Set the usual S3 environment variables including `AWS_CA_BUNDLE`, `QA_BUCKET` and `QA_PREFIX`. Supply a private bucket and prefix containing the same catalog and segment objects. The driver only reads those objects. Each trace records physical I/O, costs, stop reasons and the full evidence for each improvement. See [the replay code](examples/public_kb/zipper.rs) and [integration tests](tests/zipper.rs).

## Autonomous search replay

We repeated the pilot with the same frozen inputs and initial E5 hits across all arms. This is an exploratory evaluation on the same 150 questions used to develop the policy. It does not estimate held-out accuracy. We adjusted English plural role normalization after inspecting a missed question. The engine does not read reference answers, QALD IDs or dataset-specific predicates when generating a plan. Labels and names come from the input or the ontology. The existing English lexical model includes a small vocabulary of synonym rules.

The ontology has 31,050 statements, including 2,421 domain declarations, 2,588 range declarations and 769 subclass statements. It contains no SHACL vocabulary terms. This earlier run uses the original ontology hints. For the separate rules comparison, see [OWL and SHACL replay](#owl-and-shacl-replay).

`planner` is the native control and `selective` is the previous planner-first zipper. `agent-lexical` proposes and verifies its own paths with no extra inference after the common ranking. `agent` adds E5 path and neighborhood scoring. `agent-deep` raises the probe budget from 16 to 64 and the path limit from three to five. The other limits stay fixed. The benchmark uses the same reader cache and timing boundaries as the pilot. The three orders were the table order, its reverse, and selective / agent / planner / agent-deep / agent-lexical. The client runs a fresh process for each arm. All times are in ms. Sum covers all 150 questions. RSS is peak client MiB. Entries are medians over three runs per backend.

| Backend | Strategy | Exact | F1 / 100 | Sum ms | P50 | P95 | Reads | MB | Vectors | RSS |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| RustFS | planner | 21 | 19.21 | 431.1 | 1.48 | 7.65 | 492 | 18.60 | 0 | 99.7 |
| RustFS | selective | 22 | 19.88 | 708.8 | 2.72 | 10.53 | 507 | 18.71 | 9 | 102.0 |
| RustFS | agent-lexical | 23 | 20.21 | 635.6 | 3.10 | 13.42 | 471 | 18.71 | 0 | 101.3 |
| RustFS | agent | 24 | 20.35 | 13306.8 | 92.26 | 149.63 | 479 | 18.71 | 2175 | 84.3 |
| RustFS | agent-deep | 24 | 20.35 | 19545.6 | 141.64 | 230.21 | 508 | 18.99 | 3123 | 85.0 |
| Disk | planner | 21 | 19.21 | 276.9 | 1.22 | 4.48 | 492 | 18.60 | 0 | 91.5 |
| Disk | selective | 22 | 19.88 | 513.8 | 2.45 | 5.33 | 507 | 18.71 | 9 | 94.0 |
| Disk | agent-lexical | 23 | 20.21 | 457.8 | 2.41 | 7.82 | 471 | 18.71 | 0 | 95.7 |
| Disk | agent | 24 | 20.35 | 12360.5 | 90.02 | 133.22 | 474 | 18.73 | 2075 | 84.0 |
| Disk | agent-deep | 24 | 20.35 | 18433.6 | 128.25 | 213.59 | 511 | 19.00 | 3078 | 87.8 |

### What changed

- The agent with no additional inference gained Intel founders (8), Paraguay dates (108) and the known-for relation (132) over the native control. It lost Fort Knox (156) because an additional location resource accompanied Kentucky. Contextual scoring also selected the area code of Berlin (143) instead of area. All five policies left four questions unanswered. The contextual arm lost partial answers on questions 198 and 9, taking their F1 from 0.296 and 0.500 to zero. This reduces the macro F1 improvement to 0.14 points over the lexical agent.
- An early pilot scored 28 exact matches because four unrelated boolean queries happened to return the expected true. For example, a citation of a person does not establish a dietary preference. We discarded those results and reran all five policies after adding the general endpoint and predicate evidence check. The search policy contains no question IDs. Missing lexical evidence can still exclude valid paraphrases. Exact set equality cannot establish the validity of a natural language interpretation.
- The additional exact matches use single relations. Among final multi-hop patterns, only one matched the expected set on RustFS. That question (122) was already correct in the control. The new path used a wiki link followed by a spouse property. This is weak evidence of identity. The run does not demonstrate improved multi-hop reasoning.
- On RustFS the agent hit the probe ceiling on 141 questions. The deeper run reduced that to 42 and increased uncached probes from 2,358 to 6,817. There were no further exact matches. Contextual scoring took 20.9 times the lexical agent's total time. Model calls occupied 12.52 seconds of 13.31 seconds, including adapter overhead.
- Within each backend, each policy produced the same final answer sets in all three runs. The lexical agent produced identical results across backends. Both policies with contextual scoring differed between disk and RustFS on four non-exact answers each. The agent uses observed latency for scheduling. This makes the sequence of candidates and contextual batches sensitive to the backend. At 100 ms the RustFS contextual arm had 23, 24 and 24 exact matches. At one second all three had 24. These are checkpoints in a single stream, not hard processing deadlines.
- All RustFS operations used one disposable HTTPS loopback server. After the replay all 152 objects and the empty bucket were removed. Maximum sampled RSS across rounds was 150.3 MiB for the server and 414.0 MiB for the separate model worker. Samples were taken about every 30 ms. These process peaks are independent. Earlier rounds included slower model calls. The first deeper RustFS run took 42.34 seconds, compared with 19.55 and 19.32 seconds. All observations are retained.

For reproduction, use the replay commands above with the arm list `planner selective agent-lexical agent agent-deep` and fresh output names each round. [Run summaries](evidence/zipper-agent/summary.json) include the input hashes, costs, answer digests, time slices and ID deltas. [Per-question records](evidence/zipper-agent/queries.csv) include all 4,500 scored executions. [Selected generated plans](evidence/zipper-agent/plans.json) show the first RustFS round, with discarded boolean plans labeled separately.


## OWL and SHACL replay

The experiment reuses all seven pinned inputs of the autonomous replay, including the same ten ranked E5 hits per question, DBpedia sample and IBF. This covers the answer stage on 53,716 physical triples. The 150 English QALD-9 questions are the same across runs. Candidate discovery, initial E5 ranking and opening the dataset are outside the timed loop. Eleven of the twelve baseline replays reproduced their previous answer digests. One disk replay with E5 chose a different incorrect answer for question 210. Each comparison uses its own control from the same round and backend. Scoring ran afterwards. The engine received no reference answers.

The first four policies form a two-by-two comparison of the existing autonomous zipper, additional OWL rules, SHACL alone and both. The supplied ontology has no shape declarations. SHACL here uses 2,588 generated range shapes in advisory mode. This tests the ranking benefit of shapes derived from the ontology. It does not estimate the value of independently authored shapes. After an initial experiment revealed an unrelated well-typed value displacing the correct relation, we added the two grounded variants and reran all six policies together. This last change is exploratory and needs independent evaluation.

Each group runs with and without additional E5 scoring. Every arm uses up to 16 uncached directional probes, depth three, beam 32, fan-out 64, a 64 MiB reader cache and up to 30 seconds per question. The ceiling for the contextual arms is 49 additional vectors per question. Three repetitions, two backends, two scoring policies and six rules settings yield 10,800 question executions. Each arm starts a new process and keeps its reader for all 150 questions. The first round uses the table order, the second reverses it, the third runs `shacl both-grounded owl shacl-grounded none both` for each scoring policy. The scoring order is lexical then contextual in rounds one and three, reversed in round two.

Medians across three repetitions are shown below. Exact counts compare whole answer sets. F1 is a macro average on a 0–100 scale. Time is in milliseconds. Sum covers all questions, P95 measures a single question, reads count file ranges or client GETs, and RSS is the client peak in MiB. Changed counts the answer sets different from that scoring policy's control.

### RustFS on loopback

| Additional E5 | Rules | Exact | F1 | Changed | Sum ms | P95 | Reads | MB | RSS |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| No | none | 23 | 20.21 | 0 | 577.2 | 11.78 | 471 | 18.71 | 104.6 |
| No | owl | 23 | 20.21 | 0 | 609.1 | 11.73 | 471 | 18.71 | 102.0 |
| No | shacl | 23 | 20.21 | 28 | 600.5 | 11.47 | 494 | 18.74 | 103.4 |
| No | both | 23 | 20.21 | 29 | 644.3 | 11.83 | 494 | 18.74 | 104.8 |
| No | shacl-grounded | 24 | 20.88 | 3 | 591.1 | 11.59 | 471 | 18.71 | 103.7 |
| No | both-grounded | 24 | 20.88 | 3 | 656.9 | 12.07 | 471 | 18.71 | 103.2 |
| Yes | none | 24 | 20.35 | 0 | 13050.2 | 157.02 | 479 | 18.71 | 86.4 |
| Yes | owl | 24 | 20.35 | 1 | 13487.6 | 147.72 | 479 | 18.71 | 80.6 |
| Yes | shacl | 23 | 19.88 | 51 | 13914.5 | 161.59 | 496 | 18.74 | 71.7 |
| Yes | both | 23 | 19.88 | 52 | 13898.2 | 152.39 | 496 | 18.74 | 94.5 |
| Yes | shacl-grounded | 24 | 20.35 | 3 | 12969.0 | 148.97 | 479 | 18.71 | 83.5 |
| Yes | both-grounded | 24 | 20.35 | 3 | 13004.1 | 147.18 | 479 | 18.71 | 83.8 |

### Local files

| Additional E5 | Rules | Exact | F1 | Changed | Sum ms | P95 | Reads | MB | RSS |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| No | none | 23 | 20.21 | 0 | 526.4 | 7.47 | 471 | 18.71 | 95.9 |
| No | owl | 23 | 20.21 | 0 | 501.8 | 7.16 | 471 | 18.71 | 95.8 |
| No | shacl | 23 | 20.21 | 28 | 523.1 | 7.69 | 494 | 18.74 | 96.5 |
| No | both | 23 | 20.21 | 29 | 547.5 | 8.01 | 494 | 18.74 | 96.9 |
| No | shacl-grounded | 24 | 20.88 | 3 | 535.6 | 7.98 | 471 | 18.71 | 96.2 |
| No | both-grounded | 24 | 20.88 | 3 | 541.7 | 8.33 | 471 | 18.71 | 96.7 |
| Yes | none | 24 | 20.35 | 0 | 13132.4 | 141.28 | 474 | 18.73 | 63.9 |
| Yes | owl | 24 | 20.35 | 1 | 13327.3 | 146.94 | 474 | 18.73 | 68.5 |
| Yes | shacl | 23 | 19.88 | 49 | 13820.5 | 139.28 | 497 | 18.75 | 82.8 |
| Yes | both | 23 | 19.88 | 50 | 13676.3 | 138.99 | 497 | 18.75 | 73.2 |
| Yes | shacl-grounded | 24 | 20.35 | 4 | 12791.2 | 135.46 | 483 | 18.73 | 85.5 |
| Yes | both-grounded | 24 | 20.35 | 4 | 12934.8 | 141.41 | 483 | 18.73 | 80.4 |

### Interpretation

- With no additional E5 pass on RustFS, OWL raised the lexical score of 148 visited edge candidates across 11 questions and flagged 42 disjoint transitions. No final answer set changed. With E5, the changed result for Air China (9) still scored zero.
- Advisory SHACL without additional E5 recovered the Berlin area code (143), but lost the question about Elon Musk (132). A correctly typed birth date can be unrelated to the question. With E5, Berlin was already correct, and the loss remained. The answer for Socrates (198) gained partial credit.
- With the added lexical condition, SHACL retained the Berlin improvement and avoided the lost exact answer. This moved the lexical score from 23 to 24 exact answers out of 150. Two other answers changed and remained wrong, including a birth date for a question about a country (68). Word overlap alone cannot establish the requested answer type.
- In that lexical RustFS comparison, proposal verification fell from 552 with the unconditional bonus to 229 with the conditional bonus. The baseline verified 216. Separate type/property lookups fell from 116 to 65. The resulting client GET counts were 494, 471 and 471 respectively. Shape lookups can be served by already cached pages.
- For the grounded lexical variant the total was 591.1 ms. The same variant with OWL took 656.9 ms with the same quality. Contextual E5 without rules took 13050.2 ms, including 12299.1 ms in additional model calls. The 22.1× time ratio excludes the common ranking stage. It does not quantify end-to-end time savings.
- Four questions received no answer under every policy. Cohorts are small and the machine was shared. Small timing differences are inconclusive. All RustFS outputs repeated within each arm. On disk the E5 control and E5 with both unconditioned rules each varied on question 210 only. Exact scores and macro F1 stayed constant. Observed source latency affects the search order. Peak RSS sampled separately every 30 ms reached 186.9 MiB for the RustFS server and 628.8 MiB for the existing E5 worker. These are independent process peaks, including already resident memory. A temporary local RustFS 1.1.0 bucket was verified empty after deleting its 152 objects.

### Repeat the comparison

Build the same `public_kb` executable and prepare the input directory as in [Repeat the replay](#repeat-the-replay). Use a fresh destination for each run. Insert `--rustfs` for a separately populated private loopback bucket. For an individual run, for example, use the following commands.

```sh
for mode in agent-lexical agent; do
    for rules in none owl shacl both shacl-grounded both-grounded; do
        dest="rules-$mode-$rules"
        /usr/bin/time -l "$bin" "$D" zipper "$dest" --mode "$mode" --rules "$rules" \
            --query "$E5_QUERY" --passage "$E5_PASSAGE"
        for ms in 100 1000 5000 30000; do
            "$bin" "$D" grade-live qald-test.json "$dest/$ms.jsonl" "$dest/grade-$ms"
        done
    done
done
```

See [per-run summaries and hashes](evidence/zipper-rules/summary.json), [per-question metrics](evidence/zipper-rules/queries.csv), and [selected SPARQL plans](evidence/zipper-rules/plans.json). The summaries also give one-time setup time, model calls, process CPU time, decoded bytes, time checkpoints, navigation counters and per-question deltas. All six modes remain opt-in.

## Reducing GETs during answer planning

See [the routing experiment](ANSWER_COST.md) for direct plans, exact entity routes, speculative read budgets and their individual and combined RustFS results.

## Learned path ranking

See [local policy training and QALD-9 results](POLICY.md) for optional plan reranking and predicate navigation, including the 16 and 64 probe controls.
