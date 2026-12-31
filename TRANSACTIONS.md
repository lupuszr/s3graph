# Immutable graph transactions

Both `serve` and `tx` use graph MVCC on local disk and S3. The same engine
is available as `s3graph::tx::GraphDatabase`. A query captures a **cut**,
the graph tips, insert receipts and observed removals visible together.
RDF data, graph tips and saved cuts are immutable. A mutable 80-byte gate
coordinates cross-graph changes. There is no total order of S3 delta IDs.

## CLI

```sh
s3graph tx db update --id load-1 add.ru
s3graph tx db snapshot
s3graph tx db query --version 1 check.rq
s3graph tx db query --at 2026-12-31T12:00:00Z check.rq
s3graph tx db diff 1 2
s3graph tx db restore --id recover-1 1
s3graph tx db compact --id compact-1 --graph urn:factory
s3graph tx db gc --keep 10
```

For object storage substitute `graphs/ --bucket my-bucket` for `db`.
Use a dedicated prefix. See [HTTP](HTTP.md#publication-and-retry) for
remote write IDs and taking a snapshot. An administrator can abort a
stranded barrier using `s3graph tx db recover` after stopping its owner.

### Moving an older store

The server refuses an old HEAD and leaves it unchanged. Stop writers and GC,
keep the original, and copy immutable dependencies to an empty destination
with the same relative keys. Exclude HEAD, pins, locks and temporary files.
For a **plain 96-byte B+ HEAD** without projections run
`s3graph tx new-db seed old-db/HEAD`. This creates an initial bookmark.
Alternatively pass the saved HEAD file once to `serve --graph-seed FILE`
and take a snapshot. The seed references the current catalog, with no
import of the previous version numbers. Verify the new database before
retiring the old one. Other formats require an RDF export and a fresh
import. Never mix executables with different formats on a live prefix.

## Rust API

```rust
use s3graph::tx::GraphDatabase;

fn example() -> anyhow::Result<()> {
    let db = GraphDatabase::local("db")?;
    let commit = db.update("example", "INSERT DATA { <urn:a> <urn:p> 1 }")?;
    let saved = db.read(Some(commit.version))?;
    let _answer = saved.query("ASK { <urn:a> <urn:p> 1 }")?;
    Ok(())
}
```

`GraphDatabase::s3` uses the same graph layout. For custom settings
configure the lower-level `tx::Database` and call `into_graph_store()`
before opening any transaction. Direct catalog APIs still exist to work
with B+ branches and old standalone catalogs. Never use a plain catalog
writer or its GC against a graph store.

## Visibility and conflicts

| Operation | Publication | Concurrent writers |
|---|---|---|
| Eligible single-graph INSERT DATA | One create-only receipt with the RDF bytes | Independent IDs can succeed concurrently |
| Eligible DELETE DATA or simple matching DELETE WHERE | A mask of observed occurrences | A concurrent unseen insertion survives |
| Other statically scoped edits | Append a graph tip in the active epoch | A lost slot requires revalidation and possible reevaluation |
| Cross-graph edits, unknown scope, restore or maintenance | Freeze the gate, prepare private tips, conditionally publish a new epoch | A lost fence cannot publish its tips |

Use unique request IDs across graphs, request types and API clients. Retry
an uncertain outcome with the same ID, original body and route. Receipt
namespaces differ. Reusing an ID in another namespace is not deduplication.
Two requests may store copies of a triple. Readers preserve RDF set semantics
and SPARQL bag semantics. Independent writes can overlap a coordinated
operation. In particular, a delete is **observed-remove**, without a
predicate lock covering future inserts. Applications requiring an atomic
read and dependent writes should submit one SPARQL Update or [a batch](HTTP.md#atomic-workflow-saves).

### Selective snapshots and shared metadata

A first multi-graph bulk load can share one immutable seed catalog.
Later changes override the affected graphs. Live reads check the gate
across discovery and retry unstable listings. On Unix the local reader
holds the original HEAD file open and checks the device and inode after
discovery. Writers atomically replace this file. Do not edit it in place.
The local reader can reuse a verified bookmark only when both its number
and discovered cut match. The immutable page cache remains shared across
versions. No query follows a changing graph tip during evaluation.

### Optional reverse indexes

On a fresh shared INSERT store, choose one of the following approaches.

* Add [`--reverse-index`](evidence/reverse-index/README.md) to
  `--shared-inserts` for an in-memory mapping. A single-graph read still
  lists the graph and shared prefixes. Other shared writers can opt out.
* Use `--shared-inserts --persistent-reverse-index` or
  `Database::into_routed_inserts(None)` on a **new prefix** to find the
  objects for one graph without LIST. Writers conditionally append a route
  per affected graph before publishing the immutable receipt. A reservation
  without its receipt is invisible. The extra directory PUTs and retries
  on busy graphs can make writes more expensive. All peers need support
  for this layout. Broad snapshots and multi-graph barriers still use LIST.
  See the [page layout and measurements](evidence/persistent-reverse/README.md).

## Time travel

### Graph revisions

Use `--graph-history` with `serve` or `tx ... update` on disk or S3.
Each successful application records one immutable observation, with no
database-wide sequence allocation or mutable per-graph counter. Use the
same setting on all writers if you need history for every application.
Reading an existing revision does not require the flag. Use the
[HTTP endpoints](HTTP.md#graph-revisions) or the CLI.

```sh
s3graph tx db update --graph-history --id edit-1 add.ru
s3graph tx db revisions --graph urn:people
s3graph tx db query --graph urn:people --revision "$target" people.rq
s3graph tx db restore-graph --graph urn:people --id undo-1 --expected "$reviewed" "$target"
s3graph tx db gc-graph --graph urn:people --keep 10
```

Use an empty string for the default graph. A named graph retains its IRI
in the historical dataset. The Rust API has the same scope.

```rust
use s3graph::tx::GraphDatabase;

let db = GraphDatabase::local("db")?.with_graph_history(true);
let write = db.update("edit-1", "INSERT DATA { GRAPH <urn:people> { <urn:alice> <urn:age> 40 } }")?;
let id = write.revision.as_deref().unwrap();
let snapshot = db.read_revision("urn:people", id)?;
let answer = snapshot.query("ASK { GRAPH <urn:people> { <urn:alice> <urn:age> 40 } }")?;
```

* `apply` and `update` honor the setting. `commit` remains a low-level
  publication without history. `update_recorded` explicitly creates a
  numbered bookmark. In graph mode `Commit.version` is a storage receipt.
  Use `Commit.revision` for time travel. A graph-only `Snapshot` has
  version zero as a sentinel. Its ID is supplied by the caller.
* A fixed update records the participating graphs. A multi-graph write
  has one ID that each participating graph can open independently. A
  dynamic scope or more than 64 distinct graphs conservatively records
  the whole RDF cut. Such records can appear even in the history of an
  unchanged graph. Use a numbered bookmark for a join across graphs or
  for projection metadata.
* Recording reuses the observed inputs and published tip for fixed
  edits and the committed cut for coordinated writes. On the default
  layout, a single-graph insert records the observed parent and its own
  new receipt. An insert racing another writer can therefore have a sibling
  revision. Neither sibling has to include the other. The live graph still
  contains both additions. Shared receipts and recovery of missing journals
  can observe the graph after publication. Clocks are for display and
  retention, with IDs breaking ties. They do not establish a serial order.
* A crash between publishing data and publishing history can leave a
  visible change without a revision. Retry the same request, body and
  key. A missing history record can then capture a later observation.
  Once published, retries return the same ID, even after expiry.
* Restore uses the existing cross-graph fence. It compares only the
  reviewed graph's observed references, including the seed, live inserts
  and removals. A different cut can conflict even if the RDF is equal.
  It preserves other graphs and records a new observation. It does not
  reapply a previously consumed receipt.
* `gc-graph` expires handles by observation time for one graph. A pinned
  snapshot can prevent expiry. The numbered `--gc-keep` setting does not
  expire graph revisions. Physical reclamation still requires **all clients
  offline** and a binary that understands graph roots. Upgrade maintenance
  tools before enabling recording. The sweep preserves shared dependencies
  of all live and retained views. Journal records, their pages and expiry
  markers persist for replay. Unpublished pages can also remain after a
  crash. A dynamic scope conservatively retains its seed.

#### Revision write defaults

Enable graph history with `--graph-history` on `serve` or `tx ... update`.
On disk and S3, the writer embeds a revision in an eligible single-graph
insert or observed removal. S3 writers also decide when to use a broader
LIST to avoid separate GETs. Disk defaults to graph-scoped discovery.
Slot edits, coordinated updates and other layouts keep separate journals.
Upgrade readers and maintenance tools to support embedded revisions
before enabling graph history on a shared store.

```sh
# Use the defaults.
s3graph serve graphs/ --bucket my-bucket --graph-history
# Keep embedded revisions but always discover just the target graph.
s3graph serve graphs/ --bucket my-bucket --graph-history --revision-probe=false --revision-parent=false
```

The three flags require `--graph-history`. A bare flag requests the
optimization explicitly. Append `=false` to disable it. In Rust,
`RevisionOptions::default()` sets `inline: true`, `probe: None` and
`parent: None`. Pass `Some(true)` or `Some(false)` for a discovery override
via `with_revision_options`.

* `--revision-probe` checks the journal key in a complete inventory
  that already supplies the graph inputs. A missing key saves one GET.
  A positive lookup still verifies the receipt and intent. The conditional
  create remains authoritative when writers race.
* `--revision-inline` publishes a revision with its immutable delta.
  A single successful conditional PUT publishes both, after any referenced
  pages and the store's one-time format marker are durable. The separate
  journal is still used if embedding would exceed the existing object or
  in-memory chunk limit. Staged inserts extend just the prefix. In-memory
  inserts may move the payload within the allocation.
* `--revision-parent` compares the ETag of HEAD in a complete S3 LIST with
  the validator of a previously decoded gate. A match saves a HEAD read.
  The listing itself supplies the current delta keys, including other
  servers' completed writes. A changed or missing validator requires
  verification. Disk has no S3 validator.

The S3 writer first tries one LIST of the database prefix for both checks.
The cold probe requests up to 256 keys per potential GET saved, or 512
for both checks. It uses the elapsed time until the response headers as an
estimate of one round trip. Effective throughput includes reading the body
and parsing its XML. Both measurements come from the existing request.
Server processing, buffering and local load can affect them.

The writer estimates how many keys it can read in 75% of a round trip
using the observed bytes per key and effective throughput. The remaining
25% allows for variability. A complete page is usable for the current
write even when the body exceeds the estimated saving. Later probes use
a moving average of key capacity (25% weight for the latest sample, ignoring
bodies under 8 KiB for this average) and request at most 1,000 keys.

When the broad LIST costs too much or lacks a HEAD validator, the next
write can still use the narrower `tx-g` prefix for the journal check alone.
If even that prefix looks too large, the writer switches to graph-specific
discovery and separate journal validation. It always discards a truncated
page and falls back for that write. These estimates never limit graph size,
payloads or ordinary LIST pagination.

The same database handle retries a backed-off strategy after 128 eligible
discovery attempts. A retry allows at least the cold probe size so that the
writer can detect an improved connection. A new process starts with a fresh
estimate. Explicit discovery flags can bypass the cost estimate but never
the completeness or validator checks. Never reuse one idempotency key for
different operations.

#### Graph revision storage

A revision ID is 128 lowercase hex characters. The first half identifies
one graph or the shared namespace. The second half is the request digest.
A point lookup uses this ID directly. History listing scans the graph
and shared journal prefixes, then verifies records in groups of up to eight.
The record stores references to immutable objects, without copying triples.
A point read checks the standalone key first, then the corresponding
insert and removal keys. After the first embedded write, graph history
listing also inspects the graph's eligible delta headers and removal
records. Offline reclamation checks these records across all graphs
to protect retained dependencies. Maintenance I/O can increase.

| Bytes in `tx-gj-<id>` | Encoding |
| --- | --- |
| 0–7 | `R226REV1` |
| 8–39 | Request intent digest |
| 40–47 | Publication receipt, u64 LE |
| 48–55 | Observation time in Unix microseconds, u64 LE |
| 56 | Scope size N, u8. Zero denotes dynamic scope |
| 57 through 56 + 32N | N sorted graph digests |
| Next 16 | Random page namespace |
| Next variable bytes | Inline vector or page directory |
| Last 32 | SHA-256 of object key followed by all preceding bytes |

An inline vector starts with `R226CUD1` and a u32 LE tip count. Each
56-byte tip contains a graph digest, a 16-byte epoch and a u64 LE ordinal.
Each remaining 65-byte entry contains graph and request digests and a
tag (1 active insert, 2 removal, 4 shared insert). A single graph with
one insert and no tip takes 214 bytes including the digest. There is no
alignment padding. The vector size grows with outstanding deltas. Many
repeated inserts without folding can yield quadratic cumulative metadata.

For vectors that span pages, `R226CUX1` precedes the ordered SHA-256
digests of sealed pages. Each `tx-gk-<nonce><index>` uses a 32-hex nonce,
an eight-hex zero-based page index, `R226CUP1` in place of the inline
magic and its own 32-byte checksum. The page budget is 4 MiB. A verified
40-byte `R226EXP1` record under `tx-ge-` retires a (graph, revision) pair.

An embedded revision is an entire sealed `R226REV1` record of length R,
including its original checksum over the logical journal key. It has no
alignment padding. The physical container checksum covers the extension.

| Container | Location and encoding |
| --- | --- |
| `tx-gb-01` | One store marker, `R226EMB1` and its 32-byte key-bound checksum |
| `R226INS4` | First 100 bytes as in INS3 with the new magic. At byte 100, u32 LE R followed by R bytes. The unchanged K-byte catalog starts at 104 + R, the 32-byte checksum follows it, and RDF starts at 136 + R + K |
| `R226DEL2` | DEL1 intent and masks after the new magic, followed by R bytes, u32 LE R and the 32-byte checksum |

The extension costs four bytes in addition to the revision. It adds no
fields to RDF rows. A reader can borrow both the catalog and revision
as slices of a verified metadata buffer. Existing INS2, INS3 and DEL1
receipts remain readable.

### Database bookmarks

A bookmark stores an immutable cut. By default, local HTTP writes and CLI
updates record bookmarks automatically. Local recorded writes serialize numbering
and receipt checks with a cross-process file lock. Direct S3 HTTP writes
and `GraphDatabase::commit` avoid global numbering. Capture a numbered
view with `checkpoint()`, `tx ... snapshot` or `POST /api/snapshot`.
A repeated checkpoint can reuse the latest identical cut. Timestamp
search selects a retained bookmark at or before that time. It cannot
reconstruct intermediate unbookmarked S3 states. The activity dashboard
can also create bookmarks when sampling a changed database.

For local idempotency checks, an open writer keeps up to 65,536 verified
bookmark hints (16 bytes each). Every attempt discovers the latest version.
Only a different request hash prefix at the exact version can skip a file
read. A possible match requires the full verified record. A restart drops
the hints and older versions fall back to reading the files. History length
is unbounded by the cache. This does not change the S3 write protocol.

The live data publish and recording a bookmark are separate operations.
An interruption can leave visible data without a bookmark. Resolve
ambiguous writes by retrying the same ID. An explicit S3 bookmark
can include concurrent changes. An expected-version restore checks both
the newest number and the complete current cut under the fence. Restore
preserves receipts and records superseded inserts and removals so
discovery cannot silently reapply them. Low-level `snapshot()` returns
an opaque vector handle for `prepare_query`, separate from bookmark IDs.

## Compaction and GC

`POST /api/compact-inserts` folds active inserts. `tx ... compact` can
rewrite visible data, including a single selected graph. Retained snapshots
continue to reference the old objects.

### Expire numbered snapshots online

```sh
s3graph tx db gc --keep 10
s3graph serve graphs/ --bucket my-bucket --gc-keep 10 --gc-interval-secs 300
```

The server never expires history by default. Set a positive `--gc-keep`
on one server per database. A single worker waits for the interval (default
300 seconds) before the first pass and between passes. A busy or failed
pass is logged and retried at the next interval. The count refers to
numbered bookmarks. S3 HTTP writes do not automatically create one per
request. A larger keep value cannot recover an expired version.

`GraphDatabase::gc` checks pins, advances a monotonic retention floor, then
checks pins again before deleting expired bookmark vectors and pages.
Local readers hold a shared filesystem lease. Historical S3 readers pin
before checking retention. A late pin can delay deletion after the floor
advances. Live S3 traffic can continue because the online pass never
deletes graph data or replaces the live gate. The server does not run
compaction or create new snapshots as part of GC.

The collector inventories vector and page prefixes once per nonempty
pass. Only verified expired bookmarks authorize deletion. It reads up to
eight bookmark headers concurrently and checkpoints progress after at most
1,000 versions. A separate cursor records completed work, so interruption
after expiry or a partial delete can be retried. Subsequent passes still
list bookmark names but skip the headers of already swept versions.
The headers themselves remain for replay detection.

S3 deletion uses batches of up to 1,000 keys and checks every per-key
acknowledgement, including on HTTP 200. HTTP 405 or 501 selects bounded
individual deletes. One key uses a single DELETE. The reported count
refers to deleted objects, not HTTP requests. Bucket versioning can
retain older object versions independently.

### Reclaim physical storage offline

**Stop every other client first**, including HTTP servers, readers, writers,
compactors and collectors. Use a fresh handle on a dedicated prefix.
Live S3 reads and direct inserts can run without pins. Neither the gate
nor an empty pin list proves that all clients have stopped.

```sh
s3graph tx graphs/ --bucket my-bucket gc --keep 10 --reclaim-offline
```

The CLI expires numbered history first. That step remains effective even
if physical cleanup fails. The second step, `GraphDatabase::reclaim_offline()`,
checks pins and takes the epoch barrier. It marks the current cut, the gate
base, retained bookmarks, opaque snapshots and legacy untagged bases.
It follows graph tips, catalog trees, projection objects, packed directories
and standalone RDF references. A membership leaf contains no outgoing
references, so marking its containing object needs no leaf GET. Internal
nodes are still traversed. Marking is not an integrity scan of leaf contents.

Only unreachable transaction data, catalog and pack objects, inactive
epoch slots and obsolete tagged base vectors and pages are eligible.
Keep all request receipts (including inline RDF), opaque handles, untagged
bases, current epoch slots and bookmark headers. A store with mostly inline
insert receipts may therefore reclaim little space. This is not a bound
on total storage. Never use bucket expiry rules on the transaction prefix.
A failed sweep can be retried. Recover a stranded fence only after verifying
that its coordinator stopped.

Pins have no automatic timeout. Inspect `s3graph tx graphs/ --bucket my-bucket pins`
after a crash. Only after verifying the owner is stopped, release its exact
key with `s3graph tx graphs/ --bucket my-bucket release-abandoned-pin KEY --owner-stopped`.
Never release all pins on startup. Another process can still be reading.

## Publication and recovery

### Local commit durability

Normal writes sync staged files and publish by atomic rename or an
exclusive create. Local `--optimistic-write` delegates writeback to the
OS and risks data loss or corruption on a machine crash. It does not
change when a publication becomes visible.

### S3 conditional writes

Require strong GET/LIST consistency, conditional create and conditional
replacement with an ETag. Use an isolated prefix with no outside writers.
A failed conditional create cannot replace someone else's object. A
coordinator publishes only with the validator of its own frozen gate.
A lost final response may mean the change is already visible.


**Coordinated writes.** Multiple or unknown graph targets require a
barrier. The coordinator conditionally freezes the active gate with a
fresh random token. It captures the visible deltas, evaluates the request
and stores changed graph roots and the
cross-graph receipt under an unpublished random epoch. One conditional
gate replacement publishes the new inherited vector and starts a fresh
append epoch. Unchanged graph slots are reused. Delayed writes to the
retired epoch can leave unreachable objects. They cannot return a fresh
acknowledgement for that epoch. On abort the previous gate can be restored
only while holding that exact fence. A stranded fence requires explicit
`recover()`. Saved snapshots and already prepared reads stay usable.
New live reads and graph-local edits may retry while the gate is frozen.
Blind inserts can still publish, even on a graph involved in the operation.


## Storage format

**Wire format.** All integers in bodies are little-endian. Except for the INSERT payload after its header, each record
ends with SHA-256 of its ASCII object key within the prefix followed by all
preceding record bytes. Field lengths below include no alignment padding.
A graph key is SHA-256 of the UTF-8 graph IRI or the empty byte string for
the default graph. All-zero and all-ones keys are reserved for cross-graph
receipts and the seed.

The 80-byte HEAD contains the mode magic (8), epoch (16), inherited
cut ID (u64, zero for empty), lock token (16, zero while active) and
checksum (32). Cut IDs in keys are 16 hexadecimal digits. A 56-byte tip
entry holds the 32-byte graph key, 16-byte epoch and a u64 slot number.

The gate magic is `R226GTR1`. Optional split, indexed and combined
layouts use `R226GTS1`, `R226GTI1` and `R226GTB1`. Shared INSERTs use
`R226GMS1`, or `R226GMR1` with durable routing pages. The projection registry
reserves 32 bytes of 0xfe. All keys below are relative to the database.

| Default key | Record before the final 32-byte key-bound checksum |
|---|---|
| `tx-gi-` + graph hash + epoch + slot | `R226LOC1`, u32 observed ID count, 32 bytes per ID, encoded B+ head with optional inline data |
| `tx-gi-` + graph hash + request hash | `R226INS3` or `R226INS4` with embedded revision, RDF after the checksum |
| Same insert key plus `01` | `R226DEL1` or `R226DEL2` with embedded revision, observed masks |
| `tx-gc-` + cut ID | `R226CUD1`, u32 tip count, 56 bytes per tip, then 65 bytes per delta |
| Paged cut directory | `R226CUX1`, SHA-256 per page. Page keys use `tx-gp-` + cut ID + 8 hex digits, page magic `R226CUP1` |
| `tx-gh-` + version | `R226GBM1`, u64 cut ID, u64 UTC microseconds, 32-byte request hash, 32-byte intent hash. 120 bytes including checksum |
| `tx-gf-` + oldest retained version | `R226GCF1`. 40 bytes including checksum |
| `tx-gp-ffffffff` + first version still to sweep | `R226GCS1`. 40 bytes including checksum |

Public snapshot and bookmark cut IDs start with bit 0. New internal gate
base IDs start with bits 10. The remaining range (bits 11) is reserved
for control pages. Progress pages use a reserved eight-hex-digit tag
and a 16-digit version under the same page prefix. Older bases with the
bit clear remain readable and are conservatively retained. No fields or
padding were added to the cut or the gate.

Hashes in keys use 64 hex digits, epochs 32, slots and versions 16.
Cut delta entries encode a graph hash, a request hash and one byte
for folded insert (0), active insert (1), removal (2) or superseded
removal (3). Shared layouts also use active shared insert (4). The gate
and bookmark formats add no per-triple fields.

### Independent INSERT DATA receipts

**INSERT object.** The inclusive physical limit is 1 GiB (1,073,741,824
bytes) for the entire object. For catalog length K and RDF length N the
writer requires `132 + K + N <= 1 << 30`. Both lengths must be positive.
The existing stored catalog limit is 16 MiB. All offsets are in bytes.

| Offset | Length | Field |
| ---: | ---: | --- |
| 0 | 8 | ASCII `R226INS3` |
| 8 | 32 | SHA-256 of the original SPARQL document |
| 40 | 16 | Random logical RDF object ID |
| 56 | 32 | SHA-256 of the entire RDF payload |
| 88 | 8 | N, unsigned little-endian |
| 96 | 4 | K, unsigned little-endian |
| 100 | K | Stored binary transaction catalog with segment lengths and page pins |
| 100 + K | 32 | SHA-256 of the storage key followed by the first 100 + K bytes |
| 132 + K | N | Contiguous RDF segments in catalog order, without padding |

Each staging batch contributes one segment with its own dictionary and
adaptive SPO, POS and OSP indexes. Segment offsets are prefix sums of
catalog lengths of the individual RDF segments. Pins are relative to the
start of each segment. The segment lengths must sum to N. A deletion
identifies an occurrence by logical object ID, segment offset and local
SPO row. Folding preserves these identities in independent delete mode.
Folding can later promote the payload to a standalone branch object.

On a cold miss the reader requests the first 4,096 bytes, clipped at EOF,
and checks the total object length. This is a read window with no on-disk
alignment requirement. It fetches any missing metadata, verifies the
key-bound checksum and reads pinned RDF pages by range. A complete small
response also verifies the full RDF digest and can share its `Bytes`
buffer. A store that omits upload checksum confirmation requires a
readback in ranges up to the smaller of 1 MiB and the configured chunk.
Streamed multi-segment INSERTs now group external Bloom pages by role and
bucket inside the same object. The reader can fetch adjacent subject
filters with one range GET while leaving the object filters untouched.
Each segment keeps its own bit set and digest. See the [mode 3 byte
layout](FORMAT.md#paged-interleaved-bloom-filters). Existing objects
keep their original layout. Deploy readers that understand mode 3 before
publishing grouped inserts.

The reader can skip sections even for a narrow graph with two to seven
sections if all its Bloom filters are inline. A positive probe still
requires an exact lookup. For large multi-frame pages, the dictionary
root can carry [individual frame pins](FORMAT.md#authenticated-frame-ranges).
A point lookup verifies just the compressed frame it reads. Unindexed
pages and full dictionary scans use the whole-page digest. Roll out
readers that support flag 0x80 before producing new dictionaries.

**Publishing a large INSERT.** `S3GRAPH_MAX_CHUNK_BYTES` is read once
when opening the graph database. It defaults to 32 MiB and accepts positive
decimal byte counts up to 1 GiB. The encoder hashes RDF as it writes
segments. If the complete object fits in one chunk, it prepends metadata
in the same allocation. Otherwise it spills the RDF to a temporary file
and retains the prefix separately. The catalog depends on the final
segment offsets, lengths and digests. The server streams the prefix and
file through SHA-256 to compute the object checksum, then streams them
again in one create-only PUT with a known Content-Length. The HTTP
client may use smaller reads. This is not S3 multipart upload. A retry
opens a fresh cursor at byte zero. A local store uses the same source
for its durable staging file.

The limit applies to the encoded payload buffer and individual reads
from this source. The catalog, a working RDF batch, individual encoded
sections, HTTP and TLS buffers, and concurrent requests use additional memory.

### Graph-local updates

Each tip names the prior immutable B+ state and the observed inserts
consumed by that edit. A seed graph remains visible until a private tip
shadows it. Graph versions are meaningful only in their own stream.

### Independent deletes

**What an update writes.** Replacing a price of 10 with 12 by a single
DELETE/INSERT WHERE leaves the original RDF object unchanged. A new catalog
entry for the old section keeps its object reference and records its
cumulative mask, including the local SPO IDs for the price of 10. A new
segment contains the price of 12. The writer publishes the changed B+
pages, their root and a receipt together through the graph slot. Unchanged
pages are shared. Readers start at the selected root and apply the independent
receipts in their cut. They do not replay a chain of earlier versions.
The parent link is for history. Updating the auxiliary membership index
can require more reads than writing the RDF delta.

**Publication.** The router must prove that the input and output refer to
one graph. A standalone SPARQL `DELETE DATA` qualifies. A standalone
`DELETE WHERE` or `DELETE { ... } WHERE { ... }` also qualifies if the
sole triple pattern is identical to the delete template, with no additional
conditions, dataset clause or insertion. A join, a replacement, a batch,
CLEAR and DROP continue to use a graph slot or a coordinated cut.

1. List the graph's immutable keys and check the cached epoch against
   a fresh gate read. Retry discovery if the epoch changed or is frozen.
2. Find the requested rows in the captured immutable sources. An existing
   removal for the same request ID resolves the retry against its original
   intent. Otherwise, previous independent masks can be skipped for this
   calculation. Removing a matching occurrence twice has the same effect
   as removing it once. This property would fail for dependent updates.
3. Create one checksummed record with a conditional PUT, including for
   an empty match. A race for the same request ID or an uncertain PUT
   resolves against the stored intent. A different body for the same
   removal ID and graph is an error. Inserts, removals, slot edits and
   coordinated updates have distinct receipt namespaces.
4. A reader unions the masks for each immutable source before evaluating
   RDF patterns. A saved cut records the exact set of removal references.
   Later records cannot change a prepared reader or a saved snapshot.

The removal format uses tag 2. All integers are
little-endian. No per-triple fields or alignment padding are added.

| Bytes | Value |
| --- | --- |
| 8 | `R226DEL1` |
| 32 | SHA-256 of the SPARQL request bytes |
| 32 per target | SHA-256 of the immutable RDF blob key followed by its u32 section offset within that blob, zero for a loose object |
| 4 per target | Number of masked rows for that target |
| 12 per row | Three u32 dictionary-local IDs in strictly increasing SPO row order |
| 32 | SHA-256 of the object key followed by all preceding bytes |

Each target header is immediately followed by its rows. The checksum ends
the record. An empty receipt is 72 bytes and a single row in one section
is 120 bytes. The decoder checks shape, size, order and checksum. The
individual record limit is 64 MiB. Existing update limits still apply.

**Tradeoffs.** Folding insert receipts promotes their original sections
to the graph catalog and preserves their immutable names and dictionary
IDs. It does not merge these sections into a new dictionary. Inline bytes
that do not fit the branch tail require a verified copy. Edits that absorb
overlays or new masks may rebuild graph membership from visible rows.
This keeps old masks valid even when their publication crosses a fold.

A cold reader can fetch a removal object for every retained delete in a
graph. Coalesced packs can reduce this overhead.


### Persistent catalog pack

A B+ publication encodes an immutable `tx-version-…` root pack containing
new paths. Bulk activity pages can occupy additional immutable packs.
Unchanged subtrees continue to reference their previous packs.
The [tree codec](src/tx/tree.rs) and
[version resolver](src/tx/history.rs) use the following layout, with no
padding between fields, pages or objects.

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | ASCII `R226BPT1` |
| 8 | 8 | Version starting at 1 |
| 16 | 8 | Logical UTC commit time in microseconds |
| 24 | 8 | Last allocated segment ID |
| 32 | 8 | Logical size of all active graph and segment leaf rows, including keys, excluding page directories |
| 40 | variable | New pages written children before parents |
| end − 1 − 61N | 61 × N | Present root references in ascending bitmap order |
| end − 1 | 1 | Presence bitmap, N set bits. Bit 2 is required, bits 6–7 are zero |

A page reference contains the 16-byte pack key suffix, u32 pack size, u32
absolute offset, u32 stored length, SHA-256 of the stored page and u8 level.
A zero pack size refers to the containing pack only. References become
absolute before being copied into a different pack. The initial pack is
verified in full. Older pages can be fetched by range and checked against
their parent references. The reader groups adjacent siblings in one pack
with gaps up to 4,096 bytes, subject to the prefetch budget. It can fetch
up to eight such ranges concurrently on S3.

A page is raw or independently framed with [R226ZST1](FORMAT.md#framing-and-ownership).
Except for membership leaves described below, the decoded bytes are u8
tree number, u8 level and a
[variable-width table](FORMAT.md#record-layout) of key/value pairs. This
table has a u32 count, one u32 exclusive end offset per row and a packed
payload. Internal rows store the inclusive minimum key of a child and its
61-byte reference. Internal fanout is at most 64. Level zero contains
values. Only numeric **keys** use big-endian encoding for bytewise order.

Segment internal pages have two encodings. Tag 0 carries the original
61-byte child references. Tag 128 (bit 7 set on tree 0) adds exactly 64
bytes after each reference. The first 32 bytes summarize graph IRIs
(raw UTF-8, empty for default) and the next 32 summarize serialized
predicate IRIs (including angle brackets). Each of the first four SHA-256
bytes selects one bit in its 256-bit set, least significant bit first
within each byte. A parent ORs child sets. A missing predicate index
sets all predicate bits. An unknown child summary sets all 64 bytes to
0xff. A negative test skips the child before prefetch. Collisions and
independent graph and predicate memberships can yield extra reads.
The pack hash or parent digest authenticates each summary along with
its page. Absolute references and summaries are borrowed from that page.
Only self-relative references need normalization. Leaves and root references
keep their original layout. Previous binaries cannot decode tag 128.
