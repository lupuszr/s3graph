# Multi-graph write experiments

These switches are opt-in. Start on an empty directory or a fresh S3 prefix.
For example, to enable all four on a new local store:

```sh
s3graph serve ./trial --shared-inserts --direct-move --parallel-publish --defer-fold
```

The corresponding Rust API is:

```rust
use s3graph::tx::Database;

let graphs = Database::local("./trial")?
    .into_shared_inserts(None)?
    .with_direct_move(true)
    .with_parallel_publish(true)
    .with_deferred_fold(true);
```

Use `into_graph_store()` for the ordinary layout. A changes the persistent
layout. A current reader recognizes it on reopening. Run this build on all
participants before enabling A or B. A cannot be enabled on an existing
tombstone layout, or combined with split prefixes or the delta directory.
B, C and D can be switched independently for each writer. Existing segments,
including relocated ones, remain readable with the three switches off.

## What changes

* **A — One shared insert.** The streaming INSERT DATA path can publish
  2–64 graph groups in one conditionally created `R226INS3` object. There
  is one catalog and a distinct extent per segment. Names, dictionary IDs,
  masks and occurrence identity stay local to their graph or section. The
  existing 1 GiB object budget includes the envelope, catalog and checksum.
  The 32 MiB staging threshold is configurable with `S3GRAPH_MAX_CHUNK_BYTES`.
  The insert filter and unsupported update shapes use ordinary evaluation.
  The gate magic is `R226GMS1`. A physical receipt uses the reserved graph
  key of 32 bytes of 0xfd and a domain-separated request hash. A persisted
  snapshot uses state 4 in the existing 65-byte graph/request/state entry for
  each live alias. A graph-local change consumes only its alias. Other graphs
  still refer to the same receipt. Discovery uses the full delta prefix even
  for a single graph. The reader caches up to 1,024 verified graph lists.
* **B — MOVE.** Match the parsed algebra of a full named-graph identity
  transfer. After a silent drop and fresh INSERT into a staging graph,
  write directly to the destination. For an already populated source,
  relink eligible sections with their deletion masks and recompute
  destination membership. A moved part sets bit 30 of the little-endian
  length field. After the optional packed extent it adds a 16-byte fresh
  occurrence ID, a u16 little-endian length and the original dictionary
  graph IRI in UTF-8. No alignment bytes or new fields per triple. Readers
  check the original dictionary name while returning the logical name.
  Repeated moves preserve the physical name. A previous remove cannot mask
  a new occurrence. Inline payloads can require verified promotion. Packed
  locations, empty or missing sources, over-budget transfers and more
  general updates keep evaluator semantics. Membership work can still read
  the source. This is not a constant-time rename.
* **C — Parallel preparation.** Prepare up to four independent changed
  graph branches at a time, alongside the request receipt. Visibility still
  requires successful publication of the complete snapshot under the fence.
  No early HTTP acknowledgement.
* **D — Deferred folding.** Keep unconsumed inserts external for blind appends
  and unconditional resets. An operation depending on the previous contents,
  such as an arbitrary DELETE/INSERT WHERE, retains normal folding. The work
  can move to a later read or update. Explicit `compact_inserts()` remains
  available.

## Workload

Local MinIO over HTTPS with a 25 ms delay on each S3 request. The control
is the graph MVCC path from 5495fbb with the four switches off, in the same
release binary as the other five runs. The private fixture has 732,253
input records and 16,404 named graphs. Four uploads initialize the seed.
Each run uses a fresh copy, server and prefix. The client sends one
request at a time and waits for its reply. There is no client batching.

The short test applies three consecutive saves of 12 SPARQL documents.
Request 3 inserts into two graphs. Request 4 resets a staging graph,
inserts and moves it. The longer run cycles the same 36 documents until
256 requests, with a distinct idempotency key per request. Order by round:
baseline/all/A/C/B/D, B/D/C/A/all/baseline, C/A/baseline/D/B/all.
After each run a restarted server opens the captured snapshot. It must
match the reference result count and digest for all 28 affected named
graphs (527,785 rows after three saves or 527,783 after 256 requests).
The workload and RDF results stay private.

All cells are medians of three runs. For the short test compute the median
of the three saves inside each run first. P95 uses nearest rank within each
series, so with 12 requests it is the slowest request. Time includes the
HTTP round trip up to acknowledgement, excluding startup, fixture load,
snapshot creation and verification. GET includes LIST. Bytes are S3 body
bytes measured by the proxy. CPU and peak RSS cover the server process
including startup and all saves in that process, excluding MinIO and the
verification process. Local builds and tests overlapped some runs. Differences
of a few percent are inconclusive. These measurements do not establish
performance on a hosted object store.

## 12 requests per save

| Variant | Time (s) | Range (s) | Change | P95 (ms) | GET | LIST | PUT | Down (KiB) | Up (KiB) | RSS (MiB) | CPU (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 1.449 | 1.417–1.653 | +0.0% | 360.6 | 26 | 8 | 25 | 73.0 | 227.1 | 30.2 | 141 |
| A only | 1.410 | 1.286–1.746 | -2.7% | 335.4 | 25 | 7 | 18 | 113.2 | 141.1 | 26.7 | 143 |
| B only | 1.586 | 1.490–1.646 | +9.5% | 415.2 | 26 | 8 | 25 | 72.6 | 228.2 | 29.3 | 262 |
| C only | 1.526 | 1.347–1.532 | +5.4% | 363.6 | 26 | 8 | 25 | 72.6 | 227.9 | 28.4 | 152 |
| D only | 1.596 | 1.502–1.655 | +10.2% | 366.8 | 28 | 8 | 24 | 68.0 | 192.2 | 30.3 | 248 |
| A + B + C + D | 1.235 | 1.145–1.328 | -14.7% | 326.4 | 24 | 7 | 17 | 107.0 | 97.2 | 26.1 | 105 |

## 256 consecutive mixed requests

| Variant | Time (s) | Range (s) | Change | P95 (ms) | GET | LIST | PUT | Down (KiB) | Up (KiB) | RSS (MiB) | CPU (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 40.944 | 37.967–44.997 | +0.0% | 465.5 | 756 | 171 | 545 | 6,304.7 | 6,809.5 | 32.0 | 983 |
| A only | 32.236 | 28.982–33.464 | -21.3% | 358.7 | 600 | 149 | 404 | 9,367.9 | 4,436.2 | 31.9 | 767 |
| B only | 44.305 | 42.219–46.329 | +8.2% | 484.7 | 756 | 171 | 546 | 6,263.3 | 6,731.1 | 35.5 | 1468 |
| C only | 40.216 | 39.525–41.747 | -1.8% | 469.5 | 756 | 171 | 545 | 6,263.4 | 6,795.1 | 31.6 | 1031 |
| D only | 41.695 | 40.673–42.894 | +1.8% | 457.3 | 752 | 171 | 522 | 5,825.9 | 6,297.2 | 34.8 | 1043 |
| A + B + C + D | 30.463 | 29.805–32.161 | -25.6% | 354.7 | 598 | 149 | 378 | 8,818.1 | 3,253.0 | 28.6 | 816 |

## What explains the results

For request 3 the short-run median fell from 360.6 ms to
32.9 ms with A. The single shared receipt bypasses the
multi-graph barrier. For request 1 the corresponding times were
218.8 and 335.4 ms. In the second save all
three traces show four version reads on the baseline and seven with all four
features. On the longer run the LIST responses alone grew from
5.49 to 8.17 MB. Broader discovery explains the
increase in downloaded bytes despite fewer requests. C alone overlapped
three PUTs at peak. B's staging shortcut still pays for transaction
coordination. D shifts some work to subsequent operations.

[Per-run counters and request times](samples.json) and [medians](medians.json)
contain no query text, graph names or keys. Each operation tuple is
`[count, uploaded bytes, downloaded bytes]`. Resource values in the samples
are seconds and MiB. The medians use ms and MiB. A short run's RSS and CPU
are repeated for the three saves. Do not sum those fields.

## Historical comparison

An earlier run on the previous global MVCC engine took 25.315 s for the
same 256-request sequence. In that run graph MVCC took 46.579 s. The
current baseline took 40.944 s, so the full difference across runs is
not attributable to this patch. The current combined time is
20.3% higher than the historical global result.
All 24 long runs across both measurements submitted 557,964 request body
bytes per run and returned the same 527,783-row verification digest.

## Existing graph MOVE control

A separate test creates a named graph with 12,001 triples and a nonempty
destination. A fresh server executes only
`MOVE GRAPH <urn:a> TO GRAPH <urn:b>` under the same simulated delay.
Five runs per side alternate order by pair. Another restart checks the
exact set of 12,001 bindings, the destination predicate and graph,
the absence of old destination data and source triples, and replay with
the same idempotency key. Peak RSS includes server startup.

| Existing graph | Time (ms) | GET | PUT | Downloaded (B) | Uploaded (B) | RSS (MiB) | CPU (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Evaluator | 682.5 | 14 | 8 | 479,510 | 985,424 | 28.6 | 76.5 |
| Direct MOVE | 446.4 | 7 | 8 | 556,679 | 435,281 | 20.5 | 35.2 |

Across all five pairs, the data PUT shrank from 550,996 to 513 bytes.
The version object still cost 427,720–427,721 bytes. This limits the
savings from relinking. One direct MOVE took 796 ms, slower than any
of the five controls.

[Control samples](move.json). To reconstruct this synthetic input use
`<urn:s{i}> <urn:p> "{hex(sha256(decimal(i)))}"` for i = 0 through 11,999
in lexical subject order. Insert this set into `urn:a`, then use
`INSERT { GRAPH <urn:a> { <urn:extra> <urn:p> "ok" } } WHERE {}`
and the same pattern for `urn:b` with `urn:old` and `"old"`.

The main six-way benchmark includes the staging MOVE rewrite. During that
run the general MOVE path, repeated promotion checks and shared catalog
validation were finalized. The existing-graph control uses the final build.
A separate final-build check repeated the three saves per side and
verified both restarted snapshots. Times in ms were 2277.746, 1448.66, 1447.785
for the baseline and 1854.96, 1191.228, 1021.602 for all four. These
extra checks are excluded from the three-round medians.
