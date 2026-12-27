# Routing answer probes on DBpedia

This experiment isolates RDF navigation after ranking. For each of 150 QALD-9
English questions, replay the same top ten or fewer E5 anchors against the
snapshot that produced them. Time starts immediately before answer_from_hits
and ends after the generated SPARQL returns or fails. Candidate generation,
E5 inference, index construction, filter loading, opening the catalog,
grading and JSON serialization are outside that interval.

## Physical dispatch

- **Baseline** retains the original five-bit-probe blocked Bloom per dictionary.
  A term in any position can cause a lookup.
- **IBF** builds an interleaved Bloom filter for each RDF role. One verified
  dictionary pass computes one hash per local ID. A verified SPO pass marks
  the roles in which each ID occurs. Each role column targets 10 bits per
  distinct local ID, rounded up to a bucket width. Seven positions come from
  double hashing. Equal-width columns form groups of 1, 2, 4, 8, 16, 32 or
  64 sections. One bit plane holds one bit per section. Its word is read at
  each position and the masks are intersected. The group tail splits into
  smaller powers of two without allocating empty lanes. Hits are sorted by
  catalog ordinal and intersected across bound roles. Exact graph scope,
  summaries, predicate postings, dictionary lookups, masks and RDF
  deduplication still apply. An all-variable scan uses normal graph routing.
- **Lazy** tries the best direct plan before neighborhood expansion for one
  Auto answer. Only singular SELECT questions with a fully mentioned anchor,
  independent predicate evidence, complete lexical coverage, compatible
  answer type and a score margin of at least 0.025 qualify. The answer must
  have exactly one compatible value. Otherwise the planner expands the
  neighborhood. This is a heuristic and can change the winning plan.
- **Batch** collects distinct (pivot, direction) pairs, groups the candidate
  probes by physical section and gathers dictionary pages together. It
  retains each probe's first 256 distinct neighbors in catalog order and
  consumes them in the original scoring order. Duplicate rows in different
  sections are removed per probe. At over 64 probes, 131,072 routes or
  8 MiB of retained term payload, the planner can fall back to scalar scans.
  These are scratch limits, not query output limits. Range lookup still
  finds the appropriate leaf for each key.
- **Combined** enables all three and uses the role filters in place of the
  original dictionary filters.

The optional reader APIs are Reader::set_interleaved and
Reader::set_answer_expansion. They default to off. A caller can generate each
SectionFilters directly with View::section_filters, then call
Interleaved::build in catalog order. The second reader validates the entire
ordered sequence of dictionary and SPO root digests on attach. Physical
rows include masked triples, so an old deletion can only yield extra work.
A different SPO or dictionary root requires rebuilding the affected column.
The bits are independent of graph IDs. The catalog still supplies the graph.

The scratch files are private, same-build staging artifacts. Keep the pins
in a trusted directory. SHA-256 detects corruption relative to those pins.
Each file consists of 8 bytes of magic S3IBF001, an 8-byte hasher check,
32 bytes each for the dictionary and SPO root digests, then four sequences
of u64 word count and u64 words (original filter, S, P, O). All integers
are little endian. There are 112 bytes of framing per section and no
alignment gaps. Transposition runs once per replay process. No filter bits
or new fields are written into RDF objects or catalogs. The IBF bit budget
excludes grouping metadata, input columns during transposition and caches.

## Replay

Use a private directory with the output of full-qa, including data/pin.json,
the complete local mirror, english.json, ontology.nt, frontier.jsonl.gz and
seeds.jsonl. The benchmark checks question IDs and text, catalog and frontier
digests, consistent model identity and anchor positions. The grade command
is the only stage in this recipe that receives reference answers.

```sh
set -eu
cargo build --locked --release --example public_kb
bin="$PWD/target/release/examples/public_kb"
RAYON_NUM_THREADS=3 "$bin" "$d" full-filters
"$bin" "$d" full-replay local
# RustFS must already contain the same catalog.z and numbered .bin objects.
# Set QA_BUCKET, QA_PREFIX and the S3 client environment in the current shell.
# The benchmark only accepts HTTPS on 127.0.0.1.
"$bin" "$d" full-replay remote --rustfs
for run in local remote
do
  for arm in baseline ibf lazy batch combined
  do
    "$bin" "$d" grade-live "$gold" "$run/$arm.jsonl" "$run/$arm"
  done
done
```

Use a fresh output directory per repetition. Each arm gets a fresh reader,
a separate cache of 64 MiB and a separate connection pool. The first arm
rotates each question. Caches persist within an arm for the remaining
questions. Immutable filter arrays are shared by the readers that use them.
Linux RSS samples are therefore for the whole process, not estimates of an
individual configuration's memory use. The RustFS process is separate.
Read budgets per question are one million reads, 8 GiB transferred, 32 GiB
decoded and 600 seconds checked at I/O boundaries. Inspect the error field
before comparing answers. A time budget failure is not an empty answer.

## Offline candidate coverage

After retrieval and grading are complete, place `qald-test.json` alongside
`english.json`, `frontier.jsonl.gz` and `seeds.jsonl` in a private directory.
Pass the directory containing `data/pin.json`, `full.jsonl` and
`grade/scores.jsonl` from that same full run. No DBpedia mirror, endpoint
or model is needed for this check.

```sh
"$bin" "$d" full-coverage "$trace_dir" audit.jsonl
```

The command checks the catalog and frontier digests, question text, anchor
positions, candidate counts and original grade counts. Each row contains
zero-based positions in that question's frozen list. It compares answer
IRIs in full and literal lexical forms as in the original evaluator. The
lexical top 64 are recoverable from the union because the merge kept every
lexical winner. Other rows are additional title matches. The stored union
does not identify which lexical winners also came through title expansion.

The command also executes reference SPARQL on the candidate list alone
and on the primary anchors alone. Inspect `reference_error` before scoring.
For the eight date expressions use the [isolated date build](README.md)
described in the QALD section. A match on a subset can be coincidental,
especially with aggregation, ordering or negation. The actual planner can
read further facts from the full index.

On the frozen English run (catalog `3e303c263a8e327c7996580ab6694609d4c056ea5056c2b790f3f0443fbbc111`),
the 150 lists contained 9,600 lexical winners and 13,066 additional title
matches. All expected values appeared in 41 lists, some in 12 and none in
97. Of 129 questions projecting RDF values directly the counts were 38,
12 and 79. The others requested a boolean, count, conversion or arithmetic
expression. With date support the reference queries returned the exact
answer set on 27 lists and on 17 primary anchor sets. The original planner
returned 34 exact sets using the whole graph, including nine with no
expected value in the initial list. It missed 11 of the 27 exact cases on
the restricted reference-query run.

## Restricted pilot, 26 December 2026

[Run summaries and checksums](../../evidence/public-kb/routing-pilot.json)
cover all 150 questions on a **restricted** catalog. It contains one document
per question from the original candidate lists plus the ontology as a
separate document in the same named graph. The 151 sections contain 53,716
physical triples in 18,914,844 bytes including catalog. Candidate selection
and ranking ran again on this catalog before the five-way replay. This
artificial distribution favors the page cache and cannot measure general
DBpedia retrieval quality.

The table reports the median sum of the 150 measured intervals per run and
the median of per-run question medians. There were five local runs on
macOS and three HTTPS RustFS runs on an 8 GiB Linux guest. The guest was
also staging the full dataset. The two hosts are separate experiments.

| Arm | Local sum ms | Local p50 ms | RustFS sum ms | RustFS p50 ms | RustFS GETs | Segment checks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 316.70 | 1.498 | 4950.19 | 8.807 | 494 | 314080 |
| IBF | 283.19 | 1.408 | 4562.97 | 8.738 | 492 | 3990 |
| Lazy | 312.11 | 1.507 | 4152.59 | 8.549 | 494 | 312419 |
| Batch | 317.21 | 1.570 | 3413.11 | 8.650 | 494 | 307285 |
| Combined | 291.68 | 1.407 | 4839.58 | 8.427 | 492 | 3921 |

Catalog open cost one additional GET of 45,375 bytes per remote reader.
IBF changed the filter arrays from 62,640 to 67,960 bytes and cut query
transfer from 18,608,384 to 18,604,097 bytes. Lazy stopped twice. Batch
ran on 146 questions alone and 144 with lazy. The entire pilot fits in
one reader's page cache. Combined RustFS totals ranged from 3.40 to
11.16 seconds. These runs do not establish a repeatable storage speedup.

After staging finished, five more RustFS runs isolated the same small pilot
from the full upload. Each cell below is the median of five measurements.
The combined arm took less total time than baseline in all five runs.
The small catalog and warm cache limit what this says about the full graph.

| RustFS after staging | Total ms | Per-question p50 ms | GETs |
| --- | ---: | ---: | ---: |
| Baseline | 2341.53 | 7.033 | 494 |
| IBF | 2250.11 | 6.353 | 492 |
| Lazy | 2325.88 | 6.960 | 494 |
| Batch | 2353.62 | 6.798 | 494 |
| Combined | 2283.82 | 6.682 | 492 |

All 9,750 final executions matched the original pilot's generated queries and
sorted answer multisets. Each arm returned 21 exact and 14 partial matches
against the public reference, with macro F1 of 19.21%. An earlier lazy
heuristic returned a place for a time question. The pilot informed the
answer-type check, so this is regression evidence, not held-out validation.

## Inspecting one real full-catalog object

The full catalog SHA-256 is
`3e303c263a8e327c7996580ab6694609d4c056ea5056c2b790f3f0443fbbc111`.
Object 00180.bin has SHA-256
`8b875a6e34d35e074f9358be5e9098000f1d6ae6971e846b9c0ac94f0da044db`.
It contains one million triples, graph ID 0, graph IRI urn:dbpedia:facts
and 489,444 local terms. Offsets below use half-open intervals.

| Permutation | Leaves | Directories | Root |
| --- | --- | --- | --- |
| SPO | [0, 2496187) | [2496187, 2518207) | [2518207, 2518387) |
| POS | [2518387, 4967233) | [4967233, 4989253) | [4989253, 4989433) |
| OSP | [4989433, 7454803) | [7454803, 7476823) | [7476823, 7477003) |
| Dictionary | [7477003, 13153465) | sparse keys in root | [13153465, 13261408) |

The three index roots have three entries each. The directories point to
128, 128 and 111 leaves. Each final leaf has 820 rows. Each entry is
60 bytes, including a 12-byte lower fence and a 48-byte page reference.
The R226DIC1 root has flags 31, 63 namespace prefixes and 956 sparse
entries. There are no alignment gaps. See [binary layout](../../FORMAT.md).

The local IDs (374122, 489443, 233537) encode Karel_Mengelberg, dct:subject,
Category:People_from_Utrecht_(city). That row occurs in SPO leaf 183 at
position 275, POS leaf 280 at position 219, and OSP leaf 280 at position
219. These numbers start at zero. The SPO leaf at offset 1,249,455 stores
2,730 rows in 6,844 bytes. Its 20-byte header is followed by 342 bytes of
one-bit subject deltas, zero predicate bytes and 6,482 bytes of 19-bit
ZigZag object deltas. The two streams have 12 unused high bits in total.
The predicate is in the header. The subject occupies page 730, frame 5,
term 42. Page verification covers 5,791 stored bytes, and frame 5 spans
770 compressed bytes. Reverse lookup may inspect additional frame keys.
