# Where does Csordas Lena live?

**The retriever reached all four supported answers. Only one complete
chain survived selection, and the reasoner answered zero of four correctly
when given all 200 selected statements.** The separate missing-link
control also failed. These are variants of one question on local disk.

## What the models saw

Each supported snapshot has 107,010,225 distinct triples by construction,
including 106,930,785 DBpedia statements. The family data is synthetic.
The [dataset notes](../README.md) describe the fixture, real DBpedia
links, physical layout and name resolution. One subject matched among
10,001 subjects labeled Lena. The benchmark links a child to a parent's
surname using SPARQL, assuming the same surname. This is a heuristic.
The question supplied no entity ID, country, parent or relation path.
The prompt explicitly accepts the candidate identity. The benchmark
assumes a child lives in the household of the parent they live with.

1. Starting at the linked person, s3graph read up to three hops in both
   directions. Nodes of degree above 64 still contributed incident edges
   but stopped forwarding to new neighbors. Two hubs hit this limit.
   The 100,001-candidate cap never triggered. The supported cases each
   yielded 61,087 triples. Removing the cohabitation edge yielded 61,086.
2. Local Qwen3-Embedding-0.6B encoded 55,931 distinct inputs on the first
   run. The variants reused the vectors, with fresh retrieval and scoring.
   The [WebQSP pilot](../../../../QSRAG.md#measured-pilot) used 164
   training graphs. No training took place on these cases.
3. The Rust retriever applied two layers of two attention heads per
   direction, scored triples and reranked paths with `Ranking::Paths`.
   Adaptive selection reached its ceiling of 200 in all five cases.
   The [first trace](first-trace.json) includes per-head weights for
   the reference edges. Attention is normalized locally per node, head
   and direction. A weight of one can still lead to a low global rank.
4. Qwen3-4B Q4_K_M received the question, linked subject and all 200
   numbered facts. Generation used temperature 0, an 8,192-token context,
   96 output tokens and thinking off. A separate prompt asked the same
   model to pick a numbered predicate chain using only the question and
   the available paths. The [SPARQL reference](../two-homes.rq) ran
   separately and supplied no evidence to either prompt.

| Lives with | Expected | Positions in final 200, in path order | Qwen reading 200 | Qwen picking a path in 200 |
| --- | --- | --- | --- | --- |
| Robi | Switzerland | 1, missing, missing | Germany | Invalid format |
| Anna | Norway | 1, missing, missing | Germany | Invalid format |
| Robi, countries swapped | Norway | 1, 14, 15 | Unknown | Norway |
| Anna, countries swapped | Switzerland | 4, missing, missing | Unknown | Norway |
| Unspecified | Unknown | No cohabitation edge | Germany | Invalid format |

In the first case the raw ranks for Lena → Robi → household → Switzerland
were 7, 1,497 and 34,157. The 200 included 188 family names. Qwen cited
fact 15, the residence of person 01837. The linked Lena was person 01774.
The same unsupported citation recurred in the second and missing-link cases.

[First prompt facts and response](first-facts.json) · [All five runs](runs.jsonl) ·
[Model fingerprints, ranks and I/O](summary.json)

## Diagnostic follow-up

Keep the selected outgoing facts of the linked person. Use their objects
as seeds for up to two more outward hops in s3graph. Count both directions
toward the degree limit and skip a hub's adjacency. No predicate or country
is preselected. This adds six queries and about 74.72 MB of logical reads
per case. It changes how the last two hops are selected.

| Lives with | Facts | Reference chain positions | Qwen reading facts | Qwen picking a path |
| --- | ---: | --- | --- | --- |
| Robi | 13 | 4, 10, 13 | Unknown | Switzerland |
| Anna | 14 | 5, 12, 14 | Unknown | Norway |
| Robi, countries swapped | 13 | 4, 7, 12 | Norway | Norway |
| Anna, countries swapped | 13 | 4, 11, 13 | Unknown | Switzerland |
| Unspecified | 13 | None | Unknown | Both countries |

For the four supported rows, three distinct sorted menus produced the
correct choice in all four. Identical menus share one generation. Across
five shuffles per row, the strict chooser returned the required chain in
12/20 cases (9/15 distinct prompts). Two chose a path through a parent
without checking cohabitation. Six responses contained text instead of the
required numeric index, including two that spelled out the right chain.
The missing-link control still produced two countries with the sorted
menu. A caller requiring one justified answer should abstain there.

[Additional queries, facts and answers](follow.jsonl) · [Shuffled menus](permutations.json)

## Cost and reproduction

The first retrieval took 355.69 s including 337.30 s in the local encoding
and vector export step (MPS, bfloat16, batches of 96 sorted by length and
text, last token, L2 normalization, 1,024 dimensions). This excludes name
resolution and answer generation. With the exported vectors, retrieval
including trace export took 5.08–7.25 s and read about 98.54 MB per case.
Separate local Qwen processes took 16.61–18.53 s per 200-fact prompt.
These are single runs, including process startup. The first traced ranking
matched the fresh untraced ranking exactly.

Use the [dataset build](../README.md#reproduce-on-a-local-disk) through
the creation of the five snapshots. Keep its shell variables and install
`orjson` in the encoder environment. Set `QSRAG_ENCODER` and
`REASONER_GGUF` to the local model directory and GGUF file.

```sh
set -eu
export QSRAG_DEVICE=mps
run=$(mktemp -d "$base/full.XXXXXXXX")
export QSRAG_SAVE_VECTORS="$run/vectors.json"
q='Where does Csordas Lena live?'
python3 "$s/dbpedia_search.py" "$base/first/data" "$q" > "$run/identity.json"
topic=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["topic"][1:-1])' "$run/identity.json")
"$bin/qsrag_snapshot" "$base/first/data" "$weights" --embedder "$s/embed_once.py" \
  --topic "$topic" --hops 3 --fanout-limit 64 "$q" > "$run/fresh.json"
python3 "$s/full_household.py" "$base" "$weights" "$REASONER_GGUF" "$run/pilot" \
  --vectors "$QSRAG_SAVE_VECTORS"
for case in first second reverse-first reverse-second neither; do
  dir="$run/pilot/$case"
  more="$run/follow/$case"
  mkdir -p "$more"
  python3 "$s/follow_evidence.py" --incident "$base/$case/data" "$dir/link.json" \
    --ranking "$dir/ranking.json" > "$more/walk.json"
  python3 "$s/answer_retrieved.py" "$more/walk.json" "$dir/link.json" \
    "$REASONER_GGUF" > "$more/answer.json"
done
python3 "$s/select_path.py" "$run/follow" "$REASONER_GGUF" first second reverse-first reverse-second neither
for seed in 0 1 2 3 4; do
  python3 "$s/select_path.py" "$run/follow" "$REASONER_GGUF" \
    first second reverse-first reverse-second --seed "$seed"
done
```
