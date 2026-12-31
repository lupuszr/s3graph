# Per-graph routing on object storage

An opt-in layout for selective reads. A server can find the changes to one
known graph directly from a durable directory, even on its first query after
restart. No external database, global counter or early acknowledgement.

## Try it

Use a **fresh** local directory or S3 prefix. Keep all participants on a
build that recognizes the new gate. The older in-memory option and this
layout are mutually exclusive.

```sh
s3graph serve ./routed --shared-inserts --persistent-reverse-index
```

```rust
let graphs = s3graph::tx::Database::local("./routed")?
    .into_routed_inserts(None)?
    .with_fast_delta_discovery(true);
```

The default opener recognizes an existing routed store. Explicit
`into_shared_inserts` without the new option rejects the new gate. An
existing ordinary shared store cannot switch modes in place. Starting with
a partial directory would silently hide data. A plain B+ seed is still
supported on a fresh destination.

## Publication

A writer registers each possible location **before** publishing the single
immutable object. For example, an INSERT into A and B reserves the same
receipt ID in both directories. The writer sends these CAS operations in
groups of at most eight. The create-only PUT of the common receipt makes
both graphs visible. A direct graph update registers its epoch and slot
before the slot PUT. A removal registers its mask ID before its mask PUT.
Cross-graph updates using a barrier keep their private slots in the inherited
cut. They remain invisible until the gate changes.

Only the last directory page of a graph can grow. Writes use If-None-Match
for a missing page and If-Match with that page's ETag for an append. A
collision requires a fresh read. On disk the compare and atomic replacement
use the existing publication lock and durability protocol. An unsuccessful
or lost registration acknowledgement cannot publish RDF. A retry can
reuse a registration. If an immutable receipt won the conditional PUT,
the original intent and blank nodes still win.

A reservation alone is invisible. Readers check unconfirmed entries against
the immutable object. In particular they check that a shared catalog names
this graph, since two requests with the same ID can race with different
graph sets. The next successful append can persist previously verified
positive evidence. Crashed writers may leave pending entries. Their absence
is never cached and they can cost a probe on subsequent reads. Replays
across a page boundary can create duplicate candidates. The visible set is
keyed by event, independent of the number of registrations.

## Discovery and limits

* A single known graph starts with the appropriate slice of the inherited
  version vector, reads its directory and applies the existing consumption,
  epoch, restore and removal rules. Only full pages can be reused without
  revalidation. The last page is read fresh. A freshly discovered receipt
  can postdate another registration, so the reader observes the directory
  again and rechecks pending absences. After eight changing rounds it raises
  a retryable conflict. Gate checks still bracket the live read.
* A successful observation corresponds to the last directory read. Earlier
  pages are immutable. Each positive is either certified in that directory
  or was already known before the pass. Every remaining candidate was
  absent afterwards or belongs to a different graph. This relies on strong
  consistency and retention of receipt and slot keys. Never delete route
  pages manually. A missing page is indistinguishable from the end.
* The server uses this path for scoped live S3 reads and fixed-graph edits.
  A broad query, full snapshot, projection dependency or cross-graph barrier
  still discovers the complete cut. Numbered local reads preserve bookmark
  identity by checking the whole cut. Historical reads use the saved cut.
  Directory pages are not part of the version history.
* The index is bounded per page, not per graph. Cold work grows with the
  number of pages and pending entries of the selected graph. A full last
  page needs an extra request to check for a successor. The in-memory caches
  hold at most 128 pages, 1,024 tail hints and 8,192 positive witnesses.
  A reader still materializes the selected graph's live cut. There is no
  background directory compactor or automatic migration.

## Wire format

The new gate uses magic `R226GMR1`. Data, mask, slot and saved cut encodings
are unchanged. A directory key is `tx-gr-`, 64 lowercase hex characters of
the graph ID and 16 hex characters of the zero-based page number. Page
numbers are contiguous. Full pages freeze at 256 entries.

| Offset | Bytes | Value |
| --- | ---: | --- |
| 0 | 8 | ASCII `R226GRT1` |
| 8 | variable | 1–256 entries, decoded up to the checksum |
| length − 32 | 32 | SHA-256 of key bytes followed by the preceding page bytes |

Each entry starts with a tag byte. Bit 7 records a confirmed positive.
The low seven bits select the payload.

| Kind | Payload | Entry size |
| --- | --- | ---: |
| 0 | single-graph INSERT ID | 33 B |
| 1 | multi-graph INSERT ID | 33 B |
| 2 | removal ID | 33 B |
| 3 | 16-byte epoch and 8-byte little-endian slot ordinal | 25 B |

A single INSERT registration takes 73 B including page overhead. The
largest page is 8,488 B. There are no unused slots, alignment bytes or
per-triple fields. Decoding checks the key-bound digest and all entry
boundaries, then copies fixed-size IDs from a borrowed slice into the
bounded page cache. Appending rewrites the current partial page.

## Reproduction and measurement

The three variants use a single release binary with the four earlier
[wide write switches](../wide-writes/README.md) on. Use a new directory or
isolated S3 prefix for the persistent variant and the same logical seed.

| Label | Extra switch | Layout |
| --- | --- | --- |
| No index | none | ordinary shared INSERT |
| In memory | `--reverse-index` | ordinary shared INSERT |
| Persistent | `--persistent-reverse-index` | durable routes |

The HTTP server connects to local MinIO through a loopback HTTPS proxy
adding 25 ms per S3 call. The proxy records response/request body bytes and
method counts. GET in the JSON and chart includes LIST. The tables below
separate them. Storage time sums individual proxied request durations after
the delay, including overlapping requests. It is not wall-clock elapsed time.
No remote object storage was used.

The [previous experiment](../reverse-index/README.md) describes the inputs
and exact SELECT. Rebuild the same 1,083 INSERT objects on each layout.
Use a fresh s3graph process with the existing MinIO service for each cold
read, then three warm SELECTs on that process. Run three rounds with orders
persistent / memory / no index, memory / no index / persistent,
no index / persistent / memory. Check each answer and then check the reader
against a peer INSERT and DELETE. The three SELECT result sets in the peer
check must be [1], [1, 2] and [2].

Use the same three orders for short saves and reverse each order for the
long series. Use 732,253 records in 16,404 named graphs and an independent
copy of the preloaded seed per server. Each short run executes three
12-request saves sequentially. Each long run cycles through the same
36 requests until 256 updates have completed. Check the row count and
digest of a pinned read of the 28 affected graphs after restart. The
fixture, update texts and verification queries are private. The repository
contains aggregate measurements only. Setup, verification, snapshot creation
and shutdown are excluded from request timing. RSS and CPU include startup
and shutdown of each s3graph writer. Report medians across rounds, taking
medians of the three saves or three repeat SELECTs within each round first.
P95 uses nearest rank, which selects the maximum for 12 updates.

The Mac and MinIO were shared with other processes. Some local tests ran
concurrently. The first attempt lacked the local verification helper. A
later write run stopped at an HTTP timeout under heavy machine load. Its
prefix was cleaned, then all variants were run from scratch with a 180 s
client timeout. The aborted runs are excluded. Latency, especially the cost
of LIST, varied across rounds. Use the request counts and bytes to interpret
the mechanism.

### Concurrency and failure checks

* In an isolated MinIO prefix the proxy rejected a shared receipt PUT after
  both graphs had registered the receipt. The HTTP write failed, both
  graphs were empty after restart, and retrying the same ID succeeded.
* Four independent HTTP servers then issued eight two-graph INSERTs each
  with 5 ms injected per S3 request. There were 64 successful directory PUTs
  and 65 rejected conditional attempts (HTTP 412). All 32 data receipts
  were committed exactly once. The two graphs contained the same values
  after a replay. No discovery LIST was needed. Two further INSERTs with
  `S3GRAPH_S3_IF_MATCH=unquoted` passed a proxy check rejecting quoted
  validators. This tests the option on MinIO, not another S3 provider.
  A cold reader returned all 35 expected values in each graph.
* Local tests cover stale writers spanning two pages, restart, an abandoned
  slot or mask, mismatched ID ownership, protection against torn reads,
  digest corruption, compaction, restore, GC and pinned versions.

## Results

All times are milliseconds. The range spans the three round medians. GET excludes LIST in this table.

| Operation | Index | Time | Range | GET | LIST | PUT | Download (B) | Upload (B) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| First SELECT | No index | 1,618.47 | 1,290.61–1,723.74 | 35 | 4 | 0 | 913,929 | 0 |
| First SELECT | In memory | 355.66 | 322.73–625.80 | 35 | 4 | 0 | 100,141 | 0 |
| First SELECT | Persistent | 150.22 | 146.69–177.03 | 5 | 0 | 0 | 2,491 | 0 |
| Repeat SELECT | No index | 654.22 | 419.92–1,981.48 | 2 | 4 | 0 | 840,996 | 0 |
| Repeat SELECT | In memory | 127.15 | 108.06–181.99 | 2 | 2 | 0 | 13,684 | 0 |
| Repeat SELECT | Persistent | 84.33 | 82.58–91.77 | 3 | 0 | 0 | 233 | 0 |
| 12 updates | No index | 1,444.40 | 1,161.49–1,881.61 | 17 | 7 | 17 | 109,555 | 99,514 |
| 12 updates | In memory | 1,885.20 | 1,569.00–2,092.75 | 17 | 13 | 17 | 59,739 | 99,512 |
| 12 updates | Persistent | 1,957.85 | 1,635.80–1,976.64 | 23 | 1 | 29 | 34,724 | 105,323 |
| 256 updates | No index | 62,912.96 | 61,949.46–87,653.61 | 449 | 149 | 378 | 9,029,839 | 3,331,797 |
| 256 updates | In memory | 43,318.08 | 38,637.43–75,556.48 | 449 | 276 | 378 | 4,676,545 | 3,331,176 |
| 256 updates | Persistent | 43,588.94 | 42,061.22–43,760.14 | 576 | 22 | 634 | 2,267,503 | 3,821,477 |

The following resources cover the s3graph process. The storage service is excluded. The last two columns count requests for the new routing pages only.

| Operation | Index | P95 (ms) | CPU (ms) | Peak RSS (MiB) | Route GET | Route PUT |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 12 updates | No index | 342.36 | 112.7 | 22.3 | 0 | 0 |
| 12 updates | In memory | 492.89 | 124.3 | 23.8 | 0 | 0 |
| 12 updates | Persistent | 418.25 | 143.6 | 20.6 | 6 | 12 |
| 256 updates | No index | 804.93 | 804.1 | 27.1 | 0 | 0 |
| 256 updates | In memory | 548.93 | 791.0 | 27.7 | 0 | 0 |
| 256 updates | Persistent | 454.42 | 740.2 | 26.9 | 127 | 256 |

### Proxy timing for the 256-update runs

Wall-clock intervals include the injected 25 ms. Concurrent LIST calls are counted once where they overlap. The longest individual LIST includes its delay.

| Index | Round | Total (s) | With S3 requests in flight (s) | With LIST in flight (s) | Longest LIST (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| No index | 1 | 62.91 | 61.39 | 35.95 | 835.6 |
| No index | 2 | 61.95 | 60.20 | 35.21 | 768.8 |
| No index | 3 | 87.65 | 85.75 | 60.59 | 1872.2 |
| In memory | 1 | 38.64 | 37.17 | 14.95 | 603.7 |
| In memory | 2 | 75.56 | 72.42 | 42.24 | 4950.5 |
| In memory | 3 | 43.32 | 41.89 | 17.51 | 914.4 |
| Persistent | 1 | 43.76 | 42.15 | 7.20 | 721.6 |
| Persistent | 2 | 42.06 | 40.48 | 5.63 | 933.8 |
| Persistent | 3 | 43.59 | 42.22 | 6.95 | 1616.9 |

## Interpretation

All 18 cold verification reads after restart matched the reference count
and digest. Short runs returned 527,785 rows and long runs returned 527,783
rows. There were 2,628 timed writes and 36 timed SELECTs.

* The single-graph SELECT needed no LIST on a routed store. It fetched one
  relevant shared receipt on the first query instead of decoding the scope
  of 33. The first query used two gate GETs, two routing page GETs (the
  second to confirm the observation) and one receipt GET. Repeated queries
  used two gate GETs and one 73-byte directory page, 233 bytes in total.
  This is **one more object GET** but **two fewer LISTs** than the memory
  index on a repeat. The result applies to this selective query only.
* For the 256 updates, the in-memory index used 449 ordinary GETs and 276
  LISTs. Routing replaces 254 of those LISTs with 127 directory GETs.
  The 22 remaining LISTs capture complete cuts at barriers. The 256 route
  PUTs sent 489,562 bytes. Total S3 requests increased from 1,103 to 1,232.
  Downloads fell 51.5%. The change in median completion time (+0.6%) is
  too small to establish a write speed difference given the timing spread.
* The persistent layout uses 12 additional PUTs per short save on this
  workload. The duration increased 3.9% relative to the RAM index, with
  overlapping ranges. Other workloads may touch more graphs per request.
  Extra registration cost and contention are reasons to keep the layout
  optional. It is most useful for repeated scoped reads or frequent restarts.

[Round medians](medians.json) · [Write samples](samples.json) ·
[SELECT samples](select.json). Keys abcd, abcdr and abcdp denote no index,
in-memory and persistent, respectively. Write operation arrays give request
count, uploaded bytes and downloaded bytes. CPU times in the raw samples
are seconds. Aggregates use milliseconds. Per-request inputs are omitted.
