# Choosing a relation before reading its values

The experiment holds the [learned walk](ZIPPER_LEARNING.md) fixed at `All`. It changes what the cursor can see at a focus, how it orders relations, and how much of the exploration budget one relation can use. The prepared predicate index is enabled by default for predicate walks. Cosine and the per-relation allowance remain opt-in. Normal SPARQL queries on a reader without an attached directory keep their previous path.

The [follow-up recall experiment](ZIPPER_RECALL.md) keeps this index and tests answer retention, a path beam, a wider anchor pool and a trained answer evaluator.

## Default behavior

Run `public_kb <snapshot> prepare-routes <routes-dir>` once for a new or existing prepared directory. It builds the directed lists on the local mirror and atomically publishes `predicates-<route-sha256>/pred.bin` with `build.json`. Later preparation verifies the cached bytes and can skip the RDF scan. Keep that local directory and its pins trusted.

A `policy-replay` with `--predicates --entity-routes --prepared-routes <routes.bin> --routes-sha256 <digest>` picks up the matching lists automatically. The recorded `setup.json` contains the effective `predicate_sha256` for every arm. An older directory without the companion folder uses ordinary traversal and reports a null pin. A published but incomplete, corrupt or mismatched pair fails verification. Query execution never rebuilds this cache.

Use `--no-predicate-index` on preparation to skip building lists, or on replay to ignore them. To use another trusted location, supply both `--predicate-index` and `--predicate-sha256`. The standalone `prepare-predicates` command still supports this workflow. Use `--rank-predicates` or `--relation-reads N` only when requested. These defaults are specific to the prepared zipper path in `public_kb`. Embedders can attach lists explicitly through `EntityIndex::attach_predicates`.

## Three changes

1. **Directed predicate index.** [Build](src/reader/entities/predicates.rs) a list of predicates for every subject and object posting in the existing exact entity routes. Read just the pinned SPO and OSP leaves on a verified file mirror. A subject uses the second column in SPO and an object uses the third in OSP. The reader can [enumerate relations](src/query/neighbors.rs) without reading RDF values for these foci. Once a predicate is bound, [route the query](src/query.rs) only to postings that contain it and pass the section-local predicate ID to the normal reader. Local IDs never cross dictionary boundaries.
2. **Cosine before expansion.** Use the frozen E5 vectors for the question and predicates. Subtract the corresponding training mean and L2-normalize each side. Add their dot product with weight one to the existing priority for [observed anchor predicates](src/zipper/agent/directions/routing.rs) and for [inventory branches](src/zipper/agent/directions.rs) before fetching values. Missing vectors leave the prior score unchanged. The same predicate has the same cosine in both directions. The path policy, schema and direction features still distinguish the moves. No new model calls or hard-coded question patterns are required.
3. **Per-relation allowance.** Count physical speculative value reads over the lifetime of a cursor by source, focus IRI, direction and predicate. A continuation or a repeated proposal draws from the same balance. The experiment uses 16 out of a shared 128 exploratory reads. Cache hits cost zero. If a branch cannot finish a page, discard that incomplete page, let the [explorer](src/zipper/agent/directions/explore.rs) advance to another branch and keep completed evidence. Predicate enumeration still uses the shared allowance. Answer verification uses the original outer budget.

A route miss for an **unindexed entity** uses the normal RDF reader. A missing predicate on a covered posting proves physical absence. A physical hit still goes through graph scope, row matching, masks and deduplication. If a relevant section has masked rows, the cursor falls back to visibility-aware predicate enumeration. The directory can cover popular entities only. In this experiment the vocabulary is the union of ranked anchor IRIs for this question set. The underlying RDF dataset is complete on the NAS, but this auxiliary index does not cover every DBpedia entity. Existing role filters and entity routing are enabled even in the baseline.

## On-disk representation

A separate, immutable file next to the trusted [entity routes](PREPARED_IBF.md) is sufficient. No RDF page, catalog, vector, or object in RustFS changes. All integers are unsigned little-endian. There is no implicit or explicit padding between fields, strings, lists or at EOF.

| Bytes | Field |
| ---: | --- |
| 8 | ASCII `S3PRD001` |
| 32 | SHA-256 of the exact serialized `S3ENT001` routes, which include the physical snapshot fingerprint |
| 4 | Number of distinct predicate IRIs |
| variable | Per IRI, a 4-byte length followed by that many UTF-8 bytes, without angle brackets. Ordinal is the shared predicate ID |
| 4 | Number of directed entity postings, matching the route file |
| variable | Per posting in route order, a 4-byte count then sorted pairs of 4-byte shared ID and 4-byte section-local predicate ID |

For I IRIs, L IRI bytes, P postings and N pairs the exact length is `48 + 4I + L + 4P + 8N`. The reader verifies the externally pinned digest, route identity, sizes, IRI syntax, order, list counts and end of file. The builder is trusted for the mapping to local IDs, as with the prepared entity routes. Keep both pins outside untrusted control. Attaching a file loads it once, builds an owned IRI lookup and a u32 offset array, and borrows the pair lists from shared `Bytes` with explicit unaligned LE loads. Preparing the file decodes index pages and dictionary frames. The scratch buffers, vocabulary and offset array cost memory. The retained-size estimate and process peak RSS measure different things.

## Method

Five fresh reader processes each answer all 150 English QALD-9 questions in a fixed order using the same frozen inputs, decision weights, neighborhood vectors and question features. The baseline includes all four earlier learning components. Each reader starts with an empty 64 MiB RDF cache and reuses it across questions. Each question has up to 64 probes, 128 speculative reads, 8,192 total GETs, 256 MiB read volume and 90 seconds. The same local answer-set grader scores every question, including empty results. Macro F1 is in points out of 100. This is a development comparison on a repeatedly inspected question set.

Query time is the sum of the per-question timers from the original replay. It includes binding, navigation, decisions and answer production. Initial anchor retrieval, embedding, setup, log output and grading are outside that timer. GETs and transferred bytes refer to the question loop. Process wall time, user and system CPU time, peak RSS and setup I/O are recorded separately. RSS covers the reader including resident mapped filter pages, and excludes the store. OS and server caches may persist between processes.

## Disk control

The [control report](evidence/zipper-predicates/control.json) covers a 51,551-triple slice in 151 sections. The prepared directory contains 1,146 predicates and 9,423 pairs over 2,353 postings for 1,150 entity keys. It took 0.134 s, 610 local reads and 17,521,183 read bytes to build the 133,172-byte file. The route memory estimate rose by 333,216 bytes.

| Arm | Exact | F1 | Local reads | Read bytes | Query ms forward / reverse |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline | 22 | 19.49 | 861 | 19,473,586 | 796 / 733 |
| Index | 22 | 19.49 | 769 | 19,359,785 | 708 / 815 |
| Cosine | 22 | 19.49 | 829 | 19,447,617 | 720 / 756 |
| Allowance | 22 | 19.49 | 861 | 19,473,586 | 748 / 728 |
| Combined | 22 | 19.49 | 737 | 19,319,985 | 707 / 743 |

All 750 paired cases repeated with identical answer sets, query hashes, navigation events, grade and I/O counts in reverse order. Cosine changed 89 traces and two answer sets (137 and 87) without changing any F1. The standalone allowance never bound. The combined arm ran out of relation reads once (84). The combined read count fell 14.4% while read volume fell only 0.79%. The two timings per arm overlap.

## Full DBpedia on RustFS

The [full report](evidence/zipper-predicates/full.json) uses the same 2,542,400,441 indexed RDF records in 3,080 sections, with the RustFS client and server on the NAS guest. All five configurations used one release executable, with the three changes overlaid on the previous learned-walk sources to isolate concurrent development. The baseline reproduced all 150 answer sets, chosen queries, traces and grades in the prior `All` run.

The file builder took 687.93 s on the verified mirror. It issued 176,442 local reads for 2,141,865,579 bytes and decoded 6,320,644,532 bytes. There were no preparation GETs. The result has 1,169 entity keys, 299,340 postings, 3,310 predicate IRIs, 140,503 bytes of length-prefixed names and 376,690 pairs. The file measures **4,351,431 bytes**. The prepared route memory estimate rose from 29,870,179 to 36,033,680 bytes (+5.88 MiB). Every replay used one setup GET for 1,640,266 bytes outside the table.

| Arm | F1 | Exact / 150 | Better / worse F1 | Changed answer sets | Reviewed answers used | GETs | MB read | MB decoded |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 19.448 | 24 | — | — | 3 | 30,694 | 600.82 | 740.51 |
| Index | **24.843** | **29** | 14 / 7 | 64 | 40 | 31,340 | **587.96** | **616.51** |
| Cosine | 19.455 | 24 | 1 / 0 | 7 | 3 | 30,691 | 597.54 | 739.21 |
| Allowance | 19.340 | 24 | 0 / 1 | 20 | 3 | 30,624 | 659.85 | 846.05 |
| Combined | 23.220 | 28 | 11 / 8 | 80 | 44 | **29,841** | 606.32 | 653.16 |

Paired resampling of the 150 question IDs (10,000 draws, seed 27) gives a 95% percentile interval of +0.77 to +10.48 F1 points for the index and −0.43 to +8.36 for all three, relative to the fresh baseline. These intervals describe how sensitive the scores are to question mix. They do not account for tuning on these questions.

| Arm | Predicate discovery | Value pages | Other GETs | Predicate branches created | Incomplete inventories | Questions at 128 reads | Relation stops |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 9,690 | 8,214 | 12,790 | 1,219 | 238 | 139 | 0 |
| Index | 1,968 | 15,422 | 13,950 | 13,860 | 78 | 133 | 0 |
| Cosine | 9,701 | 8,203 | 12,787 | 1,221 | 245 | 139 | 0 |
| Allowance | 12,179 | 5,666 | 12,779 | 1,920 | 450 | 137 | 182 |
| Combined | 2,287 | 15,206 | 12,348 | 16,446 | 97 | 134 | 413 |

The index cut discovery GETs by 79.7%. The walker spent most of that headroom inspecting actual edges. It created over eleven times as many directed branches and could use more reviewed answers. On question 187 the baseline returned 188 pages linking to Amanda Palmer. Both indexed variants found Neil Gaiman via the inverse spouse relation. In the other direction, on 144 both indexed variants replaced the correct spouse of Lance Bass with a year.

Cosine alone scored 975 inventory branches and changed the first branch 28 times. Its only positive F1 change was partial credit on question 163. The allowance alone bound on 116 questions, consumed more bytes and lost partial credit on question 84. The combined configuration scored 12,044 branches and exhausted at least one relation on 120 questions. Against index alone it improved questions 122 and 27 and lost ground on 51, 52, 103, 158 and 175. On 122 it found Mary Todd Lincoln via the spouse relation. On 51 it used a website date instead of the film release date. With five arms we cannot separate the pairwise interactions.

| Arm | Sum of query seconds | Median ms | P95 ms | Setup s | Process wall s | CPU s | Peak reader RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 320.46 | 1,092 | 6,237 | 42.01 | 364.00 | 68.37 | 1,877 |
| Index | 273.63 | 959 | 6,267 | 26.29 | 301.49 | 63.48 | 1,623 |
| Cosine | 268.67 | 1,008 | 5,376 | 25.32 | 295.61 | 67.92 | 1,567 |
| Allowance | 282.67 | 1,053 | 5,370 | 25.57 | 309.82 | 71.03 | 1,831 |
| Combined | 305.45 | 1,005 | 7,577 | 26.57 | 333.70 | 65.52 | 1,445 |
| Baseline repeated last | 256.63 | 962 | 5,879 | 27.11 | 285.35 | 70.33 | 1,348 |

The second fresh baseline reproduced all 150 answer sets, queries, navigation traces, grades and recorded read counts. Its query time dropped by 63.83 s, more than the apparent improvement of any arm. It also had lower peak RSS than all five earlier runs. The mapped filter alone is 1,839,973,216 bytes and its resident fraction can vary with system pressure. Other work shared the NAS. This run does not establish a speedup or lower RAM usage. Use repeated interleaved runs on a quiet host to attribute timing differences.

**Decision.** Use the index alone for the next quality experiment. Combined cut the GET count by 2.78% relative to the baseline but transferred 0.92% more bytes and had lower F1 than index alone. Enable only the directory by default for prepared predicate walks. Keep ordinary SPARQL readers independent of this experiment.

## Reproduce

Use absolute paths. Start from the [frozen payload, routes and neighborhood vectors](ZIPPER_LEARNING.md#reproduce). Set `PREPARED`, `PAYLOAD`, `ROUTES`, and `NAMES` to that snapshot directory, payload directory, verified route directory and corresponding neighborhood JSON. For the full experiment use an isolated loopback RustFS mirror with the same pins and the existing [local reader settings](BEKKO_DELIBERATION.md#reproduce). Only the preparation step reads the pinned file mirror. Keep the generated directory for later experiments. Store the trusted pin with the rest of your build receipts.

```bash
set -eo pipefail
: "${PREPARED:?}" "${PAYLOAD:?}" "${ROUTES:?}" "${NAMES:?}"
umask 077
export LC_ALL=C
cargo build --release --locked --example public_kb
kb="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/public_kb"
run=$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/predicates.XXXXXXXX")
"$kb" "$PREPARED" prepare-routes "$ROUTES"
hash=$(node -p 'require(process.argv[1]).digest' "$ROUTES/manifest.json")
cache="$ROUTES/predicates-$hash"
group=full
store=(--require-sections 3080 --rustfs)
if test "${DISK_CONTROL:-0}" = 1; then
  group=control
  store=(--require-sections 151)
fi
trial() {
  local dir=$1
  shift
  mkdir "$dir"
  for arm in "$@"; do
    out="$dir/$arm"
    flags=()
    case "$arm" in baseline|cosine|cap) flags+=(--no-predicate-index);; esac
    case "$arm" in cosine|combined) flags+=(--rank-predicates);; esac
    case "$arm" in cap|combined) flags+=(--relation-reads 16);; esac
    if test "$(uname)" = Darwin; then
      timer=(/usr/bin/time -l)
    else
      timer=(/usr/bin/time -f '%e %U %S %M')
    fi
    "${timer[@]}" "$kb" "$PREPARED" policy-replay "$PAYLOAD/model.json" "$PAYLOAD/vec" "$out" \
      --arm rank --max-probes 64 --predicates --choice-only --explore backtrack \
      --on-defer inspect --tools plain --max-gets 8192 --max-bytes 268435456 --seconds 90 \
      --entity-routes --verified-exit --choose-first --exploration-reads 128 --direct-first \
      --batch-expansion --transition-model "$PWD/evidence/zipper-transitions/imitation.json" \
      --learned-agent "$PWD/evidence/zipper-learning/all.json" --neighborhood-vectors "$NAMES" \
      --prepared-routes "$ROUTES/routes.bin" --routes-sha256 "$hash" \
      "${store[@]}" "${flags[@]}" 2>"$out.profile"
    "$kb" "$PREPARED" grade-live "$PAYLOAD/qald-test.json" "$out/rows.jsonl" "$out/graded"
  done
}
trial "$run/forward" baseline index cosine cap combined
repeat=()
if test "$group" = control; then
  trial "$run/reverse" combined cap cosine index baseline
  repeat=("$run/reverse")
else
  trial "$run/after" baseline
  repeat=("$run/after")
fi
node benches/bekko/deliberation/predicates.mjs "$run/forward" "$cache/build.json" \
  "evidence/zipper-learning/$group.json" "${repeat[@]}" > "$run/report.json"
```

The [report generator](benches/bekko/deliberation/predicates.mjs) checks model and snapshot identity against the prior learned run, flags, budgets, order, sample size and grade totals. It records per-question counters, SHA-256 hashes of sorted answer sets, chosen queries and navigation events. The baseline comparison uses the previous learned `all` run. The other four comparisons use the fresh baseline. The original NAS run used Linux wait4 for CPU and maximum RSS, which GNU time also reports. For the control set `DISK_CONTROL=1` and use the corresponding smaller inputs.
