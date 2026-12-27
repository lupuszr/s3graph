# Generating RDF candidates before planning

[Reader::anchors](src/tx/projection/anchors/select.rs) is an opt-in step between retrieval and the answer planner. It can reuse the original top ten triple embeddings, propose candidates from other sources and feed either the planner or the [semantic zipper](ZIPPER.md). Ordinary SPARQL and vector service requests keep their existing behavior. No extra database objects or mandatory GETs are introduced.

## Four controls

1. **Entities**. The [vocabulary](src/tx/projection/anchors.rs) collects IRI words, RDFS and SKOS labels, FOAF names, configured literal aliases and one-hop redirect names. A token index selects names sharing a content token with the question. Phrase, overlap and cosine scores rank up to three different IRIs. The top two sufficiently grounded candidates permit bounded outgoing and incoming lookups. Only terms with a lexical match enter this shortlist. Synonyms with no shared token still need an alias. Class or property IRIs are excluded from this entity shortlist, including legitimate dual-use IRIs. The old triple pool remains available.
2. **Ontology**. Score property and class names independently of the ten initial triples. Search all such names, retaining ten predicates and four classes. Use RDF types, OWL/RDFS declarations, domains, ranges and observed predicates. Probe up to three suggested predicates in both directions at a mentioned entity if that combination is absent from the initial frontier. Matching relations, endpoints and types affect the triple scores. A new candidate without a triple vector gets a heuristic score and a zero cosine field. These are retrieval hints. No inferred facts are asserted.
3. **Bidirectional traversal**. Start from a mentioned entity and a second mention or the members of a candidate class. Without either vocabulary option, use the ten original hits and schema words. Inspect both edge directions. A shared named node can propose a two-pattern join. A typed destination can also meet through an intermediate node. Keep up to 32 distinct joins with observed witnesses. A join competes in the existing planner beam. The planner executes the complete SPARQL on the same reader. Sampled nodes do not limit the final answer set. A real connection may still have the wrong meaning.
4. **Diversity**. Retain the best hit and greedily fill the remaining slots from up to 64 ranked hits plus any new proposals. Each previous use of a predicate costs 0.023 or 0.050 with a repeated subject or object. This changes which ten statements reach the planner. Values in the executed query are unaffected by truncating the proposal list.

Candidate discovery has a separate physical read allowance, 128 per question in this replay. Up to 16 additional pattern probes may inspect 2–128 rows each. Cached probes may cost no reads. Reaching the allowance stops speculative exploration, leaves already collected candidates usable and restores the reader guard. Final answer verification, the existing planner expansion and any subsequent zipper search have separate budgets. Failures other than the guard's own limit propagate. This prototype uses English content words and heuristic scores. It has no question IDs or DBpedia-specific predicate IRIs in the engine.

## Rust API

Scan a pinned reader with `Lexicon::scan`, encode with the passage model once, then use `Lexicon::attach`. For every text, pass one matching question vector, a descending list of graph-scoped hits and an optional wider RDF frontier. Pass the same question to the learned policy, if enabled. An all-false `AnchorOptions::default()` needs no vector or vocabulary. See [executable examples](tests/anchors.rs) and [measurement driver](examples/public_kb/anchors.rs).

```rust
let batch = reader.anchors(AnchorInput {
    graph, question, schema, ranked, frontier,
    vector: Some((&index, model_id, &question_vector)),
    options: AnchorOptions {
        entities: true, ontology: true, bidirectional: true, diversity: true,
    },
    extra_reads: 128,
})?;
let plans = batch.plans(1, policy.as_ref(), &mut metrics)?;
// Alternatively, start a cursor with the selected hits and verified join proposals.
let mut cursor = batch.zipper(SearchBudget::default())?;
let progress = cursor.think(std::time::Duration::from_millis(100))?;
```

The vocabulary is an external cache. A caller must keep the same snapshot, graph, schema, model revision and preparation for both the cache and the inputs. Rebuild after changes. The driver validates catalog, schema, sidecar digests, model and dimension. The Rust API checks the declared model, graph, vector shape and values. It cannot authenticate caller-provided metadata. In the replay, names.json is a dictionary of roles, IRIs, texts and redirect markers. rows.i8 contains one signed byte per component for each distinct text in sorted UTF-8 order. Row i starts at i × dimension. There is no header or padding. The index holds a shared Bytes buffer and borrows row slices. Loading parses names, builds postings, computes norms and allocates metadata. Vectors are quantized at build time and the query vector is normalized once per call. The vocabulary and frozen query vectors are outside the 64 MiB reader cache.

## QALD-9 replay

We ran all 16 combinations with each of two fixed planners, on disk and a private HTTPS RustFS 1.1.0 process on loopback. Three fresh processes per configuration give 192 runs and 28,800 question executions. The answers, selected statements and chosen SPARQL matched for the same configuration across rounds and backends. The control reproduced the scores in [the previous comparison](POLICY.md). The four options remain off by default.

The 150 English questions share one **question-derived DBpedia slice**. It contains 22,666 source rows and 31,050 ontology rows across 151 sections. The RDF files and catalog together occupy 18,914,844 bytes. This is exploratory development data. It does not measure generalization to unseen questions, full DBpedia, live model latency or networked object storage. The answer key is used only by grading and diagnostics. An initial exploratory pass exposed schema IRIs competing for entity positions. All reported arms use the corrected vocabulary. No policy weights were retrained.

**Best observed macro F1** was 21.67 with the learned ranker, entity hints, ontology and diversity. That combination gained 1.12 points and one exact set compared with the ranked control. **Bidirectional traversal alone** added two exact sets with the ranker and three without it. With the ranker, 25 was the highest exact count, shared by four variants. Turning on all four increased F1 by only 0.37 points with either planner. A few changed answers decide these differences. These are observations on this replay, not statistical evidence for a new default.

Times are medians of the sum over all 150 questions. P95 is the median of per-process nearest-rank P95 values. GETs, decimal MB of response payload, P95 and peak client RSS refer to RustFS. CPU is client process user plus system time, including initialization and trace writing. F1 is macro answer-set F1 on a 0–100 scale. Exact counts require the complete reference answer. Hit@10 counts matching directed patterns for the 50 one-pattern cases described below.

Abbreviations in the additional combinations use E for entities, O for ontology, B for bidirectional traversal and D for diversity.

### Planner with learned ranking

| Candidates | F1 | Exact | Hit@10 | Disk ms | RustFS ms | P95 ms | GETs | MB | RSS MiB | CPU s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Control | 20.55 | 23 | 21 | 268.7 | 436.7 | 6.94 | 494 | 18.62 | 110.0 | 0.52 |
| Entities | 21.22 | 24 | 22 | 408.9 | 571.1 | 9.30 | 505 | 18.63 | 143.6 | 0.76 |
| Ontology | 20.77 | 24 | 22 | 732.9 | 926.5 | 11.81 | 520 | 18.66 | 141.4 | 1.11 |
| Bidirectional | 21.13 | 25 | 21 | 537.4 | 718.1 | 13.47 | 520 | 19.33 | 115.4 | 0.79 |
| Diversity | 20.55 | 23 | 23 | 294.5 | 467.5 | 8.79 | 476 | 18.67 | 115.0 | 0.59 |
| All four | 20.92 | 24 | 25 | 866.9 | 1108.3 | 13.90 | 537 | 19.41 | 150.3 | 1.32 |
| E + O | 20.78 | 24 | 22 | 796.4 | 913.6 | 12.01 | 523 | 18.66 | 144.2 | 1.11 |
| E + B | 20.47 | 24 | 22 | 597.0 | 735.0 | 12.86 | 524 | 19.34 | 144.6 | 0.93 |
| E + D | 21.00 | 23 | 24 | 432.3 | 564.4 | 10.24 | 485 | 18.67 | 147.9 | 0.82 |
| O + B | 21.02 | 25 | 22 | 860.6 | 947.7 | 14.91 | 535 | 19.37 | 145.0 | 1.14 |
| O + D | 21.21 | 24 | 24 | 768.3 | 914.5 | 13.36 | 513 | 18.69 | 144.0 | 1.16 |
| B + D | 21.13 | 25 | 23 | 572.3 | 708.8 | 13.20 | 511 | 19.52 | 118.7 | 0.85 |
| E + O + B | 20.03 | 24 | 22 | 859.7 | 997.3 | 11.74 | 551 | 19.39 | 144.2 | 1.19 |
| E + O + D | 21.67 | 24 | 25 | 832.1 | 983.3 | 13.64 | 522 | 18.69 | 148.5 | 1.23 |
| E + B + D | 20.25 | 23 | 24 | 618.5 | 757.1 | 12.64 | 514 | 19.39 | 149.9 | 1.00 |
| O + B + D | 21.46 | 25 | 24 | 858.7 | 998.1 | 17.58 | 528 | 19.41 | 149.3 | 1.24 |

### Standard planner

| Candidates | F1 | Exact | Hit@10 | Disk ms | RustFS ms | P95 ms | GETs | MB | RSS MiB | CPU s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Control | 19.21 | 21 | 21 | 266.4 | 410.0 | 6.52 | 492 | 18.60 | 99.6 | 0.46 |
| Entities | 19.92 | 22 | 22 | 411.4 | 551.0 | 8.94 | 503 | 18.62 | 137.3 | 0.72 |
| Ontology | 20.10 | 23 | 22 | 739.8 | 891.6 | 10.74 | 513 | 18.66 | 131.7 | 1.05 |
| Bidirectional | 19.85 | 24 | 21 | 535.2 | 709.6 | 13.94 | 513 | 19.33 | 107.4 | 0.75 |
| Diversity | 19.21 | 21 | 23 | 276.5 | 417.4 | 8.38 | 464 | 18.65 | 103.3 | 0.53 |
| All four | 19.59 | 22 | 25 | 853.9 | 1054.7 | 13.19 | 534 | 19.41 | 143.3 | 1.27 |
| E + O | 20.11 | 23 | 22 | 741.6 | 920.8 | 12.26 | 523 | 18.66 | 136.3 | 1.08 |
| E + B | 18.50 | 21 | 22 | 563.4 | 724.6 | 11.13 | 519 | 19.48 | 137.0 | 0.89 |
| E + D | 19.70 | 21 | 24 | 411.2 | 565.9 | 10.49 | 476 | 18.65 | 139.2 | 0.79 |
| O + B | 20.02 | 24 | 22 | 853.7 | 1008.7 | 14.75 | 530 | 19.38 | 138.4 | 1.15 |
| O + D | 19.88 | 22 | 24 | 710.2 | 956.7 | 13.50 | 507 | 18.69 | 136.2 | 1.14 |
| B + D | 19.85 | 24 | 23 | 550.4 | 702.7 | 11.97 | 514 | 19.52 | 109.4 | 0.81 |
| E + O + B | 19.36 | 23 | 22 | 813.0 | 1032.0 | 12.95 | 542 | 19.39 | 137.6 | 1.17 |
| E + O + D | 20.33 | 22 | 25 | 741.8 | 949.1 | 13.29 | 519 | 18.69 | 139.5 | 1.17 |
| E + B + D | 18.95 | 21 | 24 | 586.7 | 747.3 | 12.37 | 510 | 19.38 | 140.3 | 0.97 |
| O + B + D | 20.13 | 23 | 24 | 843.7 | 974.1 | 17.58 | 525 | 19.40 | 140.9 | 1.19 |

### Where candidates are lost

Of the 50 reference queries classified as a single pattern by the grader, 49 have the named endpoint somewhere in the 22,666 data rows. Only 29 have the reference predicate at that exact endpoint in the required direction. Of these, 28 have the pattern in their frozen frontier of up to 192 triples, 26 in the expanded pool of up to 64 and 21 in the original ten. The four options together take this last count to 25. The ranked planner's exact answer sets on those 50 go from 19 to 20. This diagnostic matches the reference spelling and direction. An alternative predicate may answer correctly and a reference pattern may have incomplete values. This is not an upper bound on accuracy.

- **Coverage and ranking differ.** Diversity on its own raised the sum of distinct predicate counts over the 150 top tens from 907 to 1,375. It changed 13 answer multisets under learned ranking. None of those changes improved or harmed answer F1. It saved 18 GETs.
- **Different roots change the traversal.** The traversal arm proposed 86 distinct joins across 24 questions. With entity retrieval enabled this fell to 18 across 14 questions. Three versions of the Air China IRI in different namespaces filled the entity slots. Traversal alone found Beijing by intersecting headquarters with the capital of China. The combined arm lost that second starting point. This example also illustrates how a correct answer can come from an overly specific extra condition.
- **A plausible path can constrain too much.** Adding bidirectional traversal to E + O + D under the learned ranker regressed the Rhine and Scarface questions without any F1 improvements. The selected Rhine join went through an inflow and returned only Germany, dropping F1 from 0.91 to 0.29. Scarface changed from a name match to a pair of identity links. Conversely, for Berlin the ontology helped resolve areaCode instead of area. The ranked all-four configuration improved three questions and regressed three compared with its control. See the [actual queries](evidence/anchors/changes.json).
- **Cost and scale.** The ontology arm made 2,298,450 label comparisons over the 150 questions. With all options and learned ranking, 343 GETs occurred during discovery, but end-to-end query GETs rose by 43, since later phases reuse the reader cache. No arm exhausted the extra 128-read allowance on this slice. The local vocabulary uses in-memory postings and scans the class/property rows. Extrapolating it to the full index would require measuring a separate large-scale design.

### Timing and reproducibility

The benchmark used an Apple M3, macOS 15.5 and Rust 1.93.0 in release mode. Each process opens one initially cold 64 MiB reader, retains its cache across 150 questions and records metrics for each question. One additional catalog GET of 45,375 bytes per RustFS process is outside the table. Host and server caches can stay warm. Two isolated RustFS runs used 152 objects each, with the controls, singletons and all four in the first series, then the ten intermediate combinations in the second. Both prefixes were emptied, checked and removed with their temporary buckets. No remote storage was used. The first series used forward, reverse and mixed arm order, as did the second. Timing comparisons across series may include drift.

The timer covers preparing the question from frozen vectors, candidate selection, new RDF probes, planning and execution. It excludes process initialization, parsing the frozen frontier and hit records, the original retrieval, E5 inference, trace writing and grading. For the ranked control and all four respectively, median RustFS setup added 104 and 206 ms. Peak RSS covers the client including setup. The local E5 model and RustFS server are excluded.

The E5 model was intfloat/multilingual-e5-base at revision d128750597153bb5987e10b1c3493a34e5a4502a, retrieval-512-mean-l2-f16, 768 dimensions. The expanded pass produced 8,882 ranked entries with all 1,459 original winners in the same order. It took 391.6 seconds of summed question time. The sidecar scan took 1.08 s and encoding took 237.6 s. These preparation jobs overlapped. The 47,030 raw labels used 26,001 distinct passage vectors. The fixed sidecar holds 19,968,768 vector bytes and 3,973,379 bytes of names. After excluding duplicate schema roles at load time, 17,261 entity labels, 9,590 predicate labels and 5,733 class labels remain searchable. Build and replay use the same FOAF nickname and DBpedia redirect configuration. The shared index is loaded by either vocabulary option.

Use the same [frozen replay](ZIPPER.md#repeat-the-replay), matching local E5 adapters, and the [policy preparation](POLICY.md#reproduce) for vec and model.json. The files in D must match the [input digests](evidence/anchors/summary.json). The digest of pool.jsonl also includes timings. A regenerated pool should reproduce the hit order rather than the timing fields. Use new output paths.

```sh
cargo build --release --locked --example public_kb
bin="$PWD/target/release/examples/public_kb"
cp evidence/policy/model.json "$D/model.json"  # fresh replay directory
"$bin" "$D" full-rank "$E5_PASSAGE" "$E5_QUERY" --pool
"$bin" "$D" anchor-build labels --passage "$E5_PASSAGE"

# Bash. Use backend=(--rustfs) with the private loopback setup in ANSWER_COST.md.
backend=()
for policy in auto ranked; do
  for mask in {0..15}; do
    flags=()
    if [[ $policy == ranked ]]; then flags+=(--ranked); fi
    if (( mask & 1 )); then flags+=(--entities); fi
    if (( mask & 2 )); then flags+=(--ontology); fi
    if (( mask & 4 )); then flags+=(--bidirectional); fi
    if (( mask & 8 )); then flags+=(--diversity); fi
    out="$policy-$mask"
    /usr/bin/time -l "$bin" "$D" anchor-replay "$out" "${flags[@]}" "${backend[@]}"
    "$bin" "$D" grade-live qald-test.json "$out/rows.jsonl" "$out/graded"
  done
done
```

For three rounds, vary the order and use a different destination prefix for each round and backend. The example uses macOS time. On Linux substitute GNU time -v. The [routing setup](ANSWER_COST.md#reproduce) describes the loopback environment. Test scoring runs after the answers have been written. The 50 one-pattern diagnostics use the constant, bound predicate and direction of each single_pattern reference and search for an exact match in the source rows, frozen frontier, ranked candidates and selected statements.

The [per-run results](evidence/anchors/runs.json), [individual records](evidence/anchors/questions.csv.gz), [reference coverage](evidence/anchors/single-pattern.json) and [median metrics](evidence/anchors/summary.json) use base, entity, schema, reverse, diverse and all as arm names. A ranked prefix enables learned scoring. CSV digests are SHA-256 over compact UTF-8 JSON. The answer digest preserves multiplicity after sorting RDF strings. The plan digest covers the query string or null. The candidate digest covers ordered selected statements.
