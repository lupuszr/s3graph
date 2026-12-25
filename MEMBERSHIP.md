# Filtering overlapping inserts through the membership tree

[Writer](src/tx/membership.rs) · [Transaction rules](TRANSACTIONS.md#checking-individual-triples) · [Activity coverage](ACTIVITY.md) · [Summary](evidence/membership/summary.json)

Standalone INSERT DATA and N-Quads use the graph's persistent B+ tree by
default. On this high-overlap replay, the tree avoided 83.7% of the RustFS
GETs and 78.7% of the active RDF bytes compared with whole-segment reuse.
Compared with the one-graph RAM filter, the tree reduced GETs by 44.1% and
client peak RSS by 15.5%. Their elapsed times overlapped.

## Controls and result validation

All three writers used the same release executable and maintained the same
activity index. The controls change how a writer detects existing triples.

| Mode | CLI and server | Rust |
|---|---|---|
| Segment | `--insert-filter-mib 0` | `InsertFilter::new(0)` |
| RAM | `--insert-filter-mib 64` | `InsertFilter::new(64 << 20)` |
| Tree | Omit the option | `Transaction::apply`, `insert_nquads`, `Database::update` |

Each run started from empty storage and replayed the same 133 INSERT DATA
and three DELETE DATA operations reconstructed from the retained v251
`agents` history. The [capture procedure](OVERLAP.md#reproduction) recovers
physical insert batches and visible mask transitions. It cannot recover
original requests that produced neither. The 136 ordered files contain
310,454,572 bytes. SHA-256 of the concatenated binary SHA-256 hashes in
filename order was `53a2fd77dff219730fcb5556825cce2d39221c72c66e49dd13b34ef4a8244bbc`.

A separate process reopened the database and streamed a full SPARQL SELECT.
It rejected duplicate rows and compared sorted length-prefixed RDF term
digests with the original snapshot. **All 33 replays** (12 interleaved disk,
12 isolated disk, nine RustFS) returned 203,882 quads with digest
`71573070f36f40e72502109ac127f4e4a799bb6424b6b8c26bb6919bd9bb4a8c`.
Both per-triple checks skipped 1,629,981 input rows. The resulting 63
segments contained 203,905 physical rows including 23 masked rows.
The segment control retained 89 segments with 1,065,513 physical rows.

## RustFS over HTTPS

[Raw per-operation data](evidence/membership/rustfs.jsonl.gz) · [Runner](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/overlap_rustfs.py)

Medians of three isolated single-writer runs per mode, rotating the starting
mode each round. A disposable RustFS 1.1.0 process served a fresh local
directory over loopback HTTPS. RSS is the high-water mark of the s3graph
client process. Server memory is excluded. The timer runs from transaction
begin through commit with the SPARQL input in memory. It excludes startup,
file loading, the final verification SELECT and cleanup. I/O counts include
transaction pins and object verification. MB is decimal, MiB is binary.

| All 136 operations | Segment | RAM | Tree |
|---|---:|---:|---:|
| Elapsed, s | 17.990 | 14.923 | 15.446 |
| Min–max, s | 17.363–18.412 | 14.812–15.504 | 15.065–15.550 |
| Peak client RSS, MiB | 79.53 | 95.02 | 80.27 |
| GET | 6,155 | 1,791 | 1,001 |
| GET for RDF | 414 | 332 | 328 |
| GET for other objects | 5,741 | 1,459 | 673 |
| Read, MB | 44.94 | 16.36 | 11.15 |
| PUT | 519 | 493 | 493 |
| DELETE | 136 | 136 | 136 |
| RustFS writes, MB | 21.37 | 8.68 | 8.68 |
| Retained including history, MB | 21.36 | 8.66 | 8.66 |
| Active RDF, MB | 15.54 | 3.31 | 3.31 |

The 133 inserts alone took 17.649 / 14.624 / 15.130 s with
5,794 / 1,491 / 701 GETs. The tree's 63 RDF GETs for inserts verified the
63 newly uploaded RDF objects. Their combined read size exactly matched
3,309,647 written bytes. No graph scan was needed to initialize a hash
table. The remaining 300 tree GETs belonged to the three DELETE operations.
The RAM and tree modes performed the same number of PUTs. Even a request
with no new triples still publishes its receipt, version and HEAD.

The tree saved 790 GETs relative to RAM. Its median elapsed time was
3.5% longer, with overlapping ranges over just three runs per mode.
A single local backend cannot establish performance
over a remote network. No publication conflicts occurred in this serial
replay. See the [concurrent HTTP benchmark](OVERLAP_CONCURRENCY.md) for
multiple clients sharing a single HEAD. All 2,076 remaining trial objects
were deleted and the nine trial prefixes were verified empty before bucket
and process teardown.

## Local filesystem

[Interleaved runs](evidence/membership/paired.jsonl.gz) · [Isolated runs and probes](evidence/membership/runs.jsonl.gz)

Four runs per mode, timing each transaction independently.
Interleaved runs rotated the writer order on every operation. RSS came from
separate processes. Each figure is a median of per-run totals. OS caches
were left intact. Hardware was an Apple M3 running macOS 15.5 and Rust 1.93.0.

| Measurement | Segment | RAM | Tree |
|---|---:|---:|---:|
| Interleaved 133 inserts, s | 7.024 | 5.637 | 5.633 |
| Interleaved all 136, s | 7.105 | 5.715 | 5.712 |
| Isolated all 136, s | 7.054 | 5.710 | 5.704 |
| Isolated peak RSS, MiB | 72.84 | 87.43 | 66.05 |
| Read calls | 6,155 | 1,791 | 1,001 |
| Written, MB | 21.37 | 8.68 | 8.67 |
| Post-replay SELECT and row hashing, ms | 1,614 | 683 | 686 |
| Graph compaction, ms | 461 | 215 | 215 |

The following five 10,000-row requests ran sequentially in a fresh process
on a compacted copy of v251. Each strategy started from the same indexed
copy. Building the index once on that older compacted fixture took 1.673 s
and wrote 2.41 MB of metadata. This cost is separate from the probe times.
New databases build membership incrementally. The storage table above
includes index and retained history costs in total storage.

| 10,000-row disk probe, ms | Segment | RAM | Tree |
|---|---:|---:|---:|
| Existing subset, cold | 51.02 | 98.19 | 30.87 |
| Repeat that subset | 30.61 | 29.42 | 29.70 |
| 9,999 existing and one new | 49.31 | 39.10 | 37.95 |
| All new | 38.11 | 41.11 | 39.16 |
| Repeat the new batch | 24.71 | 24.74 | 24.74 |

The cold probe took seven reads with the tree versus 412 with RAM.
The RAM filter read 2,337,243 RDF bytes and the tree read none.
The all-new probe was 2.8% slower with the tree than with segment reuse.
All three strategies wrote the same 27,603 RDF bytes on that probe.
Fresh, non-overlapping ingestion can favor the explicit segment control.

## Reproduction

Follow the [capture instructions](OVERLAP.md#reproduction) on an isolated
copy through the extraction step. Keep `orig/` and `inputs/` private.
Set `RUSTFS_BIN` to a local [RustFS 1.1.0](https://github.com/rustfs/rustfs/releases/tag/1.1.0) executable.
The macOS aarch64 release archive used here had SHA-256
`952482d9a68feab924efd9e42ca6c7eecca3235c53f424a1b97a12c63662efb4`.
The RustFS runner requires OpenSSL on PATH. It generates temporary credentials,
a private CA and a fresh bucket. All storage operations are restricted to
the temporary loopback instance. Run the stages sequentially.

```sh
set -eu
umask 077
export GRAPH_IRI=did:dkg:context-graph:agents
sh benches/native/build.sh
out=$(mktemp -d work/membership.XXXXXXXX)
runner="$PWD/target/release/bench-run"
"$runner" embedded overlap work "$out/paired.jsonl" --paired --trials 4
"$runner" embedded overlap work "$out/runs.jsonl" --trials 4
"$runner" embedded overlap work "$out/rustfs.jsonl" --rustfs "$RUSTFS_BIN" --trials 3
"$runner" report "$out"/*.jsonl --html "$out/summary.html"
```

The raw data use `segment`, `exact` and `indexed` for the three columns.
The RustFS archive contains request counts and byte totals per operation.
Each sample has a fresh request ID within its database. Synthetic cold and
warm probes are disk-only. The same private capture is required to repeat
the replay. The [migration notes](benches/native/README.md) link to the original summary code.
