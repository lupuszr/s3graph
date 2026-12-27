# QALD-9 English retrieval

The input to retrieval is the English text of each of the 150
[QALD-9 test questions](https://github.com/ag-sc/QALD/blob/master/9/data/qald-9-test-multilingual.json).
The ID associates a question with its output. No reference SPARQL, answer
type, keywords or expected values are provided to the search engine.
The first experiments measure retrieval. The final [answer plan experiment](#executable-answer-plans)
measures complete answer sets from generated local SPARQL.

## Results on all 150 questions

Each question in the primary test gets its own graph. The first two
columns count hits on a single guessed value from each ranked triple.
The last column requires the first guess to match the entire answer set.

| Candidates and ranking | First guess hits | Hit within ten | Exact first guess |
|---|---:|---:|---:|
| Up to 64 lexical candidates, original order | 4 | 17 | 3 |
| Same candidates, E5 (all three modes) | 16 | 32 | 12 |
| Expanded candidates, E5 cosine | 29 | 52 | 18 |
| Expanded candidates, grounded | 29 | 53 | 18 |
| Expanded candidates, masked | 29 | 53 | 18 |

The candidate graphs grew from 9,547 to 16,411 statements summed over
questions. Expansion raised coverage of at least one reference value from
45 to 67 questions. Even a perfect ranker limited to copying endpoints
would miss the other 83. In the expanded masked run, 58 questions had a
reference value somewhere in the first ten triples. The endpoint heuristic
selected one for 53. Of 88 questions with a single answer, 18 were correct
on the first guess. Among 50 single-pattern SELECTs, 33 had a hit within
ten, compared with 20 of 96 other SELECTs and zero of four ASK queries.
Only two expanded searches used a masked embedding. The comparison provides
little evidence about the effect of masking itself.

In question 183 expansion adds the spouse relation between Tom Hanks and
Rita Wilson, which ranks first. In question 66 the first triple gives
Rachel Stevens' birth date. Finding artists with the same birth date
requires another lookup.

The shared-graph controls produced 35 and 56 masked hits within ten before
and after expansion. The earlier query-dependent slice produced 75.
See the [run summaries](../../evidence/public-kb/semantic/summary.json)
and per-ID scores [before](../../evidence/public-kb/semantic/isolated.jsonl)
and [after](../../evidence/public-kb/semantic/isolated-expanded.jsonl)
expansion. The per-ID files retain the top triple and first guess for
masked mode. Reproduction also writes the full rankings for every mode.

## Data and experiment design

The primary runs start with nine English DBpedia 2016-10 dumps
(160,659,552 source rows, including duplicates). A Rust benchmark stage
streams them to select candidate statements. It validates RDF syntax before
retaining a candidate. The source scans and candidate graphs are offline
preparation. They do not represent the cost of answering a new question
against an existing full DBpedia vector index.

1. **Lexical shortlist.** Rank triples by distinct question tokens, endpoint
   coverage and predicate overlap after splitting names and filtering English
   stop words. Take at most 64 per question. The implementation ranks all
   questions in one pass per dump with separate accumulators. Ties use
   descending lexical triple order. This can favor labels over relations.
2. **Entity expansion.** Keep those candidates. Match contiguous spans
   beginning with a capitalized word against normalized DBpedia resource
   names. Prefer the longest nonoverlapping spans with outgoing DBpedia
   properties. Include up to 128 additional outgoing facts per question,
   cycling through distinct predicates before taking more values for a
   predicate. This second scan was added after inspecting the initial
   misses. Results on these same questions are exploratory.
3. **Isolated graphs.** Build an independent temporary s3graph database
   and projection for each question from just its candidates. Reuse only
   the embedding of identical passage text for the same provider. Reopen
   the snapshot and run three vector searches. Verify that every returned
   triple actually belongs to that question's graph. Discard the temporary
   database after each question.
4. **Shared graphs.** As a separate control, rank against the union of
   candidates for all questions. The baseline union contains 8,490 facts,
   the expanded union 14,483. Other questions can contribute useful facts
   and distractors. A further control uses 7,199 candidates from the earlier
   query-dependent 355,458-triple slice. That slice uses the reference
   queries in its construction, so it is unsuitable for a blind accuracy claim.

The source selector and the answer heuristic are example code. The actual
projection, ontology grounding, vector ranking, RDF verification and SPARQL
evaluation use s3graph. Every question uses the same [query template](semantic.rs)
with its text escaped as a literal. The service returns the ten highest
ranked triples and joins them to the original named graph. No predicates
from the question's reference query are supplied. Candidate modes rotate
in order across questions. All modes strip terminal question marks.

- `all` uses cosine scores of statement contexts.
- `grounded` adds entity linking, candidate selection and ontology evidence.
- `masked` can use a second embedding of the question with entity mentions
  masked for ontology matching. It also applies role preferences.

English and language-neutral ontology statements are loaded from the pinned
DBpedia 2016-10 ontology. We used the local intfloat/multilingual-e5-base
model, revision `d128750597153bb5987e10b1c3493a34e5a4502a`, 768 dimensions,
passage/query prefixes, FP16 inference on Apple MPS, mean pooling, L2
normalization, maximum length 512 and int8 storage. Runs shared a model
worker. Query timings include the service, query adapter, ranking and RDF
verification. They exclude scans, projection construction and grading.
Concurrent runs queued at the same model worker, so timings do not support
a speed comparison.

## Reading scores

Each result is an asserted triple. A hit can be incidental, especially for
a common literal, country or type. No score implies a proof of the relation.

- `pool_any` counts questions where any reference value occurs as a subject
  or object in the candidate graph. `pool_all` requires all values.
- `endpoint1`, `endpoint5`, `endpoint10` count questions with at least one
  reference value at either end of a triple in the first K results.
- `answer1`, `answer5`, `answer10` choose one endpoint per triple. The
  heuristic returns the object unless the object shares more distinct
  non-stopword tokens with the question than the subject does. In that
  case it returns the subject. A hit requires one expected value among the
  first K guesses. The same heuristic is applied to the lexical ordering.
- `exact1` requires that the single first guess equal the entire reference
  set. This can only happen on the 88 single-answer questions. Four ASK
  queries are counted as misses. `complete_evidence10` only checks
  containment of all reference values, even if incorrect values also occur.

IRI identity is exact. Literal values use their lexical form, with no
numeric tolerance. Reported subgroup labels use the reference algebra only
after retrieval is complete. The 50 single-pattern queries are SELECTs with
one basic triple pattern under projection or DISTINCT. Other SELECTs include
joins, filters and aggregates. The scores are diagnostic, not leaderboard F1.

## Reproduction

Run from the repository root with absolute paths to the local
`E5_PASSAGE` and `E5_QUERY` adapters described in [the main guide](README.md).
Use a fresh directory. The example writes frozen per-question candidates and
retrieved triples before grading. The reference file remains outside the two
search directories.

```sh
set -eu
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
mkdir -p work
d=$(mktemp -d "$PWD/work/qald-search.XXXXXXXX")
bash examples/public_kb/inputs.sh "$d/input" --search
"$bin" "$d/input" english
mkdir "$d/run"
cp "$d/input/english.json" "$d/input/ontology.nt" "$d/run/"
export RAYON_NUM_THREADS=6
"$bin" "$d/run" shortlist "$d/input"/2016-10-*.bz2
"$bin" "$d/run" expand "$d/input"/2016-10-*.bz2
for base in "$d/run" "$d/run/expanded"; do
    "$bin" "$base" isolated "$E5_PASSAGE" "$E5_QUERY"
    "$bin" "$base/isolated" grade "$d/input/qald-test.json"
    "$bin" "$base" semantic-seed "$E5_PASSAGE"
    "$bin" "$base" search "$E5_QUERY"
    "$bin" "$base" grade "$d/input/qald-test.json"
done
```

To reproduce the earlier-slice control, copy the English questions and
ontology to another directory and use the earlier validated N-Triples as
the only input to `shortlist`. Then run the shared graph steps.

## Follow one RDF edge from ranked anchors

The [planner](../../src/planner/vector/follow.rs) implements optional
[`vec:follow`](../../TRIPLE_PROJECTIONS.md#follow-a-vector-match-through-the-graph).
All three arms use the same frozen masked E5 projection for each question,
the same snapshot and a regular GRAPH join on the returned SPO and graph.
Each arm performs 12,996 document cosine comparisons per 150 questions.
The DBpedia neighborhoods have no vectors. Query text and language stay
unchanged. No reference terms or SPARQL enter the planner.

| Search over 150 questions | Hit at 1 | Hit at 5 | Hit at 10 | Exact first guess | Median | P95 |
|---|---:|---:|---:|---:|---:|---:|
| Vector anchors only | 29 | 48 | 53 | 18 | 13.11 ms | 23.71 ms |
| Follow in the original candidate graph | 30 | 49 | 53 | 19 | 13.48 ms | 24.36 ms |
| Follow in a separate neighborhood graph | 33 | 53 | 59 | 19 | 15.44 ms | 26.59 ms |

All counts refer to questions. A hit needs at least one reference value.
The scorer uses the far endpoint `vec:next` for new edges and retains
the original endpoint heuristic on direct hits. Keeping that heuristic
even for the new edges gives 31 first hits and 58 hits within ten in
the last arm. Counting either endpoint of the first ten triples gives
58, 58 and 63 respectively. The last arm gained five first hits and
lost one (languages in Estonia). It gained six hits within ten and lost
none. Single-pattern SELECTs went from 33 to 35 hits within ten, other
SELECTs from 20 to 24. All four ASK queries still missed.

### Inspecting the six new top-ten hits

| QALD ID | Returned value or values | What the path supports |
|---|---|---|
| 66 | Cameron Cartio, Gizem Saka, Vesna Pisarović | The complete set of three artists, using a shared typed birth date and asserted classes. |
| 143 | 030 | Berlin's area code is an asserted property of the right city. |
| 177 | 10 of 160 expected bridges | Matching bridge type supplies partial results. |
| 68 | United States | The path uses Bill Gates' residence. It does not establish his country of birth. |
| 126 | Alaska | The governor and state occur on a senator's record. This is indirect evidence. |
| 42 | India | Incidental hit via the film Two Countries. The search never counted caves. |

A match on the returned value can therefore overstate reasoning quality.
The experiment is exploratory. The [first implementation](../../evidence/public-kb/follow/exploratory.json)
promoted broad matches and reduced first hits to 24. We then protected
direct hits, selected one property for a shared-value probe and preferred
peers with matching class evidence. We inspected errors on this same test
set before rerunning it. No held-out generalization claim follows.

### Graph construction and costs

The original graphs hold 16,411 triples summed over 150 questions.
[Offline selection](neighbors.rs) takes only the top ten masked anchors
from each question's vector-only trace. For each source dump and
DBpedia resource endpoint it keeps up to 256 outgoing and 256 incoming
rows, plus up to 256 reverse matches per predicate and object pair
(excluding type and label). It adds asserted classes for retained subjects
from the two instance-type dumps. Source order and these caps can omit
real answers. No question borrows another question's graph. The separate
named graphs contain 846,015 distinct triples summed across questions,
including overlap with the anchors. They took 168 s to select on local
disk. All arms can see these graphs but only the last arm probes them.
This is a bounded replay, not an online full-DBpedia latency test.

In one pass, following the original graph used 3,490 index lookups and
150 local range reads (497,881 bytes). Following the neighborhood used
5,990 lookups, 844 local range reads (6,528,821 bytes) and inspected
136,871 rows. These are traversal counters, excluding the final GRAPH
join, projection I/O and model. Timings cover the full SPARQL query
including the local question encoder. Database setup, opening a snapshot,
offline selection, inserting neighbors and grading are excluded. Order
rotates by question, sharing a snapshot within each group. The final
three runs returned the same ranked rows. Median and nearest-rank P95
pool 450 latencies per arm. Peak runner RSS ranged from 56.9 to 63.6 MiB
across the three runs including setup and all arms. It excludes the
separate model worker. No S3 performance is inferred.

[Combined measurements](../../evidence/public-kb/follow/summary.json) and
[per-question scores](../../evidence/public-kb/follow/scores.jsonl)
include three latency samples per arm in microseconds. To reproduce from
the `expand` step above, start with a fresh expanded directory before
running the original `isolated` command.

```sh
base="$d/run/expanded"
"$bin" "$base" isolated "$E5_PASSAGE" "$E5_QUERY" --retain
"$bin" "$base" neighbors "$base/isolated/retrieved.jsonl" "$d/input"/2016-10-*.bz2
for run in run1 run2 run3; do
    "$bin" "$base" follow "$E5_QUERY" "$run.jsonl"
    "$bin" "$base" grade-follow "$d/input/qald-test.json" "$run.jsonl" "$run"
done
```

The benchmark verifies unchanged projection metadata, baseline rank order,
asserted quad membership, anchor IDs, edge adjacency, answer direction
and unique results. The query log contains all returned tuples. Use a new
output name on each replay. Replaying an identical neighborhood insertion
uses its original commit receipt.

## Executable answer plans

The optional [answer service](../../TRIPLE_PROJECTIONS.md#generate-an-answer-plan)
uses the same E5 model, projection and per-question snapshots as the experiment
above. It generates and ranks read-only SPARQL queries. The unit of evaluation
here is the **set of answer values for one question**.

| Mode | Macro F1 | Precision | Recall | Exact sets / 150 | Any correct / 150 | Median ms | P95 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| First masked guess | 14.96 | 19.33 | 14.04 | 18 | 29 | 12.28 | 21.91 |
| First guess after following an edge | 15.94 | 22.00 | 14.91 | 19 | 33 | 14.23 | 24.49 |
| Direct plan | 24.81 | 24.98 | 26.66 | 31 | 45 | 12.88 | 22.84 |
| Automatic plan | 30.05 | 30.59 | 31.16 | 39 | 52 | 13.90 | 25.39 |

The old arms predict a single endpoint of the first ranked fact, using the
same [direction heuristic](qa_metrics.rs) and any explicit next binding as
before. They cannot recover a complete list with more than one answer. The
new arms take all distinct results of the highest-ranked eligible query.
This compares the whole answer policy, including set formation. The direct
and automatic arms isolate the incremental contribution of graph expansion,
class constraints and joins under that policy. Their difference was 5.25 F1
points and eight exact sets. Versus the previous follow arm, automatic
planning improved F1 on 33 questions and lost on four. It gained 21 exact
sets and lost one. No error bars or speedup claims are inferred from the
small timing differences.

The [grader](qa_metrics.rs) compares URI identities and literal lexical
forms as in earlier experiments. It keeps booleans separate, ignores literal
language and datatype for this metric and counts abstentions as zero. Macro
F1 is the mean of 100 × 2 × intersection size divided by the sum of the two
set sizes per question. Precision and recall are averaged separately.
The grader sees the reference answers only after writing the trace. The
reference SPARQL determines reporting groups only. The development process
included examining errors on this test set and tightening the conditions
for a second edge and for ASK. Results are exploratory and cannot establish
generalization to unseen questions or a ranking against published systems.

| Reference group | Questions | Follow F1 | Direct F1 | Auto F1 | Auto exact |
|---|---:|---:|---:|---:|---:|
| Single triple pattern | 50 | 34.00 | 54.06 | 58.13 | 28 |
| Other SELECT | 96 | 7.20 | 10.60 | 16.68 | 11 |
| ASK | 4 | 0 | 0 | 0 | 0 |
| Multiple reference values, overlaps SELECT groups | 62 | 7.93 | 18.66 | 26.74 | 13 |

For question 154 the selected query retrieved all 47 Danielle Steel books
by using the inverse author relation and a type constraint. For question 66
it joined two birth dates and returned all three artists. For question 68
the neighborhood lacked a direct country edge from Seattle. The plan
returned the city for a country question. Question 131 followed a language
edge one step too far and returned places. The four ASK questions failed
the evidence gate. An offline diagnostic selecting the best answer using
the reference among up to five ranked auto plans reached 37.14 F1 and 46
exact sets. That choice is unavailable to the running service.

### Verification and reproduction

All three passes reproduced the previous ranked base and follow tuples and
identical selected plans and answers. Each pass independently ran the 146
direct and 146 automatic selected SPARQL strings again on their own snapshots
and verified the answer sets. The separate five-plan diagnostic also checked
that its first query matched the service. The automatic arm retained 1,887
candidates across the 150 questions, executed 146 and skipped no oversized
result. Its generation probes inspected 78,331 rows. The inner RDF readers
accounted for 918 local reads and 6,439,801 bytes per pass, including plan
execution. The largest selected set had 257 values.

These are local query timings, including the question encoder, reading
candidate data and returning the plan text for the new service. They exclude
offline graph preparation, projection construction, opening the snapshot,
independent verification, the five-plan diagnostic and grading. Each question
rotates the four modes on the same snapshot. Each arm pools 450 timings
using nearest-rank percentiles. Peak RSS for the entire runner was 49.0 to
58.1 MiB, excluding the separate model worker. The graph slices and local
timings do not measure a complete DBpedia deployment or S3.

After the retained `follow` run above, use absolute paths for the model,
reference file and output location. The runner writes one JSONL record per
mode per question, including the diagnostic. The grader writes a fresh
directory per pass. See [pooled results](../../evidence/public-kb/plans/summary.json)
and [per-question scores and times](../../evidence/public-kb/plans/scores.jsonl).

```sh
out=$(mktemp -d "$PWD/plans.XXXXXXXX")
for n in 1 2 3; do
    "$bin" "$base" plans "$E5_QUERY" "$out/run$n.jsonl"
    "$bin" "$base" grade-plans "$d/input/qald-test.json" "$out/run$n.jsonl" "$out/run$n"
done
```

## Shared index and public DBpedia

This check separates the data used to generate a query from the data used
to execute it. It uses the same English texts, E5 model and 150 historical
QALD-9 answer sets as above. Every abstention and failed query scores zero.
See [measurements](../../evidence/public-kb/global/summary.json) and
[per-question outcomes](../../evidence/public-kb/global/scores.jsonl).

| Plan generation | Execution | Macro F1 | Exact | At least one correct |
|---|---|---:|---:|---:|
| Separate graphs, previous experiment | Separate graphs | 30.05 | 39 | 52 |
| Same frozen plans | Nine 2016-10 sources, streamed | 30.48 | 40 | 53 |
| Same frozen plans | Public DBpedia default graph | 14.11 | 14 | 30 |
| One shared index | Shared graph | 30.72 | 40 | 53 |
| Same shared plans | Nine 2016-10 sources, streamed | 31.15 | 41 | 54 |

**Frozen plans.** We took the auto arm of one completed run and kept the
chosen predicates, variables, joins, filters, aggregates and RDF constants.
We removed the two experiment-specific GRAPH wrappers in the parsed algebra.
The [public endpoint](https://www.dbpedia.org/resources/sparql/) executed
all 146 selected plans. Four questions had no plan. There were 145 distinct
queries and no detected endpoint errors in this arm. A separate COUNT over
its default graph returned 1,429,100,278 triples. This is a live service,
without a snapshot pin. Its English data covers a subset of the releases
and can change during a run. We checked response headers for partial rows
and timeouts. The database itself has no remote SERVICE handler.

The same book query returned 47 values on the old graph and 54 on the
endpoint. Of the 146 executed plans, 53 returned no value on the endpoint.
Answers can change with extraction, graph scope, aliases, data versions or
an incorrect plan that happened to work on the small graph. Replaying a
query on the endpoint tests its execution there. It does not measure a
fresh end-to-end question answering system over the full graph.

**Shared index.** All questions used a single snapshot with the union of
14,483 candidate triples, 13,899 passage vectors and a second named graph
loaded from 846,015 neighbor rows before deduplication. This pool is still
workload-dependent. The shared-plan endpoint replay lost connectivity on
15 questions and is excluded from the table. Its partial results are
retained with per-question error status.

**Archive control.** After freezing both sets of plans we streamed every
one of 160,659,552 input rows in the original nine English 2016-10 dumps
through the existing pattern filter. Reduction kept 14,640 distinct rows.
Validation excluded 20 malformed langString literals. Both sets of plans
were executed against the same s3graph index of 14,620 triples. The filter
uses lexical matches and propagated bindings for these queries. It can
miss equivalent serializations. This control has no per-entity fanout limit
at answer execution, but it is not a local index of the full release.

**Reproduction.** Use fresh directories and absolute paths. Start with
the expanded shared `search-db`, the retained `neighbors` files and a raw
`plans` trace. The `live-execute` and `live-candidates` stages send public
benchmark data to DBpedia. Only use public traces. Responses are cached by
query in the working directory. The local model never runs on the endpoint.

```sh
out=$(mktemp -d "$PWD/global.XXXXXXXX")
cp "$base/english.json" "$base/ontology.nt" "$out/"
cp -R "$base/search-db" "$out/search-db"
cat "$base"/neighbors/[0-9][0-9][0-9].nt >"$out/edges.nt"
"$bin" "$out" shared-plans "$E5_QUERY"
for name in frozen shared; do
    trace="$out/shared.jsonl"
    if [ "$name" = frozen ]; then trace="$PLAN_TRACE"; fi
    "$bin" "$out" live-execute "$trace" "$name-live.jsonl"
    "$bin" "$out" grade-live "$d/input/qald-test.json" "$name-live.jsonl" "$name-live"
done

archive="$out/archive"
mkdir "$archive"
cp "$out/english.json" "$archive/"
"$bin" "$archive" archive-patterns "$PLAN_TRACE" "$out/shared.jsonl"
"$bin" "$archive" filter "$d/input"/2016-10-*.bz2
"$bin" "$archive" reduce
"$bin" "$archive" validate
target/release/s3graph build "$archive/data" "$archive/valid.nt"
for name in frozen shared; do
    trace="$out/shared.jsonl"
    if [ "$name" = frozen ]; then trace="$PLAN_TRACE"; fi
    "$bin" "$archive" archive-plans "$trace" "$name.jsonl"
    "$bin" "$archive" grade-live "$d/input/qald-test.json" "$name.jsonl" "$name"
done
```

**New candidates from the public graph.** A separate path starts with
English text only. It tries title spans, resolves redirects and samples up
to 256 incoming and 256 outgoing edges per entity. It interleaves predicates
to select up to 96 anchors per entity. One E5 index covers all questions.
Unlinked questions are retained. The remaining edges are available to
the planner as a second graph. This is bounded retrieval, with no embeddings
for the rest of DBpedia. Use `live-candidates --cached-only` to inspect an
incomplete capture offline. It requires all title responses and records
missing directional probes in `acquisition.json`.

```sh
online="$out/online"
mkdir "$online"
cp "$out/english.json" "$out/ontology.nt" "$online/"
"$bin" "$online" live-candidates
"$bin" "$online" semantic-seed "$E5_PASSAGE"
"$bin" "$online" shared-plans "$E5_QUERY"
"$bin" "$online" grade-live "$d/input/qald-test.json" shared.jsonl local
"$bin" "$online" live-execute shared.jsonl endpoint.jsonl
"$bin" "$online" grade-live "$d/input/qald-test.json" endpoint.jsonl endpoint
```

The recorded title pass found 126 resources for 119 questions. Seven of
252 directional probes failed after retries. Using the remaining responses
produced 27,172 distinct edges, 8,775 anchors and 8,276 distinct vectors.
The local diagnostic on this incomplete cache scored 12.31 F1 with 14
exact sets. The endpoint refused further connections before these new
plans could be executed there. This diagnostic is excluded from the full
endpoint results.

## Complete English archive with query-time embeddings

This separate experiment indexes the 57 selected English DBpedia 2016-10
archives as one named graph, `urn:dbpedia:facts`. The ontology is an
independent pinned input to the ranker. This scope excludes other languages,
other releases and alternate copies of dumps. Input records, successfully
parsed RDF statements and unique answers have different denominators.

1. `full-build` accepts a source directory with a trusted SHA256SUMS manifest.
   It knows nothing about the benchmark questions. It checks each input,
   streams the bzip2 data and parses individual N-Triples lines strictly.
   Every rejected row has a file, physical line number and diagnostic in
   the source checkpoint. The importer never repairs invalid IRIs or trims
   literals. It assigns blank nodes a scope per file and writes bounded
   sections with all three permutations and local dictionaries. Restart
   from the same directory to reuse completed sources with matching hashes.
   Publication hard-links the objects into a staging directory on the same
   filesystem and renames the complete directory to `data`. Do not add the
   checkpoint file lengths to the index size. They reference the same bytes.
2. `full-qa` checks the 150 English questions and scans every authenticated
   dictionary and SPO leaf of this snapshot. It compares the number of rows
   visited with the sum of section counts. This includes duplicates across
   sections. The 150 independent lexical searches share one traversal.
   Each question keeps up to 64 weighted matches plus up to 128 outbound
   statements for mentioned entities, distributed across predicates. Sets
   collapse repeated statements. The scan can keep up to 2 GiB of ephemeral
   per-dictionary Bloom filters for negative probes during planning. Missing
   filters fall back to regular reads. This is an offline batch measurement.
   Scan time cannot be reported as single-question latency.
3. `full-rank` embeds the candidates of each question on demand with the
   local passage and question encoders. It uses the existing ontology
   verbalizer, masked retrieval, int8 passage representation and top ten.
   The process reuses identical passage texts across the batch. No vectors
   are persisted with the RDF snapshot. This is bounded reranking, not
   exhaustive vector search. A candidate missed by the lexical pass cannot
   be an anchor. The planner can still traverse to other facts.
4. The ranker returns candidate positions, dependency positions and scores.
   The reader requires matching question IDs, catalog SHA-256, frontier
   SHA-256 and one model ID. It generates fresh plans, performs RDF probes
   and executes SPARQL on the same full graph. A failed question is recorded
   with its error and zero answers. Report failures alongside the score.
   The offline reader allows up to a million reads, 8 GiB transferred, 32 GiB
   cumulative decoding and 600 seconds per question. These are cumulative
   work budgets. Server defaults are unchanged.
5. Only the final grader opens reference SPARQL and answers. Record the
   coverage file, scan report, ranking trace, answer trace and grade
   together. The earlier filtered replay scores do not apply to this run.

Use absolute paths and a fresh working directory on the index volume.
Here `kb` is the release build of the `public_kb` example. The English
export and ontology must match the original benchmark hashes.

```sh
cargo build --locked --release --example public_kb
kb="$PWD/target/release/examples/public_kb"
mkdir -p "$run"
cp "$questions/english.json" "$run/"
cp "$inputs/dbpedia_2016-10.nt" "$run/ontology.nt"
RAYON_NUM_THREADS=4 "$kb" "$run" full-build "$inputs"
cat "$run/data/coverage.json"
RAYON_NUM_THREADS=3 "$kb" "$run" full-qa --wait-seconds 86400 &
qa=$!
until test -f "$run/frontier.jsonl.gz"; do
  kill -0 "$qa" || exit 1
  sleep 10
done
"$kb" "$run" full-rank "$passage" "$query"
wait "$qa" || exit 1
"$kb" "$run" grade-live "$gold" full.jsonl grade
```

For two machines copy the English export, ontology and completed frontier
to the model directory. Run `full-rank` there, then atomically publish
`seeds.jsonl` back in the reader's directory. The reference answers stay
on the evaluation host. Use a new QA working directory with a symlink to
the published data directory for a fresh run.
