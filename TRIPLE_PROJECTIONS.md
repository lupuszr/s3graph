# Triple projections

A projection ranks **asserted RDF triples** in one named graph. Each hit
includes the exact subject, predicate, object, graph, model input and supporting
facts. A pinned ontology determines the vocabulary and paths used to construct
the input. Text generation is deterministic and requires no generative model.

```text
source graph at snapshot V  +  ontology at pinned version O
                         ↓
             one context per source triple
                         ↓
             one embedding per distinct text
                         ↓
        vector → source triples → supporting facts
```

[Context renderer](src/tx/projection/context.rs) · [Rust API](src/tx/projection/mod.rs) · [Wire format](src/tx/projection/wire.rs) · [Regression tests](tests/triple_projection.rs)

## Try it

Start with the [commute example](README.md#combine-vector-search-with-graph-patterns) for a graph with
descriptive names such as `ex:traveller` and `schema:worksFor`. The regression
fixture below deliberately uses opaque IRIs such as `urn:R1` to test how
the renderer uses ontology labels and relationships.

Start in the repository root. The preview needs no model. The remaining example
uses the installed Apple Natural Language English sentence embedding revision 1
on macOS. The database also supports precomputed vectors and Rust providers.

```sh
cargo build --locked
bin=target/debug/s3graph
db=$(mktemp -d)
"$bin" tx "$db" update --id seed examples/projection/people.ru
"$bin" tx "$db" projection contexts --graph urn:people \
  --ontology urn:movement --ontology-version 1
swiftc -O examples/projection/model.swift -o target/embed
"$bin" tx "$db" --embedder target/embed projection create urn:trips \
  --graph urn:people --ontology urn:movement --ontology-version 1 \
  --model apple.nl.sentence.en.r1 --id build
"$bin" tx "$db" projection list
"$bin" tx "$db" --embedder target/embed projection search urn:trips \
  'Pera went to work' --top-k 10
"$bin" tx "$db" --embedder target/embed query examples/projection/trips.rq
```

To use the dashboard, start the server on the same directory and paste
[trips.rq](examples/projection/trips.rq) into the query editor.

```sh
"$bin" serve "$db" --embedder target/embed --bind 127.0.0.1:7878
```

The local service accepts a constant projection IRI, a question string and a
positive integer K. Output variables must be distinct. The match IRI identifies
the quad, independent of physical packing. It is a SHA-256 of ASCII
`s3graph-quad-v1` followed by the source graph IRI and the three RDF term
strings, each prefixed by its u64 LE byte length. The score depends on the
model and snapshot.

```sparql
PREFIX vec: <urn:s3graph:vector:>
SELECT ?s ?p ?o ?g ?score ?context WHERE {
  SERVICE vec:search {
    ?match vec:projection <urn:trips> ;
           vec:query "Pera went to work" ;
           vec:topK 10 ;
           vec:subject ?s ; vec:predicate ?p ; vec:object ?o ;
           vec:graph ?g ; vec:score ?score ; vec:context ?context .
  }
}
ORDER BY DESC(?score) ?s ?p ?o
```

All output properties are optional. The handler runs locally in
`spareval`. It caches each question per model for one evaluation. HTTP
`/query?version=2` and the dashboard snapshot selector pin both SERVICE
and ordinary graph patterns to version 2. A SERVICE call cannot configure
an executable. Creation, refresh and removal use the CLI or Rust API.

### Candidate selection

An ordinary projection ranks every asserted triple by default. To select candidates before scoring,
use `projection search ... --candidates auto` or add
`vec:candidates vec:auto` to the match variable in the SERVICE block. The
Rust entry points are `Snapshot::search_with_candidates` and
`Snapshot::search_vector_with_candidates`. Pass the original question as
well as its vector to the latter. This avoids invoking the provider.

| CLI | SPARQL | Eligible anchors |
| --- | --- | --- |
| `all` | `vec:all` | Every triple |
| `relations` | `vec:relations` | Every predicate except `rdfs:label`, including literal objects and types |
| `labels` | `vec:labels` | Only `rdfs:label` |
| `auto` | `vec:auto` | Infer a family from the question |

[Auto selection](src/tx/projection/candidates.rs) recognizes a limited set
of English and Serbian openings. For example, “Where did Pera go?” selects
relations and “Kako se zove kompanija?” selects labels. Unrecognized text,
some ambiguous identity questions and an empty inferred family fall back
to all anchors. Explicit scopes can return zero hits. The heuristic can
exclude a valid answer, particularly for other languages, naming properties
such as `schema:name` or a question phrased in an unexpected way. Use
`all` for unrestricted retrieval. This classification uses no model or
ontology-specific property list.

Eligibility applies to each owner of a vector before top K. The engine skips
the dot product when no owner qualifies. Supporting labels remain in the
context. It still loads and verifies the entire projection on first use.
Two scopes in the same SPARQL evaluation reuse the question embedding and
keep separate ranked results.

### Automatic RDF candidate selection

Use this when the caller has a question but no explicit RDF constraint.
Enable it once on a current projection. Use the same model revision and
passage preprocessing as the original build. The first command previews
the exact new inputs. The second publishes a new snapshot. For the Serbian
example use a multilingual model on both sides.

```sh
"$bin" tx "$db" projection concepts urn:trips
"$bin" tx "$db" --embedder "$passages" projection ground urn:trips --id ground-1
"$bin" tx "$db" --embedder "$questions" query examples/projection/grounded.rq
```

The [dashboard example](examples/projection/grounded.rq) returns RDF terms,
the model input, the final score and the unmodified statement cosine.
The minimal form only requires a projection, question and K.

```sparql
PREFIX vec: <urn:s3graph:vector:>
SELECT ?s ?p ?o ?score WHERE {
  SERVICE vec:search {
    ?hit vec:projection <urn:trips> ;
         vec:query "Pera je otišao na posao" ;
         vec:topK 5 ;
         vec:subject ?s ; vec:predicate ?p ; vec:object ?o ; vec:score ?score .
  }
}
ORDER BY DESC(?score)
```

`Database::ground_projection` reuses every document vector. It adds
vectors for the predicates and named types in use, named domain and range
classes of those predicates and declared property chain heads. Names
come from sorted schema labels or IRI words followed by sorted comments.
`Snapshot::projection_concepts` returns the input map. No question, target
answer or manual query template is needed at build time.

[Retrieval](src/tx/projection/grounding.rs) proceeds as follows.

1. Start with the same question family as `auto`. Match complete tokens
   of RDF labels, SKOS preferred and alternative labels, FOAF and schema.org
   names and IRI tails. Lowercase and split at non-alphanumeric boundaries.
   At each position prefer the longest match up to 16 tokens. Skip names
   shorter than three characters or with no letters. There is no stemming,
   translation of names or statistical entity disambiguation. Decode the
   fragment or final path segment after splitting the IRI. A colon in
   `/resource/Chapterhouse:_Dune` stays inside the title. A slash-free
   URN such as `urn:books:Volume` uses the last colon as a delimiter.
2. A snapshot-local inverted index maps an entity to the anchors where
   it occurs as subject or object of the assertion **or any supporting
   fact**. For a given phrase, a unique asserted name takes priority
   over a generated IRI alias. Intersect only the postings of distinct
   asserted matches, starting with the shortest list. Restrict by any
   explicit existential constraint.
   Empty intersections, ambiguous names, no match or over eight distinct
   mentions restore the full eligible family. The explicit constraint
   always holds. The resulting subset can have fewer than K hits.
   A unique but incorrect asserted name can still exclude the right
   answer. A generated name on its own never restricts the candidate
   set and never triggers a replacement in the masked question.
3. Group selected owners by document ID and score each document once.
   The same query embedding scores the predicate or named type of each
   candidate and relevant chain heads. Compare each distinct concept once.
   For a declared `owl:propertyChainAxiom`, follow the explicit edges in
   order. Give credit only to a real statement with the same subject and
   endpoint, independent of the proof path. For example, a trip must
   actually end at its traveller's employer for that path to count.
   This is a constrained graph pattern, without general OWL inference
   or arbitrary natural-language translation to SPARQL.
4. Let `c` be the statement cosine, `d` the direct concept cosine
   (falling back to `c`) and `h` the strongest verified chain head
   cosine (falling back to `d`). Rank by
   `min(1, c + 0.2 * max(0, d - c, h - d))` before optional ranking
   adjustments. Break final ties by statement order.
   The weight is a retrieval heuristic. Scores are not probabilities.
   `vec:cosine` exposes `c`, while `vec:score` gives the ranking score.
   Only asserted triples are returned. An ordinary outer graph join
   still runs after K.
5. For unique IRI-only matches, borrow the snapshot's sorted posting
   lists. If at least one eligible statement matches, use
   `(score + 0.02 * coverage) / 1.02` after any role adjustment and
   before top K. Coverage is the fraction of distinct weak mentions
   supported by the anchor or its dependencies. This also applies to
   `vec:entities` without ontology scoring. Repeated names do not stack.
   A weak-only query can now score an entire family of statements.

For text queries the CLI default `configured`, Rust `Candidates::Configured`
and omitted SPARQL policy select this behavior on grounded projections.
Use `entities` for linking alone, `ontology` for semantic support alone
or `grounded` for both. The corresponding SPARQL values are
`vec:entities`, `vec:ontology` and `vec:grounded`. The last two require
a grounded snapshot. The original `auto` and `all` remain available.
`Snapshot::search_vector` has no question text and retains exhaustive
cosine search. Use `search_vector_with_candidates` to supply both.

The first linked search builds postings in memory. The first ontology
search checks path closures in the pinned source. Neither operation
writes to the catalog. A source change rebuilds the mapping against
the selected snapshot. Previously unseen concept IRIs get no ontology
bonus until the next projection refresh. Refresh preserves grounding,
including across a clear, and reuses compatible concept vectors. A
different ontology pin or model requires building new concept rows.
The additional fields in `reader.metrics().vector` report linked entities,
broad fallbacks, concept comparisons and verified paths. `weak_entities`
counts distinct IRI hints and `boosted` counts affected anchors before K.
The linker works on stored RDF terms without rebuilding projections.
Rebuild projections to regenerate passage text for unlabeled titles
affected by the IRI parsing change.

[Measured quality and cost](examples/projection/dbpedia/README.md#automatic-rdf-candidate-selection)
· [Entity linking comparison](examples/projection/dbpedia/README.md#entity-linking)

### Separate the question from the predicate

Use [masked.rq](examples/projection/masked.rq) on an already grounded
projection to try the experimental two-input search in the dashboard or
over HTTP. There is no migration or new vector index.

```sh
"$bin" tx "$db" projection mask urn:trips 'Pera went to work'
"$bin" tx "$db" --embedder "$questions" projection search urn:trips \
  'Pera went to work' --candidates masked --top-k 5
```

The first command prints `"person went to work"`. It returns JSON `null`
when the second input would be skipped. The original question still
selects entities and scores fact contexts. The second input scores
ontology concepts, including class labels and verified path heads.
A query provider gets both strings in a single batch. Within one SPARQL
evaluation, repeated strings for the same model reuse their vectors.

| CLI | SPARQL | Question for ontology | Role preference |
| --- | --- | --- | --- |
| `grounded` | `vec:grounded` | Original | Off |
| `mask-only` | `vec:maskOnly` | Masked when available | Off |
| `matching` | `vec:matching` | Original | On |
| `masked` | `vec:masked` | Masked when available | On |

In Rust, pass `Candidates::Masked` to `Snapshot::search_with_candidates`.
For precomputed search, call `Snapshot::masked_question` on the same
snapshot and pass `QuestionVectors { original, masked }` to
`Snapshot::search_vectors_with_candidates`. The auxiliary input is an
optional pair of exact mask text and vector. The reader checks the
model ID, expected mask text, length, finiteness and nonzero norm.
The provider is responsible for the correspondence of text and vector.
An inner SPARQL scope may eliminate candidates and skip the second input.

[Masking and scoring](src/tx/projection/grounding/intent.rs) use the
existing linker's token normalization. Every occurrence of a linked name
becomes a lowercase class label. A unique asserted class takes precedence.
If absent, consider the domains of outgoing properties and ranges of
incoming properties. A missing or ambiguous class uses `entity`. Pick the
first nonempty normalized schema label in stored order up to 80 UTF-8
bytes. This can mix languages. Bare names, ambiguous or disconnected
links, label-only searches and searches with fewer than two remaining
candidates use the existing grounded ranker.

With role matching, name and type cues in English or Serbian outside
the linked spans favor those RDF roles. Other questions favor relations.
When competing roles exist and the requested role is present, give its
anchors a bonus of 0.04 plus 0.02 times the fraction of linked terms in
the anchor or its verified chain witnesses. Add 0.01 for an object that
is the last distinct mention in a multi-entity query. Subtract a quarter
of the gap to the best concept similarity within that role, capped at
0.04, where a verified path head can supply the stronger similarity.
Missing concept scores incur no penalty. Divide all scores in this
competition by 1.07 to avoid clipping ties. Other cases retain the
grounded formula with the chosen ontology input. This heuristic can
misread passive voice, identity questions, or a name used in a literal.
It changes ranking within the existing eligible set. Raw statement
cosines, RDF constraints and asserted triples retain their meanings.

The link index keeps one machine word per entity to find its first
endpoint. Verified paths retain shared arrays of u32 proof fact IDs.
These are in-memory, snapshot-local structures. No persistent bytes or
additional object reads are required. `masked_questions` counts searches
that used an auxiliary vector, including reused vectors.
`predicate_matches` counts rows receiving the role adjustment.
See [measurements and limitations](examples/projection/dbpedia/README.md#entity-masking-and-predicate-matching).

### Normalize the question before embedding

Try the [people query](examples/projection/normalized.rq) or the
[DBpedia query](examples/projection/dbpedia/normalized.rq) on the corresponding
grounded projection with a query provider. Add `vec:normalization` to the
match variable inside `SERVICE vec:search`. This works with any candidate
mode and does not require reindexing.

| SPARQL | CLI | Text sent for “Gde radi Pera?” |
| --- | --- | --- |
| `vec:none` (default) | `none` | Gde radi Pera? |
| `vec:stripQuestionMark` | `strip-question-mark` | Gde radi Pera |
| `vec:lowercase` | `lowercase` | gde radi pera? |
| `vec:both` | `both` | gde radi pera |

```sh
"$bin" tx "$db" --embedder "$questions" projection search urn:trips \
  'Gde radi Pera?' --candidates masked --normalization strip-question-mark
```

Stripping removes a final run of `?`, `？` or `؟` and adjacent trailing
whitespace. Lowercasing uses Unicode lowercase. Empty input after the
transformation is an error. The original text still drives the RDF lookup,
role cues and optional masked input. When there is no mask the prepared
vector also supplies the ontology score. The statement cosine uses the
prepared vector. The service reuses identical model inputs within a query
and keeps results separate by original text and policy.

Use `Snapshot::search_with_normalization` in Rust. With precomputed vectors,
embed `QueryNormalization::prepare(text)?` for `QuestionVectors::original`.
Keep the original text in `masked_question` and `search_vectors_with_candidates`.
The [E5 comparison](examples/projection/dbpedia/README.md#question-normalization)
shows both gains and regressions.

### Generate an answer plan

`SERVICE vec:answer` is an opt-in English question answering layer. It reuses
the ten highest ranked vector anchors and the RDF snapshot of the calling
query. It requires no new embeddings at build time, additional persisted
index or change to `vec:search`. Ordinary SPARQL keeps its existing planner.

```sparql
PREFIX vec: <urn:s3graph:vector:>
SELECT ?answer ?rank ?score ?plan WHERE {
  SERVICE vec:answer {
    ?answer vec:projection <urn:rank:english> ;
            vec:query "Which artists were born on the same date as Rachel Stevens?" ;
            vec:followGraph <urn:dbpedia:neighbors> ;
            vec:strategy vec:auto ;
            vec:plans 1 ;
            vec:plan ?plan ; vec:rank ?rank ; vec:score ?score .
  }
}
ORDER BY ?rank ?answer
```

The IRIs above refer to the [QALD example](examples/public_kb/SEARCH.md#executable-answer-plans).
Use the name of your own projection and omit `vec:followGraph` to use the
same named graph for all edges. The CLI and dashboard accept the same query.
Each row contains one RDF result of a selected plan. Copy the string value
of `?plan` to run the generated SELECT or ASK on the same snapshot.
The score ranks plans within a question and has no probability interpretation.

- `vec:strategy vec:direct` tries the two directions of a matched relation.
  The default `vec:auto` also considers nearby predicates, a second edge
  with distinct lexical evidence, shared values and asserted RDF classes.
  A second graph supplies ordinary RDF triples without embedding them.
- Ranking combines vector evidence, entity mentions, English relation
  synonyms, IRI words, labels and hints about the requested result type.
  The service strips a trailing question mark and uses masked retrieval on
  grounded projections. It can use the original and masked question vectors
  once each. Candidate queries reuse these results.
- The generated syntax is local, read-only SPARQL. It inserts serialized RDF
  terms and uses fixed variables. Raw question text never becomes query code.
  Supported shapes include DISTINCT values, COUNT DISTINCT over resources,
  direct literal properties and ground ASK when both terms and the relation
  have evidence. If no plan qualifies, the service returns zero rows. A false ASK produces a
  boolean value. Counts and negative answers apply only to the selected data.
- The service retains up to 16 distinct candidates of at most 32 KiB each.
  It probes at most 256 edges per direction and expansion, and up to 24
  asserted types per sampled resource for at most 96 resources. These bounds
  can miss answers. It skips empty plans and plans returning more than 512
  distinct values rather than returning a partial set. These limits apply
  to candidate selection only. A COUNT may scan many more input rows.
- `vec:plans` selects 1 to 5 successful plans. Request `vec:rank` for more
  than one, starting at one. Results from different plans can overlap.
  Rust callers can use `Snapshot::answer_plans(name, text, graph, strategy, count)`
  with `s3graph::planner::AnswerStrategy`. Each `AnswerPlan` contains
  `sparql`, `score` and `answers`. The vector metrics expose retained and
  executed plans, rejected oversized results, RDF probes and inspected rows.

An executable query can still express the wrong interpretation. The planner
does not cover arbitrary SPARQL, guarantee a complete neighborhood, or infer
the original intent from successful execution alone.

### Follow a vector match through the graph

`vec:follow vec:auto` enables one additional RDF edge after vector ranking.
Omit the parameter for the original ranking. The projection supplies the
starting triples. The planner probes their endpoints using the exact RDF
terms in the same snapshot. A neighbor needs no embedding. By default
the probes use the projection graph. An explicit `vec:followGraph <IRI>`
can instead name a separate graph of related facts in the same database.

```sparql
PREFIX vec: <urn:s3graph:vector:>
SELECT ?answer ?p ?value ?via ?score WHERE {
  SERVICE vec:search {
    ?hit vec:projection <urn:rank:english> ;
         vec:query "Which artists were born on the same date as Rachel Stevens?" ;
         vec:normalization vec:stripQuestionMark ;
         vec:candidates vec:masked ;
         vec:follow vec:auto ;
         vec:followGraph <urn:dbpedia:neighbors> ;
         vec:next ?answer ; vec:via ?via ;
         vec:graph ?g ; vec:subject ?s ; vec:predicate ?p ; vec:object ?value ;
         vec:topK 10 ; vec:score ?score .
  }
  GRAPH ?g { ?s ?p ?value }
  FILTER(BOUND(?answer))
} ORDER BY DESC(?score) ?answer
```

The example uses the [QALD experiment](examples/public_kb/SEARCH.md).
Replace the projection and graph IRIs with those present in your database.
For a single graph, omit the `vec:followGraph` line.

- The match IRI, SPO terms and graph describe a real returned quad.
  On a traversal, `vec:via` is the original quad IRI and `vec:next` binds
  the far endpoint of the new edge. Both are unbound for unchanged hits.
  `vec:context` and `vec:cosine` always describe the seed. The score is
  a ranking signal and can exceed one. It is not a probability.
- For “same X as” and selected Serbian word forms the planner picks one
  anchor, then seeks other subjects with its exact predicate and object.
  Type evidence uses asserted classes in the traversal graph. When
  class names match question words, matching peers take precedence and
  the others are discarded. Automatic lookup falls back to direct hits
  if no peers are found. Explicit `vec:follow vec:sameValue` forces the
  shared-value lookup and returns no rows on a miss.
- Other questions use incoming and outgoing probes. Predicate local names
  must overlap question terms. The planner protects the direct first hit
  unless a named anchor leads to a predicate matching the opening content
  words. These are lexical heuristics. A valid path alone cannot establish
  that it expresses the relation requested in natural language.
- The planner starts from at most ten of the top K hits. Each edge probe
  visits up to 256 rows. Up to 96 resources get type checks of at most
  24 rows each. Ordinary expansion keeps at most ten neighbors and at most
  half of K rounded up. A shared-value lookup can return up to 256 peers.
  High-degree nodes can therefore lose matches. The original query limit
  still applies. A scoped service `FILTER EXISTS` cannot be combined with
  traversal. A regular graph join outside the service remains supported.
- Inspect `reader.metrics().vector` for `follow_probes`, `follow_rows`,
  `follow_hits` and RDF reads and bytes. Probes are logical lookups.

### Rank within an RDF set

Put a single `FILTER EXISTS` inside `SERVICE vec:search` to choose eligible
statements **before** applying K. Keep graph checks outside the service to
filter, join or enrich the selected hits **after** K. The two operations
can return different results. Moving an outer condition into the service
requires an explicit choice by the caller.

For example, find the highest-scoring trip whose object is the traveller's
employer. Verify the destination in the same named graph. Run
[scoped.rq](examples/projection/scoped.rq) against the initial example
snapshot through the CLI, HTTP or the dashboard.

```sparql
PREFIX vec: <urn:s3graph:vector:>
SELECT ?trip ?company ?score WHERE {
  SERVICE vec:search {
    ?hit vec:projection <urn:trips> ;
         vec:query "Pera went to work" ;
         vec:topK 1 ;
         vec:subject ?trip ; vec:predicate ?predicate ;
         vec:object ?company ; vec:graph ?g ; vec:score ?score .
    FILTER EXISTS {
      GRAPH ?g {
        ?trip <urn:R2> ?person .
        ?person <urn:R1> ?company .
      }
    }
  }
  GRAPH ?g { ?trip <urn:R3> ?company }
  FILTER(?predicate = <urn:R3>)
}
```

This is a local service convention using the existing SPARQL grammar.
The [vector planner](src/planner/vector.rs) evaluates the existential
pattern once against the projection's named graph at the same snapshot.
It projects the shared subject, predicate and object variables as one
tuple. Repeated witnesses count once. It keeps the original RDF term
identities, including language, datatype and blank nodes. Extra variables
in the existential pattern are local. The resulting membership set and
the candidate family both apply to each owner of a document. Only a
document with a qualifying owner needs a cosine calculation. An empty
set skips both the question embedding and loading the vector index.
The model does not infer the RDF condition from free text.

Use mandatory triple patterns inside `GRAPH`, joins and local comparisons
on bound variables. Use the fixed source graph IRI or the variable exported
by `vec:graph`. A different fixed graph
has no matches. Share at least one S, P or O variable. Optional branches,
nested services, property paths, functions, and dependencies on the score,
context or match ID are unsupported inside the existential constraint.
They remain available where supported in the outer query. The service
uses its own source graph even if the caller supplies a dataset clause.

The default planner also recognizes a mandatory local service joined
to one graph BGP with a fixed or service-bound graph and a service-bound
subject or object in every triple pattern. At K up to the reader's batch
size (currently 16), a lateral join probes the RDF indexes with the hit
bindings. It retains the outer join's duplicate rows. Larger K, explicit
datasets, silent calls and unsupported shapes keep normal evaluation.
There is no result cap of 16. This shortcut requires the lateral feature.

The Rust controls are `Reader::set_vector_planning(VectorPlanning {
prefilter, probe })` and `Planner::Stock` for a reference execution that
scores all family candidates before applying the same membership test
and K. Read `reader.metrics().vector` for cosine evaluations, eligible
owners, witness rows, distinct keys and planned probes. For a mandatory
service, the scope reuses the query reader and its caches. Its reported
scope reads are then a subset of the main reader's reads. Other calls can
use a separate pinned graph reader. Use `Database::take_io` for physical
storage totals. The set of distinct keys uses the configured workspace
budget and returns an error on exhaustion. The current projection still
loads all document vectors on first use. Entity postings can skip unrelated owners on later searches.

See the [paired SPARQL measurements](examples/projection/dbpedia/README.md#vector-query-planning).

### Quantized projections

FP32 remains the default. Use `projection create ... --encoding int8` to
build directly or convert a current FP32 projection without a model call.

```sh
"$bin" tx "$db" projection quantize urn:trips --id compress-trips
"$bin" tx "$db" projection list
"$bin" tx "$db" --embedder target/embed projection search urn:trips \
  'Where did Pera go?' --top-k 5 --candidates auto
```

The corresponding methods are `Database::put_projection_with_encoding`
with `VectorEncoding::Int8` and `Database::quantize_projection`. Conversion
preserves the stored texts, ontology pin, owners and evidence. It verifies
the source fingerprint and publishes a new version through the usual
transaction. If the graph has changed, refresh with `create --encoding int8`
instead. Refresh passes unchanged FP32 rows through the quantizer, reuses
unchanged INT8 rows and embeds only new texts. Specify the encoding on
each create or refresh. Rebuilding FP32 from an INT8 index requires the
original embedding provider. A retained FP32 snapshot remains readable
and continues to occupy space until GC can reclaim it.

The [paired DBpedia experiment](examples/projection/dbpedia/README.md#candidate-selection-and-int8)
measures both options independently and together.

### Generated text and interpretation

In [the fixture](examples/projection/people.ru), Pera travels to two
companies. Mira also visits Pera's employer. The asserted destination
`<urn:e1> <urn:R3> <urn:f0>` generates the following model input with
no hand-written template.

```text
Pera went to Acme. Pera's employer is Acme.
```

The first sentence uses the class comment "A person went to a destination."
The schema identifies the person through the traveller property's range
and the destination through its predicate label. The second sentence uses
the explicit edges selected by the OWL chain from traveller to employer.
The renderer never inserts this text into RDF. Visiting an employer does
not establish the purpose of a trip. The example SPARQL query explicitly
checks that the destination equals the traveller's employer.

To test a change, continue with the database created above.

```sh
"$bin" tx "$db" update --id change examples/projection/change-employer.ru
"$bin" tx "$db" --embedder target/embed projection create urn:trips \
  --graph urn:people --ontology urn:movement --ontology-version 1 \
  --model apple.nl.sentence.en.r1 --id refresh
"$bin" tx "$db" --embedder target/embed query examples/projection/trips.rq
"$bin" tx "$db" --embedder target/embed query examples/projection/trips.rq --version 2
```

Refresh recomputed 7 vectors and reused 12. After the change, the English
query still ranked the Acme destination first. The Red Oak destination
ranked third. With K = 10 the RDF condition selected only Red Oak (`urn:e0`).
The historical query still returned Acme (`urn:e1`). K = 1 would have missed
the updated answer.

## Context rules

The [renderer](src/tx/projection/context.rs) and
[verbalizer](src/tx/projection/verbalize.rs) use deterministic English
heuristics. They need no generative model. The text is a retrieval aid.
Use the original terms and facts to verify a match.

1. Read the visible RDF set at the selected snapshot, respecting deletions
   and duplicate suppression. Sort by the RDF serialization of S, P and O.
   Every asserted triple, including a type or label, has one anchor.
2. Use sorted, distinct labels from the ontology and source. For unnamed
   entities use labeled explicit classes if present. Otherwise split the
   decoded final IRI component on punctuation and case boundaries, preserving
   acronyms. For example, `hasEmploymentRelationship` becomes
   "has employment relationship". A numerical local part keeps its IRI.
   An opaque identifier alone cannot explain a predicate. Literal text
   uses its lexical form. RDF results retain IRIs, blank nodes, datatypes
   and language tags even where the model text is identical.
3. Prefer an explicit predicate template. Otherwise an unnamed event can
   use a short English class description from the pinned ontology. A single
   comment must follow the form "An artist painted a picture." with two
   articles, a single-word actor class, a short connecting phrase and a
   property label. Both properties need the same declared domain. Exactly
   one role must have a range labeled "Artist" and one must be labeled
   "Picture". The source must have one explicit type, one value for the
   actor role and labeled endpoints. The rule skips ambiguous matches,
   multi-sentence comments, explicit negation and common modals.
   This is a constrained string heuristic, not a natural language parser.
4. Other properties use their label or IRI words as a verbal phrase
   ("Dana works for ACME") or as a noun ("Dana's employer is ACME").
   Keep standalone labels, types and self-contained named relations focused.
   Unnamed subjects can also include other outgoing properties described
   by the ontology. Opaque relationships retain extra descriptions and
   types from explicit types, domain, range and named superclasses.
5. Walk named predicates in `owl:propertyChainAxiom` lists from the subject.
   Only complete paths add evidence. Prefer the explicit path sentences for
   named participants. Opaque paths can include the derived relation. Reject
   cyclic or ambiguous lists and unsupported steps. No recursive entailment.
6. Put the anchor first, followed by sorted, distinct same-subject facts,
   path facts and any remaining descriptions. Use single spaces between
   sentences. Skip redundant descriptions for complete templates and named
   paths. Store the supporting source facts separately from the pinned
   schema. Identical text shares a vector. Ranking expands its
   posting list to distinct anchors before K is applied. Ties use source
   statement order. Ordinary RDF filters run after top K.

### Optional templates

The [example annotations](examples/projection/templates.ru) are ordinary
RDF in the ontology graph. They override individual predicates.

```sparql
PREFIX vec: <urn:s3graph:vector:>
INSERT DATA {
  GRAPH <urn:movement> {
    <urn:R1> vec:template "{subject} works for {object}." .
    <urn:R3> vec:template "{<urn:R2>} went to {object}." .
  }
}
```

`{subject}` and `{object}` refer to the current edge. `{<IRI>}` reads the
single value of another outgoing property of the same subject. A missing
or multivalued slot falls back to generic wording. Values are inserted
once as text. Only the pinned ontology can supply a template. One
untagged string per predicate is allowed. It must include the object
and either the subject or a property slot. Invalid placeholders, braces,
control characters or duplicate templates abort the build.

Immediately after the initial build at version 2, apply the annotations
and pin the resulting ontology version. Use the version returned by
`update` if you have made other changes.

```sh
"$bin" tx "$db" update --id wording examples/projection/templates.ru
"$bin" tx "$db" --embedder target/embed projection create urn:trips \
  --graph urn:people --ontology urn:movement --ontology-version 3 \
  --model apple.nl.sentence.en.r1 --id rebuild
```

The destination now reads "Pera went to Acme. Pera works for Acme."
The previous version still has the automatically generated text.

## Ranking experiment

Run from the repository root after compiling the local provider above.

```sh
cargo run --locked --example verbalization -- target/embed > ranking.json
```

The [Rust runner](examples/verbalization.rs) embeds the previous
[frozen inputs](examples/projection/benchmark/baseline-old.json) and the
new inputs with the same provider. It checks every candidate's S, P and O
before scoring. It compares all new ranks, ties and scores to a persisted
index queried with `search_vector`. The previous executable independently
reproduced all 30 baseline ranks and scores. [Raw results](evidence/verbalization.json)
include questions, target row indices, top row indices, scores, contexts
and sizes. Indices are zero-based in the documents array. Ranks start at 1.

We used Apple Natural Language English sentence embedding revision 1
(512 dimensions) on local disk. The [24 questions](examples/projection/benchmark/queries.tsv)
are 12 English and 12 Serbian phrasings with one designated triple each
among 19 candidates. Counts are questions whose target ranked within K
before RDF filtering. MRR averages the reciprocal of the target rank.

| Input | Top 1 | Top 3 | Top 10 | MRR | Text bytes | Index bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Previous | 5 | 9 | 23 | 0.371 | 2,887 | 44,274 |
| Automatic | 13 | 20 | 22 | 0.681 | 935 | 42,162 |
| Automatic with two templates | 12 | 20 | 23 | 0.663 | 855 | 42,196 |

"Pera went to work" moved from seventh to first automatically. "Pera je
otišao na posao" moved from eighth to third. Both ranked first with the
two templates. The automatic variant improved 17 ranks, tied 3 and lost 4.
"Who employs Mira?" fell from seventh to eleventh. Its Serbian counterpart
fell from seventh to seventeenth. A smaller text does not necessarily
produce better retrieval. All three indexes stored 19 vectors.

A [separate fixture](examples/projection/benchmark/iri.ru) has 12 triples,
readable predicate IRIs without predicate labels and six English questions.
The previous renderer scored 0/6 at rank 1 and 0.140 MRR. The automatic
renderer scored 6/6 and 1.000 MRR. This measures the combined renderer,
including shorter contexts. It does not isolate IRI splitting alone.

These are small development fixtures used while designing the renderer.
The model is English, the questions include paraphrases and some English
questions closely match generated sentences. These observations do not
estimate performance on unseen ontologies, multilingual corpora or
large indexes. The experiment measures ranking and storage, not latency.

For a larger test with unseen RDF data, see the
[DBpedia benchmark](examples/projection/dbpedia/README.md).
Across 100 English and Serbian questions and 1,341 candidates,
the automatic renderer retrieved the target in the first ten 26 times.
Filtering the ontology to untagged and English literals raised this to 46.
Adding ten explicit templates to the filtered ontology raised it to 57.

## Rust and local models

```rust
use s3graph::tx::{Database, projection::{LocalModel, ProjectionSpec}};

let db = Database::local(dir)?.with_embedder(LocalModel::open(executable)?)?;
let report = db.put_projection("build", ProjectionSpec {
    name: "urn:trips", graph: "urn:people",
    ontology: "urn:movement", ontology_version: 1,
    model: "apple.nl.sentence.en.r1",
})?;
let s = db.snapshot(Some(report.commit.version))?;
let hits = s.search("urn:trips", "Pera went to work", 10)?;
for hit in hits {
    let affected = s.dependents("urn:trips", &hit.context.statement)?;
    println!("{} influences {} other statements", hit.iri, affected.len());
}
```

`Snapshot::triple_contexts` previews text and evidence using an explicit
ontology snapshot. `Snapshot::search_vector` accepts a model ID and a
question vector. For precomputed inputs pass `--vectors file.json`.
The JSON shape is `{"model":"local-v1","dimensions":2,"vectors":{"text":[1,0]}}`.
Supply exact input strings from the preview and all questions to be embedded.
A trusted executable receives a JSON array on stdin and returns that same
object shape on stdout. An empty array requests model metadata. Use a new
model ID for changed weights or preprocessing. Dimensions, batch counts,
finite coordinates and nonzero norms are validated. Provider calls can block
past a query deadline. The example runs a new local process per batch.

## Visibility and recovery

A definition lives under the optional projection root of the B+ catalog.
The writer verifies the immutable object before publishing HEAD. A concurrent
change returns a conflict. A repeated operation ID with identical intent
replays its receipt. Each projection pins one ontology version. Rebuild with
a new operation ID to change the pin or persist new source data. The embedded
schema survives pruning of the original ontology snapshot.

An existing projection retains its stored inputs until the source changes or you rebuild. Rebuild with a new operation ID to adopt the current renderer. Re-import exact input vectors if you rely on precomputed text.

The source fingerprint covers graph IRI, section dictionary and SPO digests,
triple counts and masks. If it changes, a search reconstructs the mapping
from the selected snapshot, reusing unchanged text vectors. This work is
transient until refresh. Missing texts require a configured provider.
An absent or cleared source yields no hits. Ordinary SPARQL queries skip the
projection object. Restore verifies the referenced object and GC protects
retained versions. Remove a definition with
`projection drop urn:trips --id remove`.

The first implementation materializes the selected graph, contexts and
vectors in memory. A snapshot caches each index it searches. Refresh scans
the graph and rewrites the object. Reverse dependency lookup scans the
dependency lists. A large number of outgoing facts on one subject can
produce quadratic context volume. No bounded-memory guarantee is implied.

## Binary layout

All integers and f32 coordinates are little-endian. Lengths count UTF-8
bytes. IDs are zero-based and local to this immutable object. No alignment
padding, fixed text slots or unused final page capacity are written.

The B+ key is the projection IRI. The value starts with the same binding
header as the object, followed by a 16-byte object ID, u64 object size and
32-byte SHA-256. The header consists of ASCII `R226TRP1` for FP32 or
`R226TRQ1` for INT8, three u16-length
strings (source graph, ontology, model), u64 ontology version, u16
dimensions, u32 triple count and u32 vector count.

Grounded variants use `R226TGP1` (FP32) or `R226TGQ1` (INT8) and append
a u32 concept count to both binding headers. A grounded projection may
have no concepts after a clear. After the last document page comes a
separate sequence of up to 64 concepts per page, sorted by IRI. Each row
contains one u32 term ID in the same RDF dictionary and the vector in the
projection encoding. SHA-256 follows each populated page and covers both
IDs and vectors. No padding or per-triple fields are added. For the
DBpedia INT8 example the extra object bytes are
`4 + 128 × (4 + 768) + 2 × 32 = 98,884`. The B+ value grows by four bytes.

These inclusive offsets were read from the initial 42,162-byte example
object. Generated blank-node identifiers in the ontology list can vary.

| Bytes | Length | Contents |
| --- | ---: | --- |
| 0–76 | 77 | Binding header |
| 77–108 | 32 | Source fingerprint |
| 109–1194 | 1,086 | u32 count, 41 RDF terms in lexical order, each u32 length plus bytes |
| 1195–1498 | 304 | u32 count, 25 schema SPO rows with three u32 term IDs per row |
| 1499–1726 | 228 | 19 source SPO rows in the same encoding |
| 1727–2054 | 328 | One u32 count per source row, then u32 dependency IDs, 63 total |
| 2055–3217 | 1,163 | Each document has u32 text length, text, u32 count and u32 owner IDs |
| 3218–42129 | 38,912 | 19 row-major f32 vectors of dimension 512 |
| 42130–42161 | 32 | SHA-256 of that vector page |

A page contains up to 64 vectors followed immediately by its digest. The
whole-object digest also covers text and references. Reads group up to
2 MiB per range. Vector rows borrow shared byte buffers except at range
boundaries. Strings and IDs are decoded. No native struct layout is stored.

In `R226TRQ1`, the sole layout change after the magic is that each coordinate
occupies one signed two's-complement byte in row-major order. For a finite
nonzero FP32 row x, compute `m = 127 / max(abs(x))` in f64, then round
`x[i] * m` to the nearest integer with ties away from zero. Every row must
have maximum absolute coordinate 127. This also rejects the value −128.
No scale is stored because a positive row multiplier cancels in cosine.
Rounding is lossy and can change the ordering of close hits. Magnitudes
cannot be reconstructed. The query stays FP32. The scan reads signed bytes
directly, accumulating the dot product and norms in f64 without expanding
the row into a temporary float array. This encoding adds no per-triple
fields or padding. The 19 × 512 example above would use 9,728 coordinate
bytes and a 32-byte page digest, ending at byte 12,977 inclusive.
