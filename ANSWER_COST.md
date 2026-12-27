# Reducing range reads during question answering

Three opt-in policies change how the reader finds and verifies an answer after an initial retrieval. The best individual saving on the DBpedia slice came from the entity index. Coverage mattered more than the read budget.

## What runs

- **Direct first.** For a single-plan Auto SELECT, the planner tries a one-edge interpretation when a mentioned endpoint and predicate cover the question. Competing interpretations must agree on direction and share an endpoint with the leading interpretation. It runs the SPARQL query against the snapshot, checks the answer type and falls back to neighborhood expansion if necessary. This is a heuristic. There are no question IDs or answer keys in the policy.
- **Entity index.** Given a vocabulary of named nodes, the builder resolves each IRI to its section, local ID and span of SPO or OSP leaf descriptors independently for each role. It checks the preceding boundary page when necessary. An indexed term with no postings for a role can rule it out. An unknown term falls back to the usual filters and lookup. A fingerprint binds routes to the ordered physical section layout and verified roots. The reader still checks graph scope, masks, duplicates and page integrity. The index shares immutable metadata through an Arc, borrows page descriptors and reuses bound terms. It adds no fields to RDF records. Build it once for a matching snapshot and share it. It is in memory, with a limit on retained keys and arrays. Scratch space, the page cache and allocator overhead are extra.
- **Budgeted expansion.** The planner ranks possible moves using relevance and estimated section fan-out, using exact routes when available and the interleaved Bloom filter (IBF) otherwise. A reader guard checks physical reads before dispatch. On exhaustion the planner can verify a previously generated candidate. Verification is outside the speculative quota and still subject to the reader's overall limits. A different plan can win. The standalone zipper also considers fan-out for uncached local moves and retains its existing traversal budgets. The replay below measures Auto answer planning, including neighborhood expansion and verification.

Explicit SPARQL queries keep their semantics. The two heuristic policies affect question answering. All three are off by default. See [routing](src/reader/entities.rs), [planning](src/planner/vector/answer.rs), [read accounting](src/zipper/probes.rs) and [regression tests](tests/answer_routing.rs).

```rust
use oxrdf::NamedNode;
use s3graph::reader::{EntityIndex, Reader};
use std::sync::Arc;

fn configure(
    mirror: &Reader,
    reader: &mut Reader,
    vocabulary: Vec<NamedNode>,
) -> anyhow::Result<()> {
    let index = Arc::new(EntityIndex::build(mirror, vocabulary, 16 << 20)?);
    reader.set_entity_index(Some(index))?;
    reader.set_answer_expansion(true, true);
    reader.set_direct_first(true);
    reader.set_expansion_budget(Some(128));
    Ok(())
}
```

## Pilot on DBpedia

150 English QALD-9 questions, 53,716 physical RDF triples, 151 sections and 18,914,844 bytes including the catalog. This is a question-derived slice. The full 2.54 billion row DBpedia run is separate. These numbers cannot predict its GET count.

The baseline uses role-aware IBF, lazy exit and batched expansion. Its selected queries and answer multisets matched the earlier combined replay for every question. The three individual arms add one policy each to this baseline. Combined enables all three. Every arm has its own initially cold reader with cache reuse across questions. Each round uses a fresh process, varies the order of arms per question and rotates the starting arm across rounds. The local RustFS server and OS cache persist across rounds. RustFS 1.1.0 ran over HTTPS on loopback on an Apple M3, macOS 15.5, Rust 1.93 release build.

Reported time is the median sum of per-question answer times in milliseconds. P95 is the median of the per-round nearest-rank P95s. GETs are physical range requests counted by the reader. The catalog open adds one GET and 45,375 bytes per RustFS reader. Initial retrieval, frozen multilingual E5 ranking, opening, building the IBF and entity index, and grading are outside the answer timer. The setup costs below matter when reuse is low.

### Build from RDF alone

This control indexes all named nodes appearing as subjects or objects in the slice, independently of the ranked question endpoints. Three rounds per configuration. The speculative quota is 128 reads per question for the budget and combined arms.

| RustFS | GETs, 64 MiB | Time, ms | P95, ms | GETs, 4 MiB | Time, ms | P95, ms |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 492 | 425.1 | 6.66 | 2,942 | 1,521.8 | 23.79 |
| Direct first | 492 | 420.0 | 6.55 | 2,851 | 1,471.0 | 24.12 |
| Entity index | 344 | 346.9 | 6.14 | 936 | 542.6 | 7.91 |
| Budget | 492 | 412.0 | 6.79 | 2,951 | 1,507.9 | 24.80 |
| Combined | 344 | 349.4 | 6.29 | 870 | 534.9 | 8.13 |

All arms returned the same answers. At 64 MiB, combined saved 158 exploration GETs (429 to 271) and added 10 verification GETs (63 to 73). At 4 MiB, exploration fell from 2,665 to 522, verification rose from 277 to 348 and transferred bytes fell from 216.44 to 39.89 MB. A quota of 128 rarely bound on this slice. Small timing differences between the top two arms overlap across rounds.

The 20,294 IRIs produced 25,825 postings and 4,863,217 retained bytes (4.64 MiB). At 64 MiB setup took 248.45 ms including 1,240 local mirror reads and 18.53 MB of input. Vocabulary extraction was a separate scan. At this cache size, building plus one combined replay took about 598 ms versus 425 ms for the baseline, even before charging the scan. At 4 MiB the same comparison was about 775 ms versus 1,522 ms. A local mirror avoids charging setup as S3 reads. Deployments that build over S3 must include those requests.

### Index selected entities

The main five-round series uses 1,150 distinct endpoints from the frozen top-ranked triples across all 150 questions. This intentionally gives the routing index advance knowledge of the workload. Gold answers were used only for grading. The resulting 2,353 postings retained 358,935 bytes. Median build time was 128.92 ms with 1,204 local reads and 18.44 MB read for the 64 MiB series. The IBF used 67,960 bytes.

| Arm | RustFS 64 MiB, GETs / ms | Disk 64 MiB, reads / ms | RustFS 4 MiB, GETs / ms | Disk 4 MiB, reads / ms |
|---|---:|---:|---:|---:|
| Baseline | 492 / 467.3 | 492 / 263.9 | 2,942 / 1,652.9 | 2,942 / 820.5 |
| Direct first | 492 / 452.3 | 492 / 257.1 | 2,851 / 1,599.3 | 2,851 / 794.1 |
| Entity index | 350 / 395.0 | 350 / 237.2 | 1,032 / 629.5 | 1,032 / 356.1 |
| Budget | 492 / 474.5 | 492 / 271.9 | 2,951 / 1,642.6 | 2,951 / 846.1 |
| Combined | 350 / 411.1 | 350 / 243.4 | 994 / 631.1 | 994 / 357.9 |

With 128 speculative reads, answers matched in every configuration. Direct first exited on 11 questions, compared with 2 earlier lazy exits. At 64 MiB all the avoided reads could already hit the cache. Budget alone stopped once at 4 MiB and increased total GETs by 9. The new ordering can change cache reuse.

**History control.** Indexing just the first 75 questions yielded 583 IRIs. Only 15 of the 582 distinct IRIs in the next 75 were covered. Three RustFS rounds with 4 MiB and a 128-read budget warmed each reader on the first half. Measured over the last 75 only, the baseline used 1,408 GETs, direct 1,317, entity 1,395, budget 1,432 and combined 1,322. Answers matched throughout. The combined saving was 6.1%. A hot list is useful only to the extent that traffic reuses it.

**Stress control.** With 4 MiB and 8 speculative reads the budget arm stopped on 101 questions, used 1,173 GETs and changed 7 answers. Macro F1 fell from 19.2124% to 19.1384%. Combined stopped on 18, used 707 GETs in 523.0 ms and changed one answer (ID 4) without changing the aggregate score. Do not infer answer equality from a matching score.

**Quality.** The baseline had 21/150 exact answers with 19.2124% macro F1. This measures cost on a limited slice. The first direct-first prototype dropped to 20 exact before we added direction and witness agreement after inspecting mistakes. These questions are development data. The history split tests vocabulary coverage only.

**Memory.** In three separate one-arm processes per mode on disk at 64 MiB, median peak RSS including initialization was 89.6 MiB baseline, 90.2 direct, 100.7 selected entity, 90.8 budget and 96.9 combined. With all IRIs the entity and combined medians were 100.2 and 116.3 MiB. Peaks vary substantially across fresh processes. Retained index bytes are a separate measurement. RustFS sampled peak RSS had a median of 171.0 MiB across five shared server series with about 30 ms sample spacing. The server served all arms, so this is not a per-arm attribution.

## Reproduce

Start with the [frozen replay directory](ZIPPER.md#repeat-the-replay). The pinned [summary](evidence/answer-cost/summary.json) lists SHA-256 digests, model identity, setup, output differences and memory samples. [Per-run counters](evidence/answer-cost/runs.csv) and [per-question measurements](evidence/answer-cost/questions.csv.gz) cover 29,250 graded executions. The answer digest uses a sorted multiset of RDF strings encoded as compact UTF-8 JSON. The history rows include warmup. Filter to positions 76 through 150 for reported history values.

```sh
cargo build --locked --release --bin s3graph --example public_kb
bin="$PWD/target/release/examples/public_kb"
test -d "$D/filters" || "$bin" "$D" full-filters
printf '%s\n' 'SELECT DISTINCT ?iri WHERE { { ?iri ?p ?o } UNION { ?s ?p ?iri } FILTER(isIRI(?iri)) }' > "$D/all.rq"
target/release/s3graph query "$D/data" "$D/all.rq" --union |
  jq -r '.Select.rows[][0] | .[1:-1]' | LC_ALL=C sort -u > "$D/all.iri"

for rotation in 0 1 2; do
  for cache in 64 4; do
    out="all-$cache-$rotation"
    "$bin" "$D" answer-cost "$out" --rustfs --rotation "$rotation" \
      --cache-mib "$cache" --probe-reads 128 --vocabulary "$D/all.iri"
    for arm in baseline direct entity budget combined; do
      "$bin" "$D" grade-live qald-test.json "$out/$arm.jsonl" "$out/$arm"
    done
  done
done
```

Use new output paths. The RustFS arm requires a private HTTPS endpoint at 127.0.0.1 with the pinned objects, standard AWS variables, AWS_CA_BUNDLE, QA_BUCKET and QA_PREFIX. Omit `--rustfs` for disk. Omit `--vocabulary` to index the ranked endpoints and use rotations 0 through 4 for the five-round series. Use `--probe-reads 8 --cache-mib 4` for the stress series. Pass a file of bare IRIs, one per line, for a custom vocabulary. For the history control take only named subjects and objects from the ranked positions in the first 75 frontier records. To measure process memory separately run one arm at a time with `--arms entity` under `/usr/bin/time -l` on macOS.
