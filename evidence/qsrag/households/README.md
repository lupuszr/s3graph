# Where does Csordas Lena live?

Each snapshot has **100,000 distinct triples** in a single named graph in a real
local s3graph database. The data is synthetic. The generator shuffles the
statements of 5,000 households with seed 42. A shared daycare network makes
all statements reachable within three hops. No model trained on this fixture.
This is a diagnostic example. We developed the name and suffix rules after
seeing the failures here, so the examples do not measure generalization.

## What went into the answer

The question was `Where does Csordas Lena live?`. Two people have the
name Lena. One is three and plays with dolls. The other does AI research
and lives in Serbia. Robi and another, unrelated parent both have the
surname Csordas. Neither Lena has a stored surname.

| Step | Facts supporting the Swiss candidate in [v4](resolved-original.json) |
| --- | --- |
| Name match | `Léna name "Lena"` |
| Parent hint | `Léna father Robi` and `Robi familyName "Csordas"` |
| Residence | `Léna livesWith RobisFamily` and `RobisFamily livesIn Switzerland` |

The parental surname is a clue. The child could have another surname. The
household link was explicitly added to the original five-fact family example.
The graph never asserts `Léna livesIn Switzerland` directly. All names use
the prefix `https://example.org/`. The graph is `https://example.org/people`.

Two different experiments used this graph.

1. **Rust QR-GAT** used the pilot weights, three hops, path ranking and an
   input cap of 100,001. We verified 100,000 unique candidates and no
   truncation. With [both Lenas as topics](pilot-both-normal.json), the first
   result was the researcher's residence. The two Swiss edges ranked fourth
   and fifth, and Robi's surname ranked 97th. With [the candidate selected
   using the parent hint](pilot-matched-normal.json), the same two Swiss edges
   ranked first and second. Both adaptive outputs have 200 statements. The
   default two-hop, 2,048-candidate configuration does not cover this graph.
2. **Experimental SPARQL path selection** ran outside the engine. It matched
   given names, preferring an explicit family name over a parent hint. It
   returned no candidate if more than one fit. It then asked the database
   for distinct outgoing predicate paths of length one or two. Qwen3-4B
   Q4_K_M saw the English question and those predicate names. It saw zero
   triples and no country values. The engine looked up the actual values
   using the chosen path in the same snapshot. The [first run](complex-original.json)
   produced `["livesIn"]`, unavailable directly. With `--unique-suffix` the
   script allowed the only path ending in that predicate, `livesWith → livesIn`.
   A unique completion can still be semantically wrong. The code runs
   only paths returned by the database. This is an experimental script
   with fixture-specific name predicates and plain string labels.

In v4, the name lookup, predicate discovery and final SPARQL query together
read 73,738 RDF bytes on local disk. These reads include rejected candidates,
index pages and dictionary pages. The five supporting facts are the evidence
for the selected person, not a count of physical reads. No latency comparison
is intended. Local model initialization and concurrent training work affect timings.

| Snapshot | Change or question | Observed value |
| --- | --- | --- |
| [1](english-v1.json) | One Léna, “Where does Léna live?” | Switzerland |
| [2](english-v2.json) | Remove the household edge | Austria, incorrect. Birthplace does not establish residence. |
| [3](english-v3.json) | Restore the link and change the home | Norway |
| [4](resolved-original.json) | Restore Switzerland, introduce the second Lena and ask for Csordas Lena | Switzerland, conditional on the name hint |
| [4](resolved-other.json) | Ask for Kovacs Lena | Serbia |
| [4](resolved-incomplete.json) | Ask for Lena alone | Unresolved |
| [5](resolved-swapped.json) | Swap only the two fathers' surnames, ask for Csordas Lena | Serbia |
| [6](resolved-both.json) | Both fathers have the same surname | Unresolved |

The original single-name [English QR-GAT run](qr-gat.json) placed the Swiss
edges fourth and fifth. The initial Hungarian question did much worse.
On the harder task, the raw [unaccented Hungarian request](complex-hu.json)
selected the name. An [automatic translation](complex-translated.json)
changed the question to one about origin, yielding Austria. Both failed.

## Reproduce

Build the [pilot](../../../QSRAG.md) and install llama.cpp locally.
Set `REASONER_GGUF` to the Qwen3-4B Q4_K_M file. Use a fresh local directory.

```sh
set -eu
bin=target/release/s3graph
scripts=tools/qsrag
cases=evidence/qsrag/households
run=$(mktemp -d)
db=$run/db
python3 "$scripts/households.py" "$run"
(cd "$run" && shasum -a 256 -c -) < "$cases/inputs.sha256"
for stage in load remove change names swap ambiguous; do
  update=$run/$stage.ru
  if [ ! -f "$update" ]; then update=$cases/$stage.ru; fi
  "$bin" tx "$db" update --id "$stage" "$update"
  "$bin" tx "$db" query "$run/count.rq"
done
HOUSEHOLD_DB="$db" python3 -m unittest discover -s "$scripts" -p 'test_household_search.py'
for v in 4 5 6; do
  python3 "$scripts/household_search.py" "$db" "$REASONER_GGUF" \
    'Where does Csordas Lena live?' --family-hint --unique-suffix --version "$v"
done
```

For the separate Rust ranking experiment, set `QSRAG_ENCODER` and
`QSRAG_DEVICE` as in the pilot. The two topics below come from
`identity.candidates` in [the name lookup](resolved-original.json).
Repeat with only the IRI from `identity.matching` for the second run.

```sh
"$bin" tx "$db" --embedder "$scripts/embed.py" qsrag \
  --weights work/qsrag/weights.json --graph https://example.org/people \
  --version 4 --topic https://example.org/Léna --topic https://example.org/Researcher \
  --hops 3 --max-candidates 100001 --paths 'Where does Csordas Lena live?'
```

The recorded run cached Qwen3-Embedding-0.6B vectors on MPS. Re-encoding with
different batch shapes can change ties. The tests replay recorded model
decisions while reading the database. They do not require model weights.
