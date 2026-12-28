# DBpedia triple retrieval

This is a ranking test on public data with the local Apple English sentence
embedding, revision 1, 512 dimensions. It measures exact statement retrieval
and storage. It does not measure end-to-end QA, human relevance, model
training, latency or throughput.

## Inputs

All files are from the same DBpedia 2016-10 data release. The experiment
uses DBpedia statements as supplied. They may be historical, incomplete or
wrong. The benchmark does not assert these facts are current.

| Source | SHA-256 |
| --- | --- |
| [DBpedia ontology](https://downloads.dbpedia.org/2016-10/dbpedia_2016-10.nt) | `2f0dc5b3f9fc570716e11d3428fb2a5468b1aae73b2903c1067feb28e26672f3` |
| [Mapping-based objects](https://downloads.dbpedia.org/2016-10/core-i18n/en/mappingbased_objects_en.ttl.bz2) | `a5811aa5a6bea87e7e75db3f3ef7a9ce55e588dc61f72fec5c920b718f9c5953` |
| [English resource labels](https://downloads.dbpedia.org/2016-10/core-i18n/en/labels_en.ttl.bz2) | `df8f488fcee02cde0a10a207657e05935c1319bdfff4f50116ffb6fc1671680e` |

[inputs.sh](inputs.sh) streams the compressed datasets and checks the exact
retained input digests. The [runner](../../dbpedia.rs) also verifies the
facts and questions before ranking.

## Selection

- Use the first 100,000 object rows following the dump header. Retain
  distinct DBpedia resource-to-resource edges with DBpedia ontology
  predicates. This prefix is a convenience sample, not a random sample of
  the entire dump.
- Process the ten properties in [tasks.tsv](tasks.tsv) order. Eligible
  subjects have 2–12 outgoing retained edges, English labels for themselves
  and all their objects, and exactly one value other than themselves for
  the target predicate. Uniqueness is checked within the slice.
- Order eligible, previously unselected subjects by SHA-256 of the raw
  subject IRI. Take ten per property. Even zero-based positions supply
  questions. The remaining five add distractors. Include every retained
  edge of each selected subject and the English labels of all endpoints.
- The graph has 100 selected subjects, 666 relations and 675 label
  statements. All 1,341 statements compete for every question, including
  labels. The 50 target statements have one English and one Serbian
  question each. Both language variants use the original English entity
  label. The prompts are generated from patterns, with no object inserted.
  The questions and optional templates were fixed before the first run.
- The English and Serbian rows are paired. They are not 100 independent
  facts. The optional templates cover exactly the ten evaluated predicates,
  which gives that condition a task-specific advantage.

## Reproduction

Run at the repository root on macOS with the Apple English sentence model
installed. Use a fresh directory. The shell examples use the ordinary
debug binaries and require jq, curl, bzcat and shasum. The score compares stored vectors with the same batch of
question vectors across all variants.

```sh
cargo build --locked --bin s3graph --example dbpedia
swiftc -O examples/projection/model.swift -o target/dbpedia-embed
run=$(mktemp -d "$PWD/target/dbpedia-run.XXXXXXXX")
scripts=examples/projection/dbpedia
bash "$scripts/inputs.sh" "$run"
target/debug/examples/dbpedia "$run"
sh "$scripts/build.sh" "$run" target/dbpedia-embed target/debug/s3graph
target/debug/examples/dbpedia "$run" target/dbpedia-embed > "$run/report.json"
```

If the mapping archive is already local, pass its path as the second argument
to the input script. To include both historical controls, pass the previous
triple renderer executable as the fourth argument to the build script.
The measured baseline was a saved, pre-verbalization development binary.
It uses the same R226TRP1 object format and is not a published release.
The default command reproduces the current variants. The historical
measurements remain in the [recorded output](../../../evidence/dbpedia-ranking.json).

The preparation step commits the same source graph with three consecutive
ontology versions. The full ontology has 31,050 statements. Version 2 adds
the ten explicit predicate templates. Version 3 replaces the ontology
with the 22,506 rows containing no non-English language tags, without
templates. The builder also appends the same templates to the filtered
ontology for the combined condition. These controls filter ontology literals,
never the questions or the candidates. Only supported ontology statements enter the index.
No model weights or inference services are downloaded by the runner.

Each projection has a distinct name. The ranker opens the stored indexes
from one database version with no embedding provider registered on the
database, verifies the set of original quad bindings, and ranks all
candidates by cosine similarity. Higher scores win, ties use RDF statement
order. All quality counts precede any SPARQL filters. Every question has
one reference statement. Top K counts targets within K, and MRR averages
the reciprocal of their one-based rank.

In each result, `best` is the zero-based line index in the generated
`facts.nq`, and `subject_rank` is the first position with the right
subject, regardless of predicate. The additional relation-only ranking
removes label candidates after scoring. The within-subject and
within-predicate rankings use oracle restrictions to diagnose errors.
These three diagnostics do not enter the main scores. Text byte counts
sum the text attached to each candidate. Object sizes include the pinned
schema subset, statement dictionary, references, stored texts, vector
pages and digests, excluding the base RDF database and transaction history.

## Results

All six indexes had 1,341 vectors. The two language columns count top-ten
hits out of 50. The other hit counts are out of 100. The language filter
refers to the ontology. It does not translate the question or the input graph.

| Wording | Ontology | Top 1 | Top 3 | Top 10 | EN | SR | MRR | Text bytes | Index bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Previous | Full | 0 | 0 | 0 | 0 | 0 | 0.004 | 3,732,023 | 7,515,183 |
| Automatic | Full | 2 | 11 | 26 | 18 | 8 | 0.097 | 93,302 | 3,835,314 |
| Ten templates | Full | 23 | 35 | 43 | 40 | 3 | 0.310 | 72,117 | 3,814,669 |
| Previous | Filtered | 0 | 0 | 2 | 0 | 2 | 0.008 | 1,202,593 | 4,640,385 |
| Automatic | Filtered | 14 | 25 | 46 | 32 | 14 | 0.241 | 53,084 | 3,449,728 |
| Ten templates | Filtered | 25 | 44 | 57 | 40 | 17 | 0.367 | 52,553 | 3,449,737 |

The full-ontology baseline always ranked a label first. When label candidates
were excluded after scoring, its top-ten hits increased from 0 to 21, and
the automatic renderer moved from 26 to 27. Candidate mix explains much
of the gap between these two conditions. The automatic renderer put some
statement about the correct subject in the top ten 62 times, but the exact
target appeared only 26 times. Finding the entity alone is insufficient.

For "What is the capital of Connecticut?" the reference statement ranked
494th in the full baseline, sixth with automatic wording and first with the
filtered automatic renderer. The corresponding Serbian question ranked
224th, 104th and 352nd. Even the combined condition put the Serbian target
70th. We checked both questions against all six projections through
`SERVICE vec:search` with K = 10 and an RDF join. All twelve checks agreed
with the recorded top-ten membership. This example illustrates why a
subsequent RDF filter alone cannot recover missed candidates.

The initial five rankings reproduced exactly in a second pass that also
included the combined condition. Results are sensitive to the English-only
model, the sampled predicates and question wording. This is a small retrieval
diagnostic, not an estimate of general multilingual QA performance.

## Multilingual model comparison

The [E5 report](../../../evidence/dbpedia-ranking-e5.json) uses the same
questions, candidate hash, model input texts, ontology versions and scoring
code as the Apple run. All six variants have 1,341 candidates and 1,341
vectors. These are retrieval results on 50 facts, each queried in two
languages. The dataset contains entity names in the questions and targets.
It does not test free-form QA on an unseen knowledge graph.

| Wording | Ontology | Top 1 | Top 3 | Top 10 | EN first / 50 | SR first / 50 | MRR | Index bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Previous | Full | 19 | 47 | 93 | 8 | 11 | 0.413 | 8,888,440 |
| Automatic | Full | 48 | 98 | 100 | 35 | 13 | 0.721 | 5,208,571 |
| Ten templates | Full | 73 | 98 | 100 | 41 | 32 | 0.855 | 5,187,926 |
| Previous | Filtered | 41 | 71 | 100 | 22 | 19 | 0.599 | 6,013,642 |
| Automatic | Filtered | 80 | 100 | 100 | 46 | 34 | 0.895 | 4,822,985 |
| Ten templates | Filtered | 72 | 97 | 100 | 41 | 31 | 0.844 | 4,822,994 |

For the filtered automatic condition, 80 targets were first, 17 second and
3 third. In all 20 misses the first result had the correct subject. In 15
it was a label. Excluding label candidates after scoring moves the first
place count to 95. This is an offline diagnostic for these relation
questions. Label questions would require keeping those candidates.

The same filtered automatic configuration with Apple had 14 targets first
and 46 in the first ten. Changing the model improved 84 ranks, tied 13 and
worsened 3. For the English capital of Connecticut question both models
ranked the target first. The Serbian version moved from 352nd to second.
The extra 256 float32 coordinates per row cost 1,373,184 bytes per index.
The longer model identifier adds another 73 bytes.

### Local model and replay

The external inference step used the public
[intfloat/multilingual-e5-base model](https://huggingface.co/intfloat/multilingual-e5-base/tree/d128750597153bb5987e10b1c3493a34e5a4502a).
The Rust database has no model runtime dependency. No RDF or questions
were sent to an inference API.

- Revision `d128750597153bb5987e10b1c3493a34e5a4502a`.
- Weights SHA-256 `a18a44fad1d0b46ded15928144138cff1135d5cc8233bdd90be5f18822de09a7`.
- Tokenizer SHA-256 `62c24cdc13d4c9952d63718d6c9fa4c287974249e16b7ade6d5a85e7bbb75626`.
- PyTorch 2.8.0, Transformers 4.57.6, Tokenizers 0.22.2. Local MPS
  inference in FP16, evaluation mode, FP32 masked mean pooling, L2
  normalization and 768 stored FP32 coordinates. Include special tokens
  in the mean, excluding padding. Pad on the right to the next bucket
  of 16, 32, 64, 128, 256 or 512, at most 64 inputs and 4,096 padded
  tokens per batch.
- Use the model's [retrieval convention](https://huggingface.co/intfloat/multilingual-e5-base)
  with `passage: ` before each document and `query: ` before each question,
  including Serbian. The unprefixed texts remain the keys of the s3graph
  embedding protocol. The provider cached 4,434 distinct prefixed inputs.
- Truncate to 512 tokens including the final separator. This affected
  749 previous full-ontology inputs and 215 previous filtered inputs.
  No current-renderer text or question exceeded the limit.
- All 600 reference ranks agreed with an independent float64 cosine check
  on the cached embeddings. The maximum absolute target score difference
  was below 4e-15. Two real SPARQL queries about Connecticut with K = 10
  matched all twelve expected ranks across both languages and six variants.

To retest with a compatible external provider, prepare a fresh directory
as above. The build script discovers the provider's model ID using an empty
JSON array. The model ID must be identical in both phases and must identify
the retrieval convention as well as the weights. The example environment
variable below tells an external adapter which prefix to use. The database
does not add the prefix. This split is specific to the benchmark, which
builds the indexes before querying them.

```sh
E5_ROLE=passage sh "$scripts/build.sh" "$run" "$provider" target/debug/s3graph
E5_ROLE=query target/debug/examples/dbpedia "$run" "$provider" > "$run/report-e5.json"
```

As for Apple, pass the previous renderer as a fourth build-script argument
to reproduce the two historical controls. The model weights and the
run-specific vector cache are not distributed with the project. Do not
infer a latency or memory comparison from this cached experiment.

## Candidate selection and INT8

[Paired Rust runner](../../projection_ablation.rs) · [Raw ranks, first hits, I/O and timings](../../../evidence/dbpedia-ablation.json) · [API and format](../../../TRIPLE_PROJECTIONS.md#candidate-selection)

This run keeps the local E5 model, source graph, 100 relation questions,
six FP32 projections and question embeddings from the previous run.
All 600 baseline ranks and first-hit IDs matched the saved reference.
The primary condition is the previous best automatic renderer, using the
English and untagged ontology annotations without handwritten templates
(`urn:rank:english`). The name identifies the annotation filter. Questions
still include both languages.

The four cases vary candidate selection and stored document encoding.
The model receives exactly the same texts in all cases. The automatic
candidate rule uses the question, never the answer key. It scored the
666 non-label triples for 95 questions and all 1,341 triples for the five
ambiguous “Who was ...” questions. This graph has one vector per triple.
That gives 69,975 cosine evaluations instead of 134,100 per pass.
Converting each projection reused all its vectors without running E5.

### Exact statement retrieval

| Selection | Encoding | First / 100 | EN / 50 | SR / 50 | Top 3 / 100 | MRR | Label controls / 100 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| All | FP32 | 80 | 46 | 34 | 100 | 0.895 | 100 |
| Auto | FP32 | 95 | 50 | 45 | 100 | 0.975 | 100 |
| All | INT8 | 78 | 45 | 33 | 100 | 0.885 | 100 |
| Auto | INT8 | 96 | 50 | 46 | 100 | 0.980 | 100 |

The 100 additional label controls use the same 50 subjects. They ask
“What is the label for X?” and “Kako se zove entitet X?” using the DBpedia
IRI suffix. Each target is an actual English `rdfs:label` triple. These
deliberately easy prompts often contain the answer with underscores. They
check that label access survives filtering. They are reported separately
and do not demonstrate generalization to unseen language or domains.
The relation templates were also known when developing the filter.

With all candidates, rounding gained one first place and lost three. With
auto selection it flipped only the Serbian Connecticut question. A local
SPARQL SERVICE joined to the RDF graph returned the following top two on
retained FP32 and INT8 snapshots, respectively.

| Predicate and object | FP32 cosine | INT8 cosine |
| --- | ---: | ---: |
| largestCity · Bridgeport | 0.855539 | 0.855092 |
| capital · Hartford | 0.855343 | 0.855112 |

The extra hit is a near tie. The four remaining misses all placed the author
ahead of the publisher on Serbian questions. The target ranked second each
time. Even the historical renderers can lose hits from quantization.

| Renderer and ontology | All FP32 | Auto FP32 | All INT8 | Auto INT8 |
| --- | ---: | ---: | ---: | ---: |
| Previous, full | 19 | 38 | 18 | 36 |
| Automatic, full | 48 | 88 | 47 | 89 |
| Templates, full | 73 | 95 | 72 | 96 |
| Previous, filtered | 41 | 58 | 39 | 57 |
| Automatic, filtered | 80 | 95 | 78 | 96 |
| Templates, filtered | 72 | 92 | 71 | 93 |

### Local retrieval cost

Release build on macOS, top K = 10. Each cold observation runs in a fresh
child process with a pinned snapshot and precomputed question vector.
The timer covers the first search, including index reads, integrity checks,
decoding, ranking and hit construction. It excludes process startup, opening
the snapshot, model inference, SPARQL execution and network access. The OS
file cache was not flushed. RSS is the process high-water mark through that
search, including opening the database and excluding the model. Each case
uses eight interleaved cold probes on the first question. Warm measurements
use an untimed pass, then five passes over all 100 relation questions with
rotating case order. The runner requires zero further data reads during
those passes. Percentiles use the nearest-rank method.

| Selection | Encoding | Projection B | Local ranges | First p50 ms | Warm p50 ms | Warm p95 ms | Peak RSS p50 MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| All | FP32 | 4,822,985 | 3 | 27.076 | 0.770 | 0.825 | 16.16 |
| Auto | FP32 | 4,822,985 | 3 | 26.622 | 0.399 | 0.765 | 16.14 |
| All | INT8 | 1,733,321 | 1 | 13.187 | 0.802 | 0.858 | 13.14 |
| Auto | INT8 | 1,733,321 | 1 | 12.828 | 0.415 | 0.799 | 13.11 |

The 1,341 × 768 coordinates occupy 4,119,552 B in FP32 and 1,029,888 B
in INT8. Other fields and page digests occupy 703,433 B in both. The
projection shrank 64.1%. This excludes the RDF graph, catalog and retained
versions. The single measured conversion took 173.833 ms including commit
and verification, writing 1,736,220 B including metadata. Filtering alone
does not reduce first-load bytes. INT8 alone was 4.2% slower on a warm scan.
Combined warm p50 fell 46.1%, while p95 fell only 3.2%. Five percent of
relation questions retained all candidates. These are local range reads,
with no S3 requests or end-to-end inference timings.

### Replay

Use the static E5 run directory and provider described above. Include
support for the 100 new label questions in query mode. Their exact texts
are in the `labels` array in the raw file. The runner takes a temporary
copy of the local fixture under the run directory, keeps the FP32 snapshot
pinned and quantizes its indexes. Use a quiescent benchmark fixture.
The input directory and original database are preserved.

```sh
cargo build --locked --release --example projection_ablation
E5_ROLE=query target/release/examples/projection_ablation \
  "$run" "$provider" evidence/dbpedia-ranking-e5.json > "$run/ablation.json"
```

The benchmark checks all projections present in the fixture, including the
optional previous renderer if supplied. To compare with a newly regenerated
E5 reference, pass the corresponding `report-e5.json` as the last argument.
Raw results store one-based target ranks, zero-based winning fact line IDs
in `facts.nq`, and the eligible count per question in input order. Missing
targets receive reciprocal rank zero.

## Vector query planning

[Runner](../../vector_planner.rs) · [Raw samples](../../../evidence/dbpedia-vector-planner.json) · [SPARQL example](../scoped.rq) · [Planner](../../../src/planner/vector.rs)

The measurement uses the same DBpedia facts, multilingual E5 query vectors,
English and untagged ontology, automatic text renderer, INT8 projection
and `vec:auto` candidate policy as the previous combined case. Each timed
operation parses and runs SPARQL, including any RDF conditions and complete
row materialization. The earlier direct-vector timings exclude these costs.

An inner `FILTER EXISTS` in the service selects eligible owners before top K.
An outer mandatory graph pattern checks returned triples after top K.
The reference and optimized plans use identical SPARQL within each row.
The reference scores all family candidates before testing RDF membership
and selecting K, then delegates the graph join to the normal evaluator.
The prefilter checks membership before scoring. The probe binds the service
results into the outer graph pattern through a lateral join. K is 10.

### Warm median milliseconds

| Workload | Reference | Prefilter only | Probe only | Both enabled | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: |
| One entity, no outer join | 0.505 | 0.119 | — | — | 4.24× |
| One entity, fixed graph | 1.755 | 1.358 | 0.557 | 0.162 | 10.83× |
| One entity, variable graph | 36.098 | 35.564 | 0.678 | 0.201 | 179.59× |
| Birthplace cohort, variable graph | 36.135 | 36.492 | 0.854 | 0.474 | 76.23× |
| Global relations, variable graph | 35.765 | — | — | 0.624 | 57.32× |
| Global label controls, variable graph | 36.063 | — | — | 0.645 | 55.91× |

The last two rows use the existing global top K syntax. Only the probe
applies. With no outer join, only the prefilter applies. Dashes indicate
redundant combinations that were not timed. The cohort median increased
1% with prefilter alone. Its p95 decreased from 41.502 to 39.455 ms.

- **One entity** uses the longest exact English label substring found in
  the question, retaining every subject with that label. The runner supplies
  this RDF condition. The planner receives no target SPO or answer key. All
  100 prompts contain an exact label by construction. This artificially
  selective workload measures a known entity, not general entity linking.
- **Birthplace cohort** selects every subject with `dbo:birthPlace`, the
  most common non-label predicate in this slice. Each question has 59 RDF
  witnesses and 36 distinct subject keys. The same restriction applies
  even when the question is unrelated to birthplace. Only 36 of 100 target
  statements survive this constraint. This row measures cost and parity.
- **Verification** matches `GRAPH ?g { ?s ?p ?o }` after scoring. The fixed
  case names `<urn:dbpedia:facts>` explicitly. The old variable-graph plan
  scanned 23,857 rows per query including the ontology. The fixed case
  scanned only 1,341. Both optimized entity plans yielded 623 outer RDF
  rows across the entire 100-question pass. This explains the large
  difference between the two speedups. It is specific to that join shape.
- **Scoring** fell from 69,975 cosine calculations per 100 questions to
  641 with known entities or 27,580 with the cohort. The global relation
  case still scores 69,975 vectors. One hit per eligible triple is selected
  even if multiple witnesses qualify it. The index still scans owner lists.

All 5,400 timed results matched an exhaustive reference in order, including
the hit IRI, three RDF terms and typed score. That reference scores the
full candidate family through the Rust vector API and applies membership
independently from the raw N-Quads fixture before taking K. Global ranks
also matched the prior saved report. The entity and global relation cases
each put 96 of 100 answers first and the other four second. Their full result
sets differ. The 100 global label controls all placed the target first.

### First search and resources

Fresh child process with a pinned local snapshot for each sample. Five
rotated repetitions of the first entity question with variable graph.
The table reports medians. Data reads count physical local tx-data ranges,
excluding catalog traffic. Peak RSS includes opening the snapshot and a
single precomputed question vector. The OS file cache was left intact.

| Plan | First ms | Peak RSS MiB | Data reads | Data bytes | Warm p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Reference | 48.666 | 33.41 | 18 | 1,973,281 | 38.847 |
| Prefilter | 48.530 | 33.59 | 18 | 1,973,281 | 39.443 |
| Probe | 13.326 | 14.84 | 2 | 1,766,196 | 1.022 |
| Both | 12.941 | 14.86 | 2 | 1,766,196 | 0.324 |

The optimized first search reads the entire 1,733,321-byte projection and
one 32,875-byte RDF range. The mandatory scope shares the outer reader's
page cache. All warm samples recorded zero physical tx-data reads.
Neither inference, HTTP nor S3 latency is included. The numbers represent
this local release build and small fixture.

### Replay the planner benchmark

Use the static FP32 E5 fixture and a local query provider supporting both
question groups, as described above. The runner quantizes a temporary copy,
checks the fixture digest, warms each plan once, then rotates plan order
through three passes of 100 questions per workload. The precomputed query
vectors are shared across plans. The timed interval includes the in-memory
provider lookup. Timing percentiles use nearest rank.

```sh
cargo build --locked --release --example vector_planner
E5_ROLE=query target/release/examples/vector_planner \
  "$run" "$provider" evidence/dbpedia-ablation.json > "$run/plans.json"
```

## Automatic RDF candidate selection

[Runner](../../grounding.rs) · [Raw measurements](../../../evidence/grounding.json) · [Initial blend](../../../evidence/grounding-blend.json) · [Search semantics](../../../TRIPLE_PROJECTIONS.md#automatic-rdf-candidate-selection) · [Dashboard query](../grounded.rq)

Can the caller omit the RDF constraint? The runner passes the question
verbatim to a local SERVICE. It supplies no entity IRI, label, predicate,
answer key or existential filter to the engine. The outer
`GRAPH ?g { ?s ?p ?o }` verifies returned statements at the same snapshot.
The target SPO is used for grading. The four plans use the same E5 model,
INT8 encoding, question vectors, source data and outer query.

- **Auto** is the previous question-family heuristic with the existing
  lateral join enabled. This is the starting point for all four runs.
- **Entities** adds names, aliases, IRI tails and inverted postings over
  assertions and their supporting facts. It works on the original object.
- **Ontology** adds concept similarity and verified OWL property paths to
  Auto. It leaves the full candidate family eligible.
- **Both** uses the default after `projection ground`. It scores concepts
  only for surviving assertions. No `vec:candidates` option is supplied.

### Warm SPARQL latency

Medians in microseconds. Each cell includes parsing, local lookup of the
question vector, ranking, the outer RDF join and materializing results.
Three passes with rotating order, 3,888 timed queries. Every response matched
the corresponding Rust API result including order and typed scores.
No warm run read additional physical data ranges.

| Workload | Auto | Entities | Ontology | Both | Auto / Both |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100 DBpedia relations, K = 1 | 454 | 64 | 548 | 66 | 6.88× |
| 100 DBpedia relations, K = 10 | 539 | 110 | 631 | 110 | 4.90× |
| 100 DBpedia label controls, K = 10 | 554 | 55 | 579 | 53 | 10.45× |
| 24 trip questions, K = 10 | 151 | 122 | 157 | 125 | 1.21× |

**The K = 1 control has identical answers and cardinality.** All four
ordered result digests match across the 100 questions. P95 fell from
651 to 76 µs with both features. At K = 10, the narrower candidate set
also reduces returned rows per pass from 1,000 to 623 for relations,
1,000 to 100 for labels and 240 to 165 for trips. Do not attribute the
entire K = 10 difference to cosine calculations.

At K = 10 the Auto relation and label digests match the previous
[unrestricted planner runs](../../../evidence/dbpedia-vector-planner.json).
Entities and Both each reproduce the earlier manual label restriction
for all 623 relation hits, including order and score. The explicit
restriction previously required the fixture to extract a name and insert
a SPARQL condition. Here the engine links names on its own. This equality
is specific to the sample. An entity may also occur as an object or in a
supporting fact, which a subject-only filter would miss.

### Retrieval quality

| Target ranked first | Auto | Entities | Ontology | Both |
| --- | ---: | ---: | ---: | ---: |
| DBpedia relations | 96/100 | 96/100 | 96/100 | 96/100 |
| Label controls | 100/100 | 100/100 | 100/100 | 100/100 |
| Trips | 9/24 | 10/24 | 10/24 | 11/24 |

The four remaining DBpedia answers rank second. All modes found 21 of
24 trip targets in the first three and all 24 in the first ten. Trip
MRR changed from 0.615 to 0.664. The Serbian “Pera je otišao na posao”
moved from the employer statement to the correct assertion that the trip
ended at Acme. The source also contains a trip to Red Oak. Only the Acme
destination matches the end of the traveller → employer path. The English
question was already first. “Gde radi Pera?” still ranks the employer
fourth. One possessive name form triggered a broad fallback. Trip targets
use the unique subject and predicate pair from [queries.tsv](../benchmark/queries.tsv).

A first trial blended 90% statement cosine with 10% concept cosine, taking
the stronger of the direct and verified chain descriptions. It reduced
DBpedia first hits to 94, reached 13 on trips and kept the Serbian trip
second. The retained heuristic only rewards positive evidence and uses a
weight of 0.2. It recovered the two DBpedia hits, at the cost of two trip
first hits versus the initial blend. Both scores were evaluated on the
same development questions. Neither is a held-out accuracy estimate.
The 100 DBpedia relation questions cover 50 facts in two languages and
contain exact names. Label controls repeat IRI suffixes. These tests do
not establish robust performance on unseen entities or inflected names.

### Work and storage

Per 100 relation questions Auto scored 69,975 statement vectors.
Entities scored 641. Ontology scored 69,975 plus 9,000 concept vectors.
Both scored 641 plus 460, a 98.43% reduction in total cosine evaluations.
Entity selection accounts for the speedup. Ontology ranking alone added
17% to median relation latency.

The DBpedia object grew from 1,733,321 to 1,832,205 bytes (+5.70%).
Grounding reused all 1,341 document vectors and added 128 concept rows.
The local commit took 94.1 ms with the concept vectors already available
and wrote the entire new data object. Retained versions still own their
old objects. The first query on a pinned snapshot includes opening the
projection and constructing the relevant in-memory indexes.

| First relation query, K = 10 | Auto | Entities | Ontology | Both |
| --- | ---: | ---: | ---: | ---: |
| Median ms | 13.330 | 13.552 | 13.954 | 14.138 |
| Process peak RSS MiB | 14.81 | 14.83 | 14.94 | 14.97 |
| Data ranges | 2 | 2 | 2 | 2 |
| Data bytes | 1,766,196 | 1,766,196 | 1,865,080 | 1,865,080 |

Five fresh child processes per plan, first question only. OS file cache
left intact. The RSS includes one question vector and an open snapshot.
The timing excludes opening the snapshot, neural inference, HTTP and S3.
These are local data ranges, excluding catalog traffic. A service that
opens a fresh reader for each request can pay the first-query cost
repeatedly. The benchmark offers no network performance guarantee.

### Reproduce

Use the same FP32 DBpedia input directory and two local model adapters
described above. Both adapters must identify the same immutable model.
The passage adapter handles the concept map from `projection concepts`
and the 19 trip contexts, and the query adapter handles the 200 DBpedia
questions plus the 24 trip prompts. Cache these inputs using the E5
convention above. The runner materializes vectors before timing queries.
It copies the input database to a temporary directory, quantizes the
English projection and publishes an augmented version. The trips graph
uses an independent temporary database.

```sh
cargo build --locked --release --example grounding
target/release/examples/grounding "$run" "$passages" "$questions" \
  evidence/dbpedia-ablation.json evidence/dbpedia-vector-planner.json \
  > "$run/grounding.json"
```

The optional final input checks prior result digests. The output includes
individual timings, first-hit IDs, per-question ranks, returned rows,
fallbacks, RDF path counts, physical reads and memory samples.

## Entity masking and predicate matching

[Implementation](../../../src/tx/projection/grounding/intent.rs) · [Usage](../../../TRIPLE_PROJECTIONS.md#separate-the-question-from-the-predicate) · [Raw results](../../../evidence/masking.json) · [Extra questions](../benchmark/transfer.tsv) · [Extra results](../../../evidence/masking-transfer.json)

This experiment scores retrieval of an **asserted statement**. The answer key
for DBpedia is an exact triple. Each trips answer is a unique subject and
predicate pair. Returning the right company through the wrong predicate
counts as a miss. Both languages count independently. The four plans share
the same grounded INT8 snapshot, E5 weights, RDF eligibility and fact vectors.
Only their ontology input and role ranking differ. A is `grounded`, B is
`masked`. The controls measure each change separately.

| First hits | A | Mask only | Predicate matching | B |
| --- | ---: | ---: | ---: | ---: |
| DBpedia relations, 100 | 96 | 96 | 96 | 96 |
| DBpedia labels, 100 | 100 | 100 | 100 | 100 |
| Trips, 24 | 11 | 11 | 19 | 21 |
| Original set, 224 | 207 | 207 | 215 | 217 |
| Additional questions, 24 | 8 | 8 | 17 | 18 |

A separate relation run with K = 1 returned the same first-hit IRIs for
all four plans. At K = 10 every plan retrieved all 224 targets. The
runner verifies identical eligible quad IDs and bitwise original cosines
before truncation across 641 relation, 100 label and 174 trip candidates.
Over three rotated rounds it compares all 3,888 timed SPARQL answers
(including K = 1) against the Rust precomputed-vector API, including
scores, and checks archived A result digests, ranks and first-hit IDs.
The extra set adds 288 timed answers and 213 eligible candidates.

On the original trips set B improved destination hits from 5 to 7,
employment from 4 to 6, and names from 2 to 8, each out of eight.
Top three improved from 21 to 23 and MRR from 0.664 to 0.927.
Both “Pera went to work” and its Serbian version select the asserted
destination Acme with an independent verified employer path. The
reversed intent is still problematic. For “Gde radi Pera?” the same
destination wins, while the employer statement ranks fourth. The
English employer question ranks the correct statement second, as
does “Mira visited Acme” for the destination. Masking alone produced
no top-one improvement. The four DBpedia misses are unchanged Serbian
publisher questions, all at rank two.

The [first implementation](../../../evidence/masking-initial.json)
gave B 19/24 trips and 94/100 DBpedia relations. It favored direct
endpoints even when the linked person was a witness along a verified
path, and applied a second predicate adjustment even to uniform roles.
This hurt both versions of “Pera went to work” and two Serbian DBpedia
questions. The current algorithm credits verified path participants
and applies the role adjustment only in competitions between roles.
This was development on the original 224 questions.

After fixing the algorithm, we wrote 12 additional English/Serbian
pairs covering destinations, travellers, forward and inverse employment,
types and names. B retrieved 23/24 in the top three versus 18/24 for A.
All four retrieved 24/24 in the top ten. The extra questions reuse the
same 19 facts and ontology. They test phrasing and direction, with no
further tuning, and say little about unrelated datasets.

### Cost

Median / p95 in microseconds for warm local SPARQL with a mandatory
graph check, precomputed query vectors and the same three rounds.

| Workload | A | Mask only | Predicate matching | B |
| --- | ---: | ---: | ---: | ---: |
| DBpedia relations, K = 1 | 67 / 87 | 78 / 105 | 69 / 91 | 77 / 102 |
| DBpedia relations, K = 10 | 117 / 177 | 129 / 196 | 118 / 182 | 129 / 192 |
| DBpedia labels, K = 10 | 57 / 71 | 58 / 76 | 58 / 73 | 58 / 75 |
| Trips, K = 10 | 122 / 156 | 128 / 160 | 124 / 153 | 130 / 155 |
| Extra, K = 10 | 136 / 156 | 143 / 160 | 139 / 162 | 140 / 158 |

The median first DBpedia relation query in five fresh processes took
15.199 ms for A and 15.190 ms for B. Process peak RSS was 15.45 MiB
and 15.44 MiB, respectively. Differences this small are noise. Each
process loaded both available input vectors for this first question.
Every plan read two data ranges totaling 1,865,080 bytes. The grounded
DBpedia object is 1,832,205 bytes and the trips object is 23,355 bytes.
B adds no persistent data. No warm data reads were recorded. All plans
scored 641 document vectors and 460 ontology vectors per 100 DBpedia
relation questions. The measurement excludes model memory, snapshot
opening, HTTP and S3. OS caches were left intact.

[Model inputs](../../../evidence/masking-inputs.json) · [Raw inference timings](../../../evidence/masking-inference.json)

Separately, a resident local `intfloat/multilingual-e5-base` on Apple
MPS encoded each original question on its own and in a batch with its
optional mask. B used 123 extra strings per 224 requests, with 53
distinct masks. Inputs were uncached for this timing. A batch of two
is one model call. For the 100 label controls both paths used a single
input. The two timings there give an indication of run-to-run variation.

| Model only, median / p95 in ms | Original | Batch with optional mask |
| --- | ---: | ---: |
| DBpedia relations | 9.020 / 12.570 | 9.935 / 13.356 |
| DBpedia labels | 9.555 / 14.104 | 9.736 / 14.412 |
| Trips | 9.370 / 14.353 | 10.236 / 19.377 |

Load the model revision from the inference file in evaluation mode.
Use FP16 weights and FP32 masked mean pooling and L2 normalization.
Use three CPU threads, the tokenizer from the same revision and the
`query: ` prefix. Pad with ID 1 to the first fitting width in
16, 32, 64, 128, 256, 512. Time tokenization through the synchronous
CPU copy of the result. Warm up on the first 12 relation pairs. For
each of three rounds visit trips, relations and labels in file order,
alternating execution order by question and round. Use the median
and nearest-rank p95 over all samples. One trip batch took 162 ms,
included in the samples. These are resident-model timings and exclude
process startup, download, database work and adapter IPC. The Rust
benchmark uses separately precomputed, length-bucketed vectors.

### Reproduce the four plans

Use the same E5 DBpedia source, passage and query providers as above.
A precomputed query adapter must also include the exact auxiliary
strings. For the separate extra run, use a fresh grounded trips database
with the same model, encoding and input as the primary comparison.
The final JSON argument to `--mask` is the archived baseline.

```sh
cargo build --release --locked --example grounding --bin s3graph
target/release/examples/grounding --mask "$run" "$passages" "$questions" \
  evidence/dbpedia-ablation.json evidence/grounding.json > "$run/masking.json"

trips=$(mktemp -d)
bin=target/release/s3graph
"$bin" tx "$trips" update --id seed examples/projection/people.ru
"$bin" tx "$trips" --embedder "$passages" projection create urn:trips \
  --graph urn:people --ontology urn:movement --ontology-version 1 \
  --model "$(jq -r .model evidence/grounding.json)" --encoding int8 --id build
"$bin" tx "$trips" --embedder "$passages" projection ground urn:trips --id ground
target/release/examples/grounding --transfer "$trips" "$questions" \
  > "$run/masking-transfer.json"
```

For the additional set the matching strings are in the `transfer.masks`
array of the raw results, in TSV order. The `projection mask` command
also prints each second input without invoking a query model.

## Question normalization

[Example SPARQL](normalized.rq) · [Usage](../../../TRIPLE_PROJECTIONS.md#normalize-the-question-before-embedding) · [Runner](../../grounding/normalization.rs) · [Raw samples](../../../evidence/normalization.json)

The four runs use the same grounded INT8 projections, original RDF question,
masked ontology input when available, role matching and K = 10. Only the
full text sent to multilingual E5 base changes. The reference uses
`vec:candidates vec:masked`. The first three groups are the original 224
questions. The extra 24 questions reuse the same small trips graph.

| First hits | Original | Strip final question marks | Lowercase | Both |
| --- | ---: | ---: | ---: | ---: |
| DBpedia relations / 100 | 96 | 96 | 95 | 96 |
| DBpedia labels / 100 | 100 | 100 | 100 | 100 |
| Trips / 24 | 21 | 22 | 19 | 21 |
| Original set / 224 | 217 | 218 | 214 | 217 |
| Additional set / 24 | 18 | 19 | 14 | 16 |

| Original set | First hits gained / lost | Top 3 | MRR@10 | Live p50 / p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Original | 0 / 0 | 223 | 0.9833 | 10.869 / 19.713 |
| Strip | 1 / 0 | 223 | 0.9855 | 10.645 / 18.890 |
| Lowercase | 1 / 4 | 223 | 0.9766 | 10.794 / 19.685 |
| Both | 3 / 3 | 223 | 0.9833 | 10.701 / 19.099 |

Stripping changed 204 original inputs, including four trips questions,
and 18 extra inputs. For “Gde radi Pera?” the employer moved from rank 4
to 1. For “Ko je izdavač dela „Heretics of Dune“?” the publisher moved
from 2 to 4. In the extra set one destination moved from 2 to 1, two
answers from 2 to 3 and one from 4 to 5. Extra-set MRR@10 was 0.8646,
0.8694, 0.7743 and 0.8090 respectively. These small sets include the
example that motivated the change. Leave normalization opt-in.

The runner compares every eligible statement ID across modes before
truncation (915 original and 213 extra, counting each question separately).
It checks the masks, baseline ranks and first hits against the previous
run. With batched precomputed inputs it compares every RDF row and score
from SPARQL against the Rust API. The additional run at K = 1 agreed on all
100 relation winners in each mode. The resident provider reproduced every
target rank and winning ID across all 2,976 timed calls at K = 10.
This checks retrieval of the target RDF statement, without evaluating
generated natural language answers.

Live latency includes a warm local SPARQL query, adapter IPC, model
inference and the RDF join. It excludes HTTP and snapshot opening.
Rotate modes by question and round, use three rounds and pool all 672
original samples per mode for nearest-rank percentiles. Each mode has
its own snapshot. E5 uses the pinned revision in the JSON, Apple MPS,
FP16 weights, FP32 mean pooling and normalization, 768 dimensions,
512 tokens and the query prefix described above. The small timing
differences do not establish a speedup.

With precomputed inputs, no warm data reads were recorded. The first
relation query in a fresh process read two local ranges totaling
1,865,080 bytes for every mode. Across five such processes per mode
the median peak RSS was 15,761,408 bytes each, excluding the model.
The two projection objects remain 1,832,205 and 23,355 bytes.

### Reproduce normalization

Use the quiescent E5 DBpedia source from the ablation experiment, the
grounded trips fixture from the previous section and a query provider
that accepts arbitrary questions. Keep the original source intact.

```sh
cargo build --release --locked --example grounding --bin s3graph
bin=target/release/s3graph
workdir=$(mktemp -d)
cp -R "$run/db" "$workdir/db"
"$bin" tx "$workdir/db" projection quantize urn:rank:english --id int8
"$bin" tx "$workdir/db" --embedder "$passages" projection ground urn:rank:english --id ground
target/release/examples/grounding --normalize "$workdir/db" "$trips" "$questions" evidence --live \
  > "$workdir/normalization.json"
```

Omit `--live` to skip per-request inference. Both runs initially embed
unique questions and masks in sorted batches of up to 64 per group.
Rebuilding the trips fixture assigns fresh blank node IDs to the OWL
property list. The runner records physical digests and verifies concept
inputs and reference results independently of those IDs.

## Entity linking

[Implementation](../../../src/tx/projection/grounding.rs) · [Rust benchmark](../../../benches/support/entity_links.rs) · [Per-question results](../../../evidence/entity-links.json) · [Short-title query](short-title.rq)

Three independent controls give eight combinations on the same snapshots.
Only the test binary exposes the legacy parser and the ablation switches.
The regular build uses all three changes. This experiment keeps question
normalization off. The two user inputs have no final question marks, so
`stripQuestionMark` in the example produces identical model input.

- **A, IRI parsing.** Extract the complete last path segment or fragment.
  Preserve internal colons as word boundaries. The previous code treated
  the suffix of `Chapterhouse:_Dune` as the entire name.
- **B, label priority.** Prefer a unique asserted name over a generated
  alias for the same normalized phrase. Two conflicting asserted names
  still broaden retrieval. With B alone, ignore unconfirmed IRI hints.
- **C, soft filtering.** Where only a unique generated name matches, keep
  eligible candidates and use a bounded 0.02 coverage bonus. With C alone,
  cross-source collisions still fall back to the broad search. With B and
  C together, labels resolve collisions and IRI-only hints affect scores.
  The bonus is a fixed heuristic, independent of the title or predicate.

### Method

Each arm opens its own snapshot and builds one in-memory alias index.
The final arm uses the shipping code path. All use `vec:masked`, the same
INT8 documents, typed RDF output, a graph join and deterministic ordering.
Each query runs three times, rotating the order by question and round.
The runner checks a digest over all returned bindings, including scores,
across repetitions. Ranks use the exact DBpedia triple or the unique
trips subject/predicate pair. The original 224 and extra 24 questions
are separate from the diagnostics and controls. The baseline must
reproduce the earlier unnormalized first hits and ranks.

The diagnostic checks where the *Heretics of Dune* author assertion lands
for the full title and for two spellings of the short question (one or
two spaces). These are diagnostic ranks only. This sample lacks the
novel *Dune* as a separate subject. The author of another book does not
establish the answer to an ambiguous question. K is 25 here, above the
16-row lateral probe threshold. Other groups use K = 10.

Two synthetic controls reuse all 100 relation questions and the same
answer key. They modify private copies of the snapshot and refresh the
projection once per control with the passage provider.

- **Collisions** adds 50 shadow IRIs generated from the target subjects'
  names. Each shadow has its own unrelated label. This tests competing
  aliases while preserving the original relation facts.
- **Missing labels** deletes the 50 target subjects' English label
  assertions. Some other edges and labels remain. This tests the cost
  of treating a useful IRI as weak evidence.

The timer covers a warm SPARQL query including ranking, joining and result
materialization. Per-group question vectors and masks are prepared in
sorted batches of up to 64. The optional live pass calls the resident
local E5 provider through the adapter on every request for the original,
extra and diagnostic sets. The runner compares winning statement IDs,
target ranks and candidate counts across the two paths. All times exclude
snapshot opening, initial link index construction and HTTP. The two
synthetic controls use precomputed query vectors only.

### Measured results

The original set stayed at 217/224 first hits and the extra set at 18/24.
All 248 answers were in the top ten. For each of those four groups all
eight arms returned identical row digests, including scores, within each
inference path. The original cases exercised no weak-only matches.
Across 744 warm samples per arm the combined live median changed by
23 microseconds, too little to claim a speedup. There were no extra
warm data reads on those groups. A second precomputed run reproduced
all answer digests in every group.

| Arm | Live p50 / p95, 248 cases (ms) | Short title rank | Collisions p50 (µs) | Missing labels top 1 / 100 | Missing labels p50 (µs) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline | 11.250 / 19.794 | missing | 628 | 59 | 129 |
| A | 11.219 / 19.735 | 1 | 688 | 59 | 126 |
| B | 11.242 / 19.537 | 1 | 134 | 52 | 651 |
| C | 11.257 / 19.598 | 2 | 629 | 53 | 652 |
| A + B | 11.209 / 19.466 | 1 | 115 | 52 | 650 |
| A + C | 11.234 / 19.767 | 1 | 649 | 53 | 651 |
| B + C | 11.219 / 19.711 | 2 | 136 | 53 | 649 |
| A + B + C | 11.227 / 19.705 | 1 | 115 | 53 | 648 |

The full title kept its seven candidates and the author in first place.
Both short inputs went from one candidate to 666 eligible relations
and 25 returned rows. C by itself retains the author but still boosts
the spurious IRI hint. A removes that hint entirely.

On the collision control, B reduced the total number of scored document
vectors from 67,605 to 641 for 100 queries at the same 96/100 first hits.
The combined median was 5.46 times faster. Each arm recorded one data
read during the three rounds. On the missing-label control the combined
arm scored 69,725 document vectors instead of 3,256 and was 5.02 times
slower. Three questions gained a first hit and nine lost one. C recovered
one first hit relative to A + B. All 100 targets remained in the top ten.
These controls measure the effect of source quality on candidate selection.
They are deliberately separate from the original questions. No performance
claim is made for arbitrary graphs, remote storage or cold model startup.

### Reproduce the eight combinations

Use the two grounded snapshots and query and passage providers from the
normalization experiment. Keep the source directories quiescent.
The runner writes partial progress after each group. Check the exit code
before using the report. Omit `LINK_LIVE` to skip per-query model timing.

```sh
LINK_DBPEDIA="$workdir/db" LINK_TRIPS="$trips" \
LINK_QUERY="$questions" LINK_PASSAGE="$passages" \
LINK_OUTPUT="$workdir/entity-links.json" LINK_LIVE=1 \
cargo test --locked --release --lib entity_link_ablation -- --ignored --nocapture
```
