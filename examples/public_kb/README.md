# Public DBpedia evaluations

See [answer routing](ROUTING.md) for the full-index replay commands, the separate restricted pilot and an annotated DBpedia object.

See [QALD-9 English retrieval](SEARCH.md) for the experiment that starts with plain questions and scores the results separately.

These are two independent experiments on local disk, on the working tree based on
`7d45901` with the triple projection changes. The [summary](../../evidence/public-kb/summary.json)
and per-query files cover every question. Neither test measures S3 performance.

## DBpedia-Entity v2

[Collection and relevance judgments](https://github.com/iai-group/DBpedia-Entity).
We used the 467 original free-text queries, 49,280 graded judgments and the
English DBpedia 2015-10 dumps. Of 4,641,890 subjects with a short abstract,
4,641,784 also had a label.

| Run | Relevant at rank 1 | Any relevant in top 10 | nDCG@10 | nDCG@100 |
| --- | ---: | ---: | ---: | ---: |
| Local BM25 | 219 | 379 | 0.3089 | 0.3598 |
| BM25 then s3graph E5 | 290 | 397 | 0.3676 | 0.3902 |

The offline Rust candidate generator computes BM25 over all eligible
documents. It limits postings to query vocabulary, uses lowercased alphanumeric
tokens, a small English stop list, title weight 3, body weight 1, k1 1.2 and
b 0.75. Ties use label input order. The body is taken directly from the escaped
English literal in the dump. This baseline differs from the published runs
using preprocessed queries.

For each question we kept up to 100 documents. Only the first 20 entered
reranking (one query found only three). Their union contained 8,962 entities.
Each is an RDF subject with a comment containing the title and first 48 words
of its decoded abstract. The usual s3graph projection turns each statement
into a passage. The local model was
`intfloat/multilingual-e5-base@d128750597153bb5987e10b1c3493a34e5a4502a`,
Apple MPS FP16, retrieval prefixes, 512-token limit, mean pooling, L2
normalization and 768 dimensions. s3graph stored int8 vectors.

Each real SPARQL `SERVICE vec:search` used `FILTER EXISTS` over the RDF graph
and an IRI list from that query's BM25 candidates. The runner verifies that
the returned subject set is unchanged. Rank 21 onward stays in BM25 order.
Only the scoring stage reads judgments. nDCG uses linear gains 0, 1 and 2,
log2 discount and the **entire judged ideal ranking** per query. Unjudged
items get zero gain. Thus a miss can also mean a relevant document was never
judged. Hit rates count grades 1 and 2.

[Per-query nDCG@10](../../evidence/public-kb/entity-scores.json) improved on
262 questions, tied on 108 and regressed on 97. For 58 questions no judged
relevant entity reached the reranker. Mean recall@20 was 27.88% in both runs.
The first stage limits coverage. We did not embed 4.64 million entities.

| Local stage | Elapsed | Peak process RSS |
| --- | ---: | ---: |
| Stream dumps, build postings, retrieve, extract passages | 151.73 s | 893.7 MiB |
| Insert RDF and construct projection | 155.51 s | 57.4 MiB |
| Rerank 467 queries | 27.31 s | 51.8 MiB |

One pass, resident external model. RSS from macOS `/usr/bin/time -l` excludes
the model process, adapter and GPU memory. The projection object used
14,998,720 bytes. Median 54.49 ms and p95 69.31 ms time the SPARQL call,
including local query embedding, RDF restriction and ranking. They exclude
the offline BM25 stage. Other work ran concurrently. Treat timings as
diagnostics, not isolated latency measurements.

## QALD-9

[Challenge](https://sites.google.com/site/nliwod4/challenge) and
[test file](https://github.com/ag-sc/QALD/blob/master/9/data/qald-9-test-multilingual.json).
This measures execution of supplied SPARQL on a query-dependent DBpedia
2016-10 slice. It cannot measure natural-language question answering.

The slicer scanned 160,659,552 records in nine English dumps. It extracts
patterns from the parsed queries, expands UNION alternatives and includes
both left and joined cases for OPTIONAL and negative evidence. It follows
possible bindings between patterns, ignoring most filters to keep a superset.
It uses lexical term comparisons for this release. This is a workload-specific
extractor, with no general completeness guarantee. It uses no answer bindings.
The slice has 355,946 unique lines. We excluded 488 invalid RDF literals
typed as langString with no language tag. The remaining 355,458 triples
built a 7,550,022-byte object and 5,542-byte catalog. The selection omits
sources such as YAGO types. It does not replicate the full challenge endpoint.

The test contains 146 SELECT and four ASK queries. 126 parsed unmodified.
For 24 others we added missing prefixes or translated aggregate and date
projection syntax, including an explicit GROUP BY for one implicit grouping.
The `raw` flag records this per query. Comparison uses sets of single bound
answer values, distinguishes IRIs from literals, ignores unbound columns
and compares literal lexical forms because the supplied answers omit
datatypes. Errors score zero. Mean set F1 is the arithmetic mean of per-question
F1, not the challenge leaderboard score.

| Run | Executed | Exact | Partial | No overlap | Errors | Mean set F1 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [Default](../../evidence/public-kb/qald.jsonl) | 142 | 104 | 13 | 25 | 8 | 0.7733 |
| [Isolated date extension](../../evidence/public-kb/qald-sep-0002.jsonl) | 150 | 107 | 14 | 29 | 0 | 0.7987 |

93 of 126 unmodified and 11 of 24 adapted queries matched exactly by default.
Eight failed on `xsd:date`. For the second row only, an isolated copy of
the manifest added `sep-0002 = ["sparopt/sep-0002"]` to the features table
and built the example with `--features sep-0002`. This activates the existing
vendored date extension. The project manifest and defaults are unchanged.
Some conversions still yield unbound results. Question 211 includes NOW(),
so its answer also depends on the clock.

[Oxigraph control](../../evidence/public-kb/control.json) loaded the same
valid N-Triples with PyOxigraph 0.5.5 in memory and ran the same 150 prepared
queries. Lexical sets agreed on 137 questions by default and 146 with the
extension. For IDs 50 and 189 the first two solutions share the sort key
with LIMIT 1. ID 88 has two spellings of the same number. ID 149 orders an
integer against a DBpedia stone literal. These checks concern the same local
data, independently of how closely those data match the original endpoint.

In one default pass the query calls took 33.24 s in total. IDs 7, 95 and 4
accounted for 30.74 s. The reader reused its cache. Peak RSS was 166.2 MiB.
Do not infer a speed difference from the separate date experiment.

## Reproduction

Build from the repository root. Use a fresh directory, several GiB of
free disk space and two absolute executable paths for the same local E5
model. Each adapter takes a JSON array on stdin and returns the existing
s3graph Vectors format. The passage and query adapters add their respective
prefixes. No question data is uploaded by this runner.

```sh
set -eu
cargo build --release --locked --bin s3graph --example public_kb
mkdir -p work
d=$(mktemp -d "$PWD/work/public-kb.XXXXXXXX")
bash examples/public_kb/inputs.sh "$d"
bin="$PWD/target/release/examples/public_kb"
"$bin" "$d" prepare
RAYON_NUM_THREADS=5 "$bin" "$d" filter "$d"/2016-10-*.bz2
"$bin" "$d" reduce
"$bin" "$d" validate
target/release/s3graph build "$d/data" "$d/valid.nt"
"$bin" "$d" evaluate
"$bin" "$d" retrieve
"$bin" "$d" project "$E5_PASSAGE"
"$bin" "$d" rerank "$E5_QUERY"
"$bin" "$d" score
```

The driver writes queries, extracted data, frozen rankings, per-query answers,
scores and timings into the working directory. The original run streamed an
existing decompressed copy of mappingbased_objects, verified byte-for-byte
against the pinned compressed dump. Other inputs were read compressed. The
SHA-256 of the sorted validated slice was
`ebc3966f12f84181ec49eb887ff57d6edc39bc9bce626c73ce1628104486969f`.
