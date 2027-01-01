# Immutable graph transactions

Both `serve` and `tx` use graph MVCC on local disk and S3. The same engine
is available as `s3graph::tx::GraphDatabase`. A query captures a **cut**,
the graph tips, insert receipts and observed removals visible together.
RDF data, graph tips and saved cuts are immutable. A small mutable gate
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
remote write IDs and taking a snapshot. New write fences recover automatically
on access. For a legacy or offline maintenance fence, stop its owner and
verify it cannot resume before running `s3graph tx db recover`.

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

A bookmark stores an immutable cut. Local HTTP writes and CLI updates
record bookmarks automatically. Local recorded writes serialize numbering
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
advances. Live S3 traffic can continue because bookmark expiry never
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

### Reclaim physical storage online

Enable this protocol once, with **all clients stopped**, on a dedicated
graph store. Plan the upgrade before starting new servers. An older binary
cannot open the extended HEAD. A client that was already running would
have no registration. There is no in-place downgrade. Local stores
require durable writes. Use one scheduled collector per store.

```sh
# Run once while the store is offline.
s3graph tx graphs/ --bucket my-bucket enable-online-gc

# Start the server. All upgraded clients register automatically.
s3graph serve graphs/ --bucket my-bucket --gc-keep 10 --gc-reclaim-online --gc-interval-secs 300
```

For manual operation omit the server GC options. Use either command
below while clients are running. Omit `--bucket my-bucket` and pass a
directory for local storage.

```sh
# Preserve all numbered bookmarks.
s3graph tx graphs/ --bucket my-bucket reclaim-online
# Expire old bookmarks first, then reclaim physical storage.
s3graph tx graphs/ --bucket my-bucket gc --keep 10 --reclaim-online
```

In Rust, `GraphDatabase::enable_online_gc(self)` consumes the handle and
returns the registered store. Check `online_gc_enabled()` on reopen.
`reclaim_online()` returns the number of objects deleted. Run it outside
a query on its own blocking thread. Holding an old snapshot while waiting
for the collector can delay the pass. Automatic collection is opt-in.

1. The collector lists possible garbage **before** changing the gate.
   It uses that inventory to read immutable graph tips in batches of up
   to eight while clients continue to work. It also loads the previous
   base into the existing cache. Temporary hints hold one entry per
   graph edited in this epoch and up to 8 MiB of copied receipt IDs.
   The collector takes a renewable fence and lists the live keys again.
   It reuses a hint only for the same graph, epoch and slot number.
   A new, changed or uncached slot is read under the fence. The temporary
   budget does not limit the number of graphs or transactions.
   The collector captures the current graph tips and overlay state,
   then publishes a new base and increments the GC generation. A query or
   coordinated write may wait during this step. The collector retries a
   competing gate acquisition up to eight times before deferring. It
   never repeats a staged publication on an ambiguous response.
   Ordinary graph updates do not advance the GC generation.
2. The fence is released before waiting. A local ticket tracks each
   active operation through its last lazy read. The collector waits for
   registrations to move past the previous generation and for preexisting
   persistent pins to clear. New work can proceed. A busy wait defers the
   sweep after about 30 seconds plus storage I/O.
3. The collector marks the captured state, retained history and opaque
   snapshots. It rechecks the retention floor and generation before
   deleting only unmarked objects in the original inventory. A failed
   pass can leave a new base or a partial deletion. Retry the pass.
   A completed history expiry remains effective.

Each open `GraphDatabase` shares one registration across all requests.
Every two seconds the worker reads HEAD and conditionally refreshes the
oldest active generation. A missing PUT validator adds a read-back.
Live queries do not register individually. Each refresh uses a fresh nonce.
If a client cannot confirm a refresh within 12 seconds of the previous
successful request's start, it rejects new operations with
`RegistrationExpired`. Reopen the database or restart the server.
A collector may retire an unchanged old registration only after
observing it for 15 seconds and winning a
conditional replacement with the same ETag. Wall clocks need no cross-host
synchronization. Elapsed clocks must progress normally. A local time jump
can invalidate the client early. Never delete registration objects manually.

This protocol assumes consistent reads and listings and conditional writes
on the storage backend. It does not expire separate historical or
administrative pins. A crash with such a pin may still require the manual
recovery procedure below.

### Reclaim physical storage offline

Use this path only on a store that has not enabled online reclamation.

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

Persistent `tx-pin-` pins have no automatic timeout. Inspect `s3graph tx graphs/ --bucket my-bucket pins`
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
only while holding that exact fence. Saved snapshots and already prepared
reads stay usable. New live reads and graph-local edits may retry while the
gate is frozen. Blind inserts can still publish during the operation.

**Automatic recovery.** While staging immutable objects, a writer renews
its random token about once per second using conditional replacement.
It stops and joins the renewal worker before publishing with the last
validator. An opener, live reader or coordinator that sees a renewable
fence checks whether both the token and validator stay unchanged for
three seconds on its own monotonic clock. It can then conditionally
restore the same epoch and inherited vector with the lock cleared.
A racing renewal or commit invalidates that conditional write. A paused
writer that loses its fence can leave orphan objects but cannot publish
its private vector. Retry uncertain writes with the same key and body.

Recovery runs on demand. Its latency includes storage requests and
backoff. It does not require synchronized clocks or a background scanner.
An outage can still fail the in-flight operation. Legacy fences and
offline physical reclamation are intentionally outside automatic recovery.
Upgrade all processes that share a prefix before using renewable fences.


## Storage format

**Wire format.** All integers in bodies are little-endian. Except for the INSERT payload after its header, each record
ends with SHA-256 of its ASCII object key within the prefix followed by all
preceding record bytes. Field lengths below include no alignment padding.
A graph key is SHA-256 of the UTF-8 graph IRI or the empty byte string for
the default graph. All-zero and all-ones keys are reserved for cross-graph
receipts and the seed.

An open HEAD contains the mode magic (8), epoch (16), inherited
cut ID (u64, zero for empty), lock token (16, zero while open) and
checksum (32). Open, legacy and offline maintenance gates occupy 80 bytes.
A renewable fence has a nonzero token and the eight ASCII bytes
`R226LSE1` at offset 48 before the checksum, for 88 bytes total.
Older readers reject this extended record while the fence is held.

A store upgraded for online reclamation always carries `R226GCE1` at
offset 48 and the nonzero u64 GC generation at offset 56. The optional
`R226LSE1` follows at offset 64. Total HEAD sizes including the checksum
are 96 bytes open and 104 bytes with a renewable fence. A registration
key is `tx-gl-` followed by 32 hex digits. Its 64-byte value contains
`R226LOW1` at offset 0, a u64 oldest active generation at offset 8
(zero means revoked), a 16-byte nonce at offset 16 and the 32-byte
key-bound checksum at offset 32. There is no padding or per-triple field.

Cut IDs in keys are 16 hexadecimal digits. A 56-byte tip
entry holds the 32-byte graph key, 16-byte epoch and a u64 slot number.

The gate magic is `R226GTR1`. Optional split, indexed and combined
layouts use `R226GTS1`, `R226GTI1` and `R226GTB1`. Shared INSERTs use
`R226GMS1`, or `R226GMR1` with durable routing pages. The projection registry
reserves 32 bytes of 0xfe. All keys below are relative to the database.

| Default key | Record before the final 32-byte key-bound checksum |
|---|---|
| `tx-gi-` + graph hash + epoch + slot | `R226LOC1`, u32 observed ID count, 32 bytes per ID, encoded B+ head with optional inline data |
| `tx-gi-` + graph hash + request hash | `R226INS3`, described below, with RDF after the checksum |
| Same insert key plus `01` | `R226DEL1`, observed masks |
| `tx-gc-` + cut ID | `R226CUD1`, u32 tip count, 56 bytes per tip, then 65 bytes per delta |
| Paged cut directory | `R226CUX1`, SHA-256 per page. Page keys use `tx-gp-` + cut ID + 8 hex digits, page magic `R226CUP1` |
| `tx-gh-` + version | `R226GBM1`, u64 cut ID, u64 UTC microseconds, 32-byte request hash, 32-byte intent hash. 120 bytes including checksum |
| `tx-gf-` + oldest retained version | `R226GCF1`. 40 bytes including checksum |
| `tx-gp-ffffffff` + first version still to sweep | `R226GCS1`. 40 bytes including checksum |

Public snapshot and bookmark cut IDs start with bit 0. New internal gate
base IDs start with bits 10. The remaining range (bits 11) is reserved
for control pages. Progress pages use a reserved eight-hex-digit tag
and a 16-digit version under the same page prefix. Older bases with the
bit clear remain readable and are conservatively retained. The cut layout is unchanged.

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
