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

Start with the [commute example](README.md#vector-search) for a graph with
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

### Choose which triples to rank

Cosine similarity ranks all asserted triples by default. Each distinct
context text is embedded once. Triples sharing it remain separate results.
Ties break in lexical order of the serialized RDF terms (S, P, O).
The score is the cosine against the stored vector, including any rounding
from INT8 storage.

Use `--candidates labels` or `vec:candidates vec:labels` to select
`rdfs:label` triples. Use `relations` or `vec:relations` to exclude those
triples. This restriction applies before the top K cutoff. Either choice
keeps labels available when building the text. The corresponding Rust
methods are `Snapshot::search_with_candidates` and
`Snapshot::search_vector_with_candidates`.

The default model input is the original question. Use
`--normalization strip-question-mark` or
`vec:normalization vec:stripQuestionMark` to remove trailing question
marks. The other options are `lowercase`, `both` and `none` (default).
Precomputed inputs must contain the exact normalized string.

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
loads all document vectors on first use.

### Quantized projections

FP32 remains the default. Use `projection create ... --encoding int8` to
build directly or convert a current FP32 projection without a model call.

```sh
"$bin" tx "$db" projection quantize urn:trips --id compress-trips
"$bin" tx "$db" projection list
"$bin" tx "$db" --embedder target/embed projection search urn:trips \
  'Where did Pera go?' --top-k 5 --candidates relations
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

To test a change, start from the FP32 example at version 2, before quantization.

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

The optional [B+ root](TRANSACTIONS.md#persistent-catalog-pack) uses bit 5 and page kind 6. The B+ key is the projection IRI. The value starts with the same binding
header as the object, followed by a 16-byte object ID, u64 object size and
32-byte SHA-256. The header consists of ASCII `R226TRP1` for FP32 or
`R226TRQ1` for INT8, three u16-length
strings (source graph, ontology, model), u64 ontology version, u16
dimensions, u32 triple count and u32 vector count.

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
