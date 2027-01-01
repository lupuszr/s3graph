# A household lookup in a DBpedia snapshot

**Question** — Where does Csordas Lena live?

The original English DBpedia 2016-10 archives are the ones cached for the
QALD experiments. We selected four complete files by name before indexing.
This is a scale and ambiguity diagnostic, not an official QALD score.
The database is local. No external endpoint serves these queries.

| Source | Parsed records including rejects | Rejected |
| --- | ---: | ---: |
| Article categories | 23,990,512 | 0 |
| English labels | 12,845,252 | 6,417 |
| Mapping-based objects | 18,746,174 | 2 |
| Wikipedia links | 51,380,960 | 25,668 |
| Source records | 106,962,898 | 32,087 |

The reader indexed 106,930,810 rows after within-section deduplication.
Another 25 rows repeat across section boundaries. The result has **106,930,785
distinct DBpedia triples**. We appended **79,435** unique synthetic statements
whose subjects use a separate IRI namespace. These live in the same
`urn:dbpedia:facts` graph, with RDF links to the real country entities.
[The two-pass count](count.json) found **107,010,220 distinct triples** in
the combined graph. The first pass uses a Bloom filter to identify possible
repeats. The second compares the complete RDF terms for all matching
fingerprints. Fingerprint collisions alone never remove a row.

The DBpedia build took 279.71 s with two Rayon workers and a maximum RSS
of 552,222,720 bytes. The combined snapshot has 109 sections, 1,460,070,228
bytes of RDF objects and a separate catalog. The four variants share all
108 immutable DBpedia sections using hard links. The last section contains
the added people. All queries target the same logical graph without a
section filter. Only the new section contains the synthetic parents'
`foaf:familyName` statements. This selective predicate makes identity
resolution easier than it would be if names were spread across the store.

[Checksums](SHA256SUMS) · [Base inventory](base-coverage.json) ·
[Combined inventory](coverage.json) · [SPARQL controls](controls.json) ·
[Reference query](control.rq)

## Evidence

The original dataset had one subject with `rdfs:label "Lena"@en`. After
the import the same query returned **10,001 distinct subjects**, including
`dbr:Lena`. Another lookup found **1,001 subjects** with
`foaf:familyName "Csordas"`. The intersection through `dbo:parent` identifies
one candidate. No query was given an ID of a specific person.

```turtle
@prefix p: <urn:fixture:person:> .
@prefix h: <urn:fixture:household:> .
@prefix ex: <https://example.org/> .
@prefix dbo: <http://dbpedia.org/ontology/> .
@prefix dbr: <http://dbpedia.org/resource/> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

p:01774 rdfs:label "Lena"@en .
p:01774 dbo:parent p:11774 .
p:11774 foaf:familyName "Csordas" .
p:01774 ex:livesWith h:01774 .
h:01774 dbo:residence dbr:Switzerland .
```

The first three facts give a **possible** identity. A parent's surname is
not proof of the child's surname. The final two connect that person to
the household's country. We explicitly included the household link. There
is no direct residence statement for this child. The same child has a
birthplace in Austria and a parent who works in Germany.

A separate hand-written SPARQL reference query returned Switzerland
and joined the real DBpedia entry to its capital, Bern. Swapping only
the parents' surnames changed the candidate to the AI researcher,
with Serbia and Belgrade. Assigning both parents that surname produced
both rows. Removing both matches produced no rows. The SPARQL control
alone cannot measure which predicates the model chooses.

## Model inputs and outputs for the two-hop case

The identity step uses a benchmark-specific rule. It takes the two
capitalized tokens after the first word of an English question, tries
both surname orders and checks the parent relationship in SPARQL.
It abstains unless exactly one distinct person matches. It gives the
retriever the resulting person IRI. It does not supply a residence,
country, household or target predicate. The final prompt explicitly
assumes this candidate is the intended person.

Two simpler controls asked Qwen3-4B to choose a predicate path based on
names alone. On this question it chose birth place (Austria) or birth
place followed by time zone (Central European Time). Both were wrong.
The [inputs](prompts.json) and [outputs](paths.jsonl) include nine
additional scenarios for each prompt. They include questions about another
Lena who researches AI.

The pilot QR-GAT checkpoint and hybrid path ranking scored all 18,695
triples reached in two hops in either direction. The [retriever](qr.json)
read [39,090,237 bytes in 3,318 local reads](qr-metrics.json). The two
[identity queries](lookup-and-path.json) read 4,202,546 additional bytes.
The run took 274.77 seconds including encoding 17,921 distinct strings
on the same GPU as another job. That measurement excludes identity
resolution and answer generation. Only the neighborhood was embedded.

| Input to local Qwen3-4B Q4_K_M | Answer | Evidence cited | One run including startup |
| --- | --- | --- | ---: |
| [All 200 retrieved triples](qr-all.json) | Switzerland | 10 | 24.29 s |
| [10 reachable by following outgoing edges](qr-forward.json) | Switzerland | 10 | 4.63 s |

The child-to-household edge was third, and the household's country
was tenth. Both answers are correct under the identity assumption. Both
citations miss the child-to-household edge. 191 of 200 triples describe
birth places. Many other people share the child's birth country.
Forward reachability was computed on the selected edges without a list of
allowed predicates. This filter can lose answers requiring inverse edges.

[Two single-edge controls](two-hop-controls.json) changed only the
household's residence. With the reachable facts Qwen followed the change
to Norway, but guessed Austria when the residence was removed.

## Three hops through the father

The [second snapshot](indirect/coverage.json) contains
[107,010,220 distinct triples](indirect/count.json) again. For each synthetic
Lena, the cohabitation edge now points to her parent. We independently shuffled
the IDs of the parents and families, so the ID suffix cannot reveal the
join. The target case includes these facts, among others.

| Subject | Predicate | Object |
| --- | --- | --- |
| person:01774 | rdfs:label | "Lena"@en |
| person:01774 | dbo:parent | person:18243 |
| person:18243 | rdfs:label | "Robi"@en |
| person:18243 | foaf:familyName | "Csordas" |
| person:01774 | ex:livesWith | person:18243 |
| person:18243 | ex:hasFamily | home:45694 |
| home:45694 | dbo:residence | dbr:Switzerland |
| person:01774 | dbo:birthPlace | dbr:Austria |
| person:18243 | ex:worksIn | dbr:Germany |

The child has no direct link to the family node. Neither the child nor
the father has an explicit residence. We interpret the family's residence
as the home of its cohabiting members for this example. This is an
assumption about the fixture, not an RDF entailment. A general graph may
have family members living separately.

The [reference query](indirect.rq) checks the entire chain. It runs
separately from the model. The [identity queries and controls](indirect/reference.json)
show which person was supplied to the retriever. Neither the hand-written
reference query nor its rows enter the model.

The [original three-hop traversal](indirect/unbounded.log) exhausted the
128 MiB query I/O budget after 13,138 local reads. New optional behavior
in the snapshot example, `--fanout-limit 64`, retains the edges incident
on a node for scoring. When a node has more than 64 incident rows, those
rows do not seed the next hop. This applies in both directions and counts
a self-loop twice for degree. A quieter path can still schedule the same
neighbor. A hub can thus conceal a necessary path. The setting is
independent of the candidate cap. No class, predicate or country is
allowlisted. The default traversal remains unrestricted by node degree.

### What happened after retrieval

Using only the linked child's IRI as a seed, three hops with the optional
fanout limit scored 61,081 unique candidates. The candidate cap was not
hit. Two hubs stopped forwarding. The run read 90,446,058 bytes from
local storage after linking and used 55,926 distinct encoder inputs.
The [200 selected facts](indirect/pilot-all.json) included the
cohabitation edge at rank 1 but missed both the family link and its
residence. Of the 200, 191 were family names. Plain generation returned
Germany.

For diagnosis, [follow_evidence.py](../../../tools/qsrag/follow_evidence.py)
can take the first outgoing edges of this result and follow the IRIs
through two more outgoing hops using fresh SPARQL queries against the
same snapshot. An initial out-degree cutoff of 64 allowed Austria's
35 outgoing edges to fill the next frontier. All ten candidate collections
with that setting filled the 200-edge budget before reaching the family
residence or the end of the search. We stopped generation for this setting.

The second setting counts both incoming and outgoing edges when deciding
whether to expand a node. It discards that node's adjacency when the
probe returns 65 rows. Only outgoing edges are forwarded. No predicate
or country filter is used. A separate control starts directly at the
resolved child's IRI with no learned ranking or embeddings. Neither of
these diagnostic scripts changes the production query path.

| Change | Reference | QR-GAT, 200 facts | Ranked start + follow | Direct walk |
| --- | --- | --- | --- | --- |
| Lives with father | Switzerland | Germany | Switzerland | Switzerland |
| Family moves | Norway | No answer | Norway | Norway |
| Remove residence | Unknown | Germany | No answer | Austria |
| Remove cohabitation | Unknown | Germany | Switzerland | Switzerland |
| Remove family link | Unknown | Germany | Austria | Austria |

All answer columns use local Qwen3-4B Q4_K_M. The [ranked start](indirect/ranked-answer.json)
provided eight facts in the original case. It needed another 45,324,658
bytes of local reads. The [direct walk](indirect/walk.json) read 74,800,081
bytes and provided eleven facts. The scripts open a new reader for each
query, with a separate I/O budget per invocation. These are diagnostic
results on constructed cases. Neither approach reliably abstained.
[Raw cases, model inputs, outputs and I/O](indirect/runs.jsonl).

## Can the model tell two households apart?

The [full retrieval run](full-stack/README.md) repeats this test with
Qwen3 embeddings, bidirectional QR-GAT attention, path ranking and Qwen3-4B.
The direct walk below is a separate control.

Add five more facts describing a second parent, Anna, and her family.
The snapshot now has 107,010,225 distinct statements by construction.
Both Switzerland and Norway occur in the facts, even when the cohabitation
link is missing. We used the direct graph walk described above. It returned
[16 statements](two-homes/facts-and-answer.json) in each of the first four
cases, with only fact 7 changing between the two cohabitants. This control
uses the benchmark's name linker and no QR-GAT. The [reference SPARQL](two-homes.rq)
checks that the cohabitant is also a parent. The surname match and the
cohabitation edge can involve different parents.

| Lives with | Robi's family | Anna's family | Expected | Qwen reading facts | Qwen choosing predicates |
| --- | --- | --- | --- | --- | --- |
| Robi | Switzerland | Norway | Switzerland | Switzerland | Switzerland |
| Anna | Switzerland | Norway | Norway | Switzerland | Norway |
| Robi | Norway | Switzerland | Norway | Norway | Norway |
| Anna | Norway | Switzerland | Switzerland | Switzerland | Switzerland |
| Unspecified | Switzerland | Norway | Unknown | Switzerland | Both |

We also asked Qwen to return a list of connected edge numbers. With Robi
it led to his workplace, Germany. With Anna it stopped at her family node.
A connectivity check cannot establish relevance.

In the final column, the [path chooser](../../../tools/qsrag/select_path.py)
enumerates all simple directed paths of up to three edges in the retrieved
facts and groups them by predicate sequence. Qwen receives only the English
question and numbered property chains. It cannot see the country names,
node IDs or RDF values. We look up all endpoints of the selected sequence
in the retrieved facts. In sorted order Qwen chose
[`livesWith → hasFamily → residence`](two-homes/choice.json), which follows
facts 7, 10 and 15 for Robi, or 7, 14 and 16 for Anna. The list has 16
choices for Robi and 15 for Anna because only Robi has a workplace fact.
Swapping countries does not change the options. The four supported rows
therefore used two model calls. With no cohabitation edge, the model
selected a path through both parents, yielding two different countries.

**Order sensitivity.** We permuted each list with seeds 0 through 19.
Only 19 of the 40 greedy calls chose the right chain (10/20 for Robi,
9/20 for Anna). Fourteen took a path through both parents, two picked
birthplace, one stopped at the cohabitant and four failed strict numeric
parsing. The same English question was used throughout. These are
permutations of two menus, not 40 independent questions. The successful
sorted-order result does not establish reliable multi-hop reasoning.

[All five runs](two-homes/runs.jsonl) · [Permutation results](two-homes/shuffle.json)

## Reproduce on a local disk

Build the pilot weights and obtain the model directories following the
[training instructions](../../../QSRAG.md#training). Provide a directory
`ARCHIVES` containing the four pinned 2016-10 files named in
[SHA256SUMS](SHA256SUMS). Set `QSRAG_ENCODER` to the encoder directory
and `REASONER_GGUF` to the local Qwen3-4B file. Use a new directory on
a filesystem that supports hard links. The CLI calls below use the same
named graph for all data. Each case has a separate catalog.

```sh
set -eu
base="$PWD/work/dbpedia-people"
weights="$PWD/work/qsrag/weights.json"
docs=evidence/qsrag/dbpedia-people
s=tools/qsrag
bin=target/release/examples
mkdir -p "$base/inputs"
cp "$docs/SHA256SUMS" "$base/inputs"
while read -r hash name; do
  ln -s "$ARCHIVES/$name" "$base/inputs/$name"
done < "$docs/SHA256SUMS"
(cd "$base/inputs" && shasum -a 256 -c SHA256SUMS)
cargo build --locked --release --bin s3graph --example public_kb \
  --example qsrag_snapshot --example qsrag_distinct
RAYON_NUM_THREADS=2 "$bin/public_kb" "$base/index" full-build \
  "$base/inputs" --subset-files 4
RAYON_NUM_THREADS=1 python3 "$s/dbpedia_people.py" "$base"
"$bin/qsrag_distinct" "$base/indirect/data"
export QSRAG_DEVICE=mps
q='Where does Csordas Lena live?'
for case in indirect relocated unknown apart broken; do
  dir="$base/$case"
  target/release/s3graph query "$dir/data" "$docs/indirect.rq" > "$dir/control.json"
  python3 "$s/dbpedia_search.py" "$dir/data" "$q" > "$dir/link.json"
  topic=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["topic"][1:-1])' "$dir/link.json")
  "$bin/qsrag_snapshot" "$dir/data" "$weights" --embedder "$s/embed.py" \
    --topic "$topic" --hops 3 --fanout-limit 64 "$q" > "$dir/pilot.json"
  python3 "$s/answer_retrieved.py" "$dir/pilot.json" "$dir/link.json" \
    "$REASONER_GGUF" > "$dir/pilot-all.json"
  python3 "$s/answer_retrieved.py" "$dir/pilot.json" "$dir/link.json" \
    "$REASONER_GGUF" --forward-only > "$dir/pilot-forward.json"
done
```

The measured run used `--vectors` with locally cached float32 results
from the same encoder and a batch size of 96 for new terms. Encoding
afresh with `--embedder` can change floating-point rounding. To reproduce
the two-hop experiment, use the original snapshot and replace the hop
and fanout flags with `--hops 2`. To run the path chooser without QR-GAT,
pass the GGUF path between the snapshot and the question to
`dbpedia_search.py`. Add `--numbered` for the second chooser.

Reproduce the additional linking, lookup and answer controls using the
same shell settings. Every model invocation uses local files.

```sh
single="indirect relocated unknown apart broken"
dual="first second reverse-first reverse-second neither"
for case in $single $dual; do
  dir="$base/$case"
  python3 "$s/dbpedia_search.py" "$dir/data" "$q" > "$dir/link.json"
  if [ -f "$dir/pilot.json" ]; then
    python3 "$s/follow_evidence.py" --incident "$dir/data" "$dir/link.json" \
      --ranking "$dir/pilot.json" > "$dir/ranked.json"
    python3 "$s/answer_retrieved.py" "$dir/ranked.json" "$dir/link.json" \
      "$REASONER_GGUF" > "$dir/ranked-answer.json"
  else
    target/release/s3graph query "$dir/data" "$docs/two-homes.rq" > "$dir/reference.json"
  fi
  python3 "$s/follow_evidence.py" --incident "$dir/data" "$dir/link.json" > "$dir/walk.json"
  python3 "$s/answer_retrieved.py" "$dir/walk.json" "$dir/link.json" \
    "$REASONER_GGUF" > "$dir/walk-answer.json"
  python3 "$s/answer_retrieved.py" --path "$dir/walk.json" "$dir/link.json" \
    "$REASONER_GGUF" > "$dir/walk-path.json"
done
python3 "$s/select_path.py" "$base" "$REASONER_GGUF" $dual $single
for seed in $(seq 0 19); do
  python3 "$s/select_path.py" "$base" "$REASONER_GGUF" \
    first second reverse-first reverse-second --seed "$seed"
done
```
