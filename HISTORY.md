# Persistent catalog and time travel

This comparison predates shared caching and catalog routing. The history
harness keeps those options off. See [GET costs](GET_COST.md) for the
newer six-way comparison and incremental maintenance.

The [new writer](src/tx/history.rs) publishes changed paths of four
persistent B+ trees in one immutable pack. A reader selects a retained
version or a logical UTC instant, then reads the active graph and segment
metadata for that view. The older writer serialized the entire catalog
and the entire receipt table on every commit and walked the parent chain
to reach older versions.

[CLI and Rust API](TRANSACTIONS.md#time-travel) · [Binary layout](TRANSACTIONS.md#persistent-catalog-pack) · [Harness](benches/support/history.rs) · [Full manifests](evidence/history-full.jsonl) · [Persistent trees](evidence/history-tree.jsonl)

## Fixture and checks

Three fresh databases per format and backend on Apple M3, macOS 15.5,
Rust 1.93.0, release mode. Disk and HTTPS loopback MinIO ran separately.
The first commit writes 97 named graphs with one triple each. Each of
128 subsequent commits adds one integer value to the same subject in the
same hot graph. This gives 129 versions and 225 segments at HEAD. There
is no compaction between appends. This is a deliberately fragmented
synthetic workload with small RDF objects.

The harness opens versions 129, 128, 65 and 1, in that order, each with
a new reader and no shared metadata cache. It executes the same SELECT
twice per open and checks every sorted RDF binding, including datatype,
against generated values 1 through the selected version. A separate ASK
checks a stable graph. Both writers passed all checks.

```sparql
SELECT ?v WHERE { GRAPH <urn:hot> { <urn:s> <urn:value> ?v } }
```

Both runs replay the first request by ID and retain only the newest
three versions. The harness checks that version 1 is inaccessible, its
receipt still works, and all three remaining views give the expected
counts. The tree run additionally opens the four logical timestamps,
checks a two-value diff, restores v127 as v130, retries the restore,
compares both versions and collects again with retention one. The
restored view still returns all 127 values.

## Write cost

Per-operation medians across 384 single-triple appends per backend and
format, excluding the initial seed. Read and written bytes are client
payloads. The MinIO numbers include the reader/writer pin, verification,
HEAD replacement and pin release. See [accounting](TRANSACTIONS.md#writes).

| Backend | Format | ms | Read B | Written B | GET / PUT / DELETE |
| --- | --- | ---: | ---: | ---: | ---: |
| Disk | Full | 31.278 | 41,579 | 21,222 | — |
| Disk | Tree | 29.750 | 12,393.5 | 5,816 | — |
| MinIO | Full | 7.141 | 41,587 | 21,232 | 4 / 4 / 1 |
| MinIO | Tree | 6.507 | 12,399.5 | 5,833 | 6 / 4 / 1 |

Median **totals per 128 appends** on MinIO fell from 2,735,491 to
748,148 B written (−72.7%) and from 5,359,098 to 1,553,100 B read
(−71.0%). This counts traffic, including overwritten HEADs and temporary
pins. Physical storage depends on retention, object overhead and sharing.
GETs increased from 512 to 708. Both issued 512 PUTs and 128 DELETEs.
The tree stores all changed paths in one PUT, but fetching unchanged
pages outside the latest pack can cost extra GETs.

| Append numbers | Full written B | Tree written B | Full ms | Tree ms |
| --- | ---: | ---: | ---: | ---: |
| 1–32 | 13,713.5 | 4,466 | 6.236 | 5.509 |
| 33–64 | 19,034 | 5,746.5 | 7.429 | 6.748 |
| 65–96 | 23,824.5 | 6,641 | 7.288 | 6.389 |
| 97–128 | 29,104 | 6,295.5 | 7.181 | 7.185 |

Each interval uses the median of 96 MinIO observations. Page splits,
compression and receipt paths change the amount written. In the final
interval lower bytes gave essentially unchanged latency. A [separate
small catalog test](TRANSACTIONS.md#measurements) showed an increase from
1,933 to 2,520 B per insert. The tree has fixed reference and page costs.

## Snapshot open

These medians include HEAD lookup, remote pin creation, the selected
catalog and reader setup. SELECT and release are excluded. The previous
writer fetched one manifest per step back. Version lookup in the new
writer follows a path in the history tree. Total open cost still depends
on the number and placement of active graph and segment pages.

| Version | Disk full ms | Disk tree ms | MinIO full ms | MinIO tree ms | GETs full → tree | MinIO read B full → tree |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 129 | 1.110 | 1.547 | 2.441 | 20.689 | 2 → 9 | 31,167 → 29,326 |
| 128 | 0.670 | 1.325 | 2.818 | 2.853 | 3 → 10 | 62,541 → 34,635 |
| 65 | 15.121 | 1.364 | 31.542 | 2.793 | 66 → 8 | 1,672,539 → 29,632 |
| 1 | 23.611 | 1.004 | 52.505 | 2.368 | 130 → 4 | 2,655,543 → 19,677 |

The first parallel read of shared pages occurs when opening v129 in
the tree trial. Its three MinIO open times were 80.859, 14.350 and
20.689 ms. The later timestamp pass revisited v129 in 2.527 ms with
the same 9 GETs. It used the same client after earlier reads. The
benchmark does not isolate the cost of connection setup, scheduling,
server caching or reader initialization. The latest-version regression
is included in the totals below.

| Version | By timestamp, disk ms | By timestamp, MinIO ms | GETs |
| ---: | ---: | ---: | ---: |
| 129 | 1.023 | 2.527 | 9 |
| 128 | 1.003 | 2.735 | 10 |
| 65 | 0.797 | 2.610 | 8 |
| 1 | 0.792 | 2.031 | 4 |

## Opening and running the first SELECT

These are medians of paired times within each trial. Snapshot close, the
separate ASK and answer validation are outside the timing window.

| Version | Disk full ms | Disk tree ms | MinIO full ms | MinIO tree ms |
| ---: | ---: | ---: | ---: | ---: |
| 129 | 5.074 | 5.869 | 45.595 | 57.170 |
| 128 | 4.885 | 4.757 | 17.212 | 14.629 |
| 65 | 16.833 | 3.529 | 38.618 | 8.524 |
| 1 | 23.721 | 1.115 | 52.841 | 2.687 |

At HEAD, the SELECT itself still performs 129 data GETs for 77,829 B in
both formats. Each one-triple append created a separate segment. The
index speeds up access to old metadata while data fragmentation persists.
Repeating the HEAD query on the same reader used zero GETs, with MinIO
client medians of 0.877 ms full and 0.663 ms tree. On disk these were
0.792 and 2.180 ms. OS and server caches were left in place. These small
trials do not establish tail latency or WAN performance.

## Recovery, retention and memory

| Operation | Format | Disk ms | MinIO ms | GET / PUT / DELETE | MinIO read / written B |
| --- | --- | ---: | ---: | ---: | ---: |
| Replay v1 ID at v129 | Full | 4.605 | 2.335 | 2 / 1 / 1 | 31,167 / 6 |
| Replay v1 ID at v129 | Tree | 4.605 | 1.668 | 2 / 1 / 1 | 6,211 / 6 |
| Keep latest three | Full | 28.124 | 96.682 | 8 / 1 / 126 | 196,559 / 96 |
| Keep latest three | Tree | 27.254 | 80.041 | 28 / 1 / 110 | 159,925 / 96 |
| Restore v127 as v130 | Tree | 20.177 | 5.852 | 12 / 3 / 1 | 38,110 / 2,678 |

GET includes LIST. Restore reused the existing RDF objects. Shared pages
kept additional packs live after GC. The receipt table keeps growing
independently of the snapshot retention policy.

| Client process | Peak RSS B | Peak physical footprint B |
| --- | ---: | ---: |
| Disk full | 22,544,384 | 7,554,368 |
| Disk tree | 13,729,792 | 8,521,216 |
| MinIO full | 28,803,072 | 10,356,288 |
| MinIO tree | 20,725,760 | 13,895,360 |

macOS `/usr/bin/time -l` covered each full three-trial client process,
including setup and cleanup. The tree client did additional timestamp,
diff and restore checks. RSS fell while physical footprint grew. No
hard process limit was enforced. The server was outside the measurement.

## Reproduction

The recorded control used the pre-change release executable with the
same workload. A test-only control retained in this checkout writes
`R226TXN1` full manifests and uses the parent-chain reader. It helps
reproduce the comparison without switching production formats. It uses
the current binary's reader and test runner, so exact timings can differ.

```sh
cargo bench --locked --bench history -- disk
S3GRAPH_HISTORY_BACKEND=disk cargo test --locked --release --lib \
  tx::tests::full_manifest_control -- --ignored --exact --nocapture
```

For the remote pair, supply the [private local MinIO environment](benches/README.md#local-minio-matrix)
with an existing unversioned test bucket. Only `https://127.0.0.1:9000`
is accepted. Each trial creates an isolated random prefix, cleans it
and verifies an empty listing. The recorded runs passed those checks.

```sh
cargo bench --locked --bench history -- minio
S3GRAPH_HISTORY_BACKEND=minio cargo test --locked --release --lib \
  tx::tests::full_manifest_control -- --ignored --exact --nocapture
```

Capture stdout and select lines starting with `{` for JSONL. For
process memory, use `cargo bench --locked --bench history --no-run`
and run the printed executable directly under `/usr/bin/time -l` with
either `disk` or `minio`. Cargo and rustc are then outside the sample.
