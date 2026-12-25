# Overlapping INSERT batches and graph compaction

[Transaction API](TRANSACTIONS.md) · [Writer](src/tx/filter.rs) · [Isolated samples](evidence/overlap/runs.jsonl.gz) · [Paired samples](evidence/overlap/paired.jsonl.gz) · [Summary](evidence/overlap/summary.json)

This report predates the default B+ tree insert check. See the
[three-way replay](MEMBERSHIP.md) for results with the activity index
enabled in every writer. In current builds, explicitly pass
`--insert-filter-mib 0` for the segment-only control.

The captured `did:dkg:context-graph:agents` graph had 203,882 visible
quads at version 251. Its 133 active segments contained 1,833,886 physical
SPO rows, counting each triple once before permutations. The replay
applied 133 INSERT DATA batches and three observed DELETE DATA operations,
in version order. Twenty-three physical rows were masked. The initial
capture predates the whole-segment check. The control uses that check
from commit `c331530` with the same reader as the exact writer. All
measurements use the local filesystem on an Apple M3 with 16 GiB RAM,
macOS 15.5, Rust 1.93.0 and the release profile. No S3 latency is inferred.

## Retained graph and replay

| Layout | Active bytes | Segments | Physical rows | Visible quads |
| --- | ---: | ---: | ---: | ---: |
| Original v251 | 26,333,239 | 133 | 1,833,886 | 203,882 |
| Replay with identical segment reuse | 15,537,001 | 89 | 1,065,513 | 203,882 |
| Replay with exact filtering, 64 MiB target | 3,309,647 | 63 | 203,905 | 203,882 |
| Graph compaction after any of the above | 3,275,759 | 1 | 203,882 | 203,882 |

Active bytes include all three indexes, dictionaries, masks' underlying rows
and segment metadata. Collection, retained history and receipt pages are
accounted for separately. Exact filtering eliminated 1,629,981 candidate
rows in this replay. It saved 78.7% of active bytes relative to whole-segment
reuse. Subsequent compaction saved only another 33,888 bytes on this graph
but reduced the number of segments to one. Compaction of the original
saved 87.6% of active bytes. The SHA-256 of the sorted SELECT row digests
was `71573070f36f40e72502109ac127f4e4a799bb6424b6b8c26bb6919bd9bb4a8c`
in all these layouts.

## Cost

Wall time varied with other activity on this machine. The primary timing
comparison alternated the two writers after each input, reversing the
initial order across four runs. Each number below is the sum of transaction
latencies, in milliseconds. The median of each column is taken separately.

| Paired replay | Segment reuse | Per-triple check |
| --- | ---: | ---: |
| 1 | 6,489.08 | 5,814.76 |
| 2 | 5,942.02 | 5,203.78 |
| 3 | 5,826.23 | 5,156.64 |
| 4 | 5,823.70 | 5,128.68 |
| Median of all 136 operations | 5,884.12 | 5,180.21 |
| Median of the 133 inserts only | 5,813.93 | 5,116.37 |

The filter finished the paired workload about 12% sooner. There is no
reason to expect this ratio for a fresh, non-overlapping stream.

For memory and I/O, each writer ran in its own process in a second series
of four replays. Medians use decimal MB and binary MiB. The filter trades
26.65 MiB of additional peak process memory here for lower write volume.
A 64 MiB cache budget does not cap process memory.

| Per replay, isolated processes | Segment reuse | Per-triple check |
| --- | ---: | ---: |
| Total elapsed inside updates | 5,693.57 ms | 5,267.50 ms |
| Peak process RSS | 49.72 MiB | 76.37 MiB |
| Database reads, including verification | 1,385 | 1,272 |
| Database bytes read | 21.31 MB | 8.20 MB |
| RDF object reads | 414 | 332 |
| Database writes | 361 | 335 |
| Database bytes written | 16.43 MB | 3.98 MB |
| Final database with history | 16.42 MB | 3.97 MB |
| Post-replay SELECT plus row hashing | 1,698.68 ms | 705.91 ms |
| RDF reads for that SELECT | 622 | 167 |

The post-replay SELECT runs in another process with the snapshot already
open. Its timer includes hashing individual rows and excludes sorting the
hashes and computing their final digest. Commit I/O counts local operations.
There were no network GETs or PUTs. Acknowledged bytes include repeated
HEAD replacements, so they can exceed the final directory size. The replay
directories contain only the graph under test.

### Cold versus warm membership

Each process started from the same compacted v251 copy after collection
and submitted these five 10,000-row probes in order. Existing terms came
from the first 10,000 SELECT rows. New terms used a synthetic IRI namespace.
Both strategies finished with the same 213,883 rows and digest in each pair.

| Input | Segment ms | Filter ms | Segment RDF bytes written | Filter RDF bytes written |
| --- | ---: | ---: | ---: | ---: |
| Existing subset, first use | 42.48 | 97.50 | 163,105 | 0 |
| Repeat that subset | 29.39 | 27.32 | 0 | 0 |
| 9,999 existing and one new | 39.29 | 36.20 | 167,853 | 552 |
| All new | 32.26 | 33.56 | 27,603 | 27,603 |
| Repeat the new batch | 23.07 | 22.07 | 0 | 0 |

The first exact check read 2,337,243 RDF bytes to build membership.
The existing segment path encoded and wrote the subset because the larger
segment had a different identity. The repeat found it unchanged. Zero RDF
bytes still entails a receipt and a version publication. Small timing gaps
are sensitive to scheduling. Enable filtering selectively for sustained
overlap where the working set fits, especially after initial compaction.

### Cost of compacting just this graph

| Input | Time | Peak RSS | RDF reads | Total written | With history | After GC |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Original v251 | 494.35 ms | 65.20 MiB | 90 | 3.32 MB | 32.49 MB | 3.99 MB |
| Segment replay | 497.64 ms | 62.16 MiB | 90 | 3.28 MB | 19.70 MB | 3.37 MB |
| Filtered replay | 235.05 ms | 60.08 MiB | 64 | 3.28 MB | 7.25 MB | 3.34 MB |

The original directory includes all graphs. It grew from 29.18 MB to
32.49 MB when a new compacted version was published. A separate collection
on disposable copies retained one version. That reclaimed historical
objects across all graphs in the database.
All other graph segments remain addressable. A shared object can remain
live for another graph even after its selected segment has been rewritten.

## Later snapshot

A [separate check](evidence/overlap/rebuild.json) used a read-only export
of version 3074. The activity version and byte count agreed before and
after the export and matched the response version. The query was

```sparql
CONSTRUCT { ?s ?p ?o } WHERE {
  GRAPH <did:dkg:context-graph:agents> { ?s ?p ?o }
}
```

The existing graph used 124,825,182 active bytes. The N-Triples export
contained 204,558 lines and 34,692,748 bytes with no blank nodes. One
INSERT DATA into a new local graph of the same name produced a single
3,299,950-byte RDF segment. A SELECT of that segment reconstructed the
exact set of N-Triples lines. This is a rebuild of the visible RDF.
It measures neither in-place maintenance nor history reclamation on the
running database. No updates were submitted to it.

## What changed

The existing writer sorts and removes repeats within each batch. On blind
appends it also matches the encoded segment against unmasked segments of
the same graph. This is cheap for an exact repeat. A single changed triple
can make the entire segment different.

- `Database::compact_graph(id, graph)` rewrites just that graph in a new
  transaction. Pass an empty string for the default graph. Other graphs keep
  their segments and masks, even when they share a physical object with the
  selected graph. The compactor skips identical visible sections, decodes
  each section's dictionary once, translates SPO to graph-local IDs and
  unions the visible rows. It prunes unused terms before writing. The fast
  path targets 64 MiB of index memory and falls back to the existing
  streaming copy routine when that estimate is exceeded. The standard
  reader limits and the streaming fallback's deduplication limits still apply.
- `InsertFilter::new(bytes)` enables exact overlap checks for standalone
  `INSERT DATA` and N-Quads imports. It compares graph-scoped, canonical RDF
  terms. Local ID numbers from separate sections are never compared directly.
  The standard evaluator still handles general updates, including compound
  requests and DELETE/INSERT WHERE. The on-disk format is unchanged.
- A cache holds one graph. Its keys bind the graph name, section roots,
  encoded length, triple count and deletion mask. Each request checks
  the current transaction's catalog, including private writes. A new
  section is seeded with translated IDs before releasing the request,
  so the next request does not have to fetch the RDF it just wrote.
  Aborted and superseded segments disappear on the next check. A mask
  change invalidates the corresponding cached section. Remaining ID lists
  rebuild the union so a second copy of a triple remains visible.
- Term bytes and per-source ID lists are owned for the cache lifetime.
  The filter reads verified pages through the existing reader. It builds
  its remap once per distinct term and removes existing rows in place.
  It does not borrow the request body beyond the call. The byte setting
  estimates retained capacity including hash buckets. It excludes the input,
  transient maps, reader pages and allocator overhead. A cache miss can
  require a full read of the target graph. If the estimate exceeds the
  budget the writer can store overlaps using the ordinary append path.
  A read or validation failure aborts the transaction.
- A filtered transaction depends on the snapshot. Retrying after a confirmed
  conflict must recheck membership with the same request ID and input.
  Otherwise a concurrent DELETE could remove a row the inserter skipped.
  The server's existing retry loop handles this. With filtering enabled the
  server uses one shared mutex during update application, including staging,
  released before publication. High write concurrency and alternating graphs
  can be poor fits for this option. Reads do not take this lock.
- No background compaction or collection runs. Prior versions stay accessible
  until explicit retention changes. The existing skipped-byte metric tracks
  identical encoded segments only. A filtered row has no independent
  compressed size. `InsertFilter::apply` returns skipped input rows.

## Usage

Use a private copy and a new ID per operation. The single-call CLI builds
its cache from scratch. A long-lived handle can reuse it.

```sh
target/release/s3graph tx work/copy compact --graph urn:example --id merge-1
target/release/s3graph tx work/copy update --id batch-2 --insert-filter-mib 64 batch.ru
target/release/s3graph serve work/copy --insert-filter-mib 64
```

```rust
let mut filter = s3graph::tx::InsertFilter::new(64 << 20);
filter.update(&db, "batch-1", first_insert)?;
filter.update(&db, "batch-2", next_insert)?;
db.compact_graph("merge-1", "urn:example")?;
```

## Reproduction

The raw DKG snapshot is local and is not distributed here. The extractor
accepts a retained append history with monotone sparse deletion masks, one
named graph and at least 10,000 visible rows. It rejects removed or
reordered segments and blank labels that could change identity across
replayed requests. These restrictions concern the capture utility.
The database supports blank nodes.

Set `SNAPSHOT_COPY` to a private copy of the retained v251 database.
Use an unused `work/orig` directory in a fresh checkout. Do not use a live
database or hard links. The only GC calls below run inside new temporary
trial directories. Keep the copied history and reconstructed request files
private.

```sh
set -eu
umask 077
export GRAPH_IRI=did:dkg:context-graph:agents
mkdir -p work
test ! -e work/orig
cp -R "$SNAPSHOT_COPY" work/orig
cargo test --locked --release --lib tx::overlap_trials::extract -- --ignored --nocapture
sh benches/native/build.sh
runner="$PWD/target/release/bench-run"
"$runner" embedded overlap work work/runs.jsonl --arms segment,exact --trials 4
"$runner" embedded overlap work work/paired.jsonl --arms segment,exact --paired --trials 4
"$runner" report work/runs.jsonl work/paired.jsonl
```

The [extractor](benches/support/overlap.rs) reads retained versions and
reconstructs the captured physical INSERT batches and observed logical
DELETEs. It cannot reconstruct attempts that left no change in a segment
or mask. The [Rust harness](examples/overlap.rs) starts its update timer
before `begin` with SPARQL in memory and stops after the commit receipt.
It excludes input file reads, status, verification and collection. Per-run
totals sum the elapsed times of individual updates. I/O counters include
publication and read-back verification. The [Rust orchestrator](benches/native/src/embedded.rs)
uses POSIX wait4 for peak process RSS and CPU.
Runs are single-writer on the local filesystem, with no OS page cache flush.
The separate-process matrix alternates the order each round. The paired
matrix uses a shared process and reverses execution order after every
request. Never assign a shared-process RSS peak to just one of its writers.

Verification runs a complete SPARQL SELECT of the graph. It hashes each
row's three RDF terms with little-endian u64 length prefixes, rejects
duplicate rows, sorts the row digests and hashes the concatenation with
SHA-256. The harness checks the row count and digest against the original
snapshot after each replay and compaction. In round one it also reopens the
prior snapshot and checks the current view after collecting the old versions.
The probe results are compared to each other separately.
