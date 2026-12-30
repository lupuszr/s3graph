# Versioned RDF transactions

A database occupies one dedicated directory or S3 prefix. A single small
`HEAD` selects the visible version of every graph. A reader holds that
version until dropped. Writers stage new immutable objects concurrently.
New commits use persistent B+ trees. [History benchmark](HISTORY.md)
compares them with the previous full-manifest writer. The existing standalone
snapshot commands and binary segments still work.

## Group commit

```rust
use s3graph::tx::{Database, GroupUpdate};

fn write(db: &Database) -> anyhow::Result<()> {
    let updates = [
        GroupUpdate::Sparql {
            id: "batch-1",
            text: "INSERT DATA { <urn:s> <urn:p> 1 }",
        },
        GroupUpdate::NQuads {
            id: "batch-2",
            bytes: b"<urn:s> <urn:p> <urn:o> <urn:g> .",
        },
    ];
    let outcomes = db.begin_group()?.commit(&updates, None)?;
    for result in outcomes {
        match result {
            Ok(receipt) => println!("version {}", receipt.version),
            Err(error) => eprintln!("request rejected: {error}"),
        }
    }
    Ok(())
}
```

One lease protects the whole group. Supply a stable, nonempty ID of up to
1,024 bytes and preserve the exact body per logical request. The optional
second argument to `commit` accepts a mutable `InsertFilter` override.
`None` uses indexed membership. The input slice defines serialization order.

Each accepted update reads the latest private root and stages its own
verified immutable version, including a receipt and history entry. All
new versions become reachable by one conditional HEAD replacement. A
reader opening the latest snapshot sees the old or the final HEAD, while
a later historical read can select any retained intermediate version.
Logical timestamps remain strictly ordered and can precede external
visibility. One pin, the transaction-local verified page cache and the
publication are shared. Existing graph, segment and catalog formats stay
unchanged. The publisher parses in-memory INSERT DATA in windows of up
to eight requests, borrowing canonical terms from the input. Large HTTP
inserts arrive as `GroupUpdate::Upload` with replayable sorted batches.
Membership, WHERE and version writes are ordered.

An inner error rejects only that request. A matching replay returns the
original receipt. Neither consumes a new version. Other accepted updates
can commit even if a neighbor fails. For all-or-nothing application of
multiple operations, use one `Transaction`. An outer storage failure
withholds the entire group's results. A confirmed stale CAS returns
`Conflict` and requires re-evaluation of the entire slice on a fresh group.
For a lost acknowledgement the writer checks the exact final immutable
root in HEAD or retained history. An uncertain result must be resolved
with the original request IDs and bodies. Unpublished objects can be
reclaimed by normal GC. See [HTTP scheduling](HTTP.md#group-commit).

## Overlapping inserts and graph maintenance

See [Overlap measurements and reproduction](OVERLAP.md) for real graph
sizes, cold and warm insert costs, and retention effects.

- `tx DATABASE compact --id REQUEST --graph IRI` rewrites the visible set
  of a single graph. An empty IRI selects the default graph. Other graphs
  retain their data and masks. Omitting `--graph` runs full compaction.
- Standalone `INSERT DATA` and N-Quads use the persistent graph membership
  index by default in the CLI, Rust API and HTTP server. New databases
  maintain the index from the first commit. Existing unindexed databases
  use segment reuse until [index initialization](ACTIVITY.md#existing-databases).
- Explicit `--insert-filter-mib 0` selects whole-segment reuse alone. A
  positive value selects the previous one-graph RAM filter. In Rust,
  `tx::InsertFilter::new(bytes)` selects the same two overrides in bytes.
  Both controls still maintain the index on an indexed database.
  A stale read-dependent insert returns a conflict. Retry the original
  input with the same ID.

## CLI

Use a fresh directory, or start with the [import example](README.md#transactions).
A missing HEAD means an empty version 0. Use a different request ID for
each logical change. Keep the file unchanged when retrying the same ID.

```sh
sg=target/release/s3graph
mkdir -p work
printf '%s\n' 'INSERT DATA { <urn:s> <urn:p> 1 . GRAPH <urn:g> { <urn:s> <urn:q> 2 } }' > work/seed.ru
printf '%s\n' 'SELECT ?s ?n WHERE { ?s <urn:p> ?n }' > work/read.rq
"$sg" tx work/ledger update --id seed-1 work/seed.ru
"$sg" tx work/ledger status
"$sg" tx work/ledger query --version 1 work/read.rq
printf '%s\n' 'DELETE DATA { <urn:s> <urn:p> 1 }' > work/delete.ru
"$sg" tx work/ledger update --id delete-1 work/delete.ru
"$sg" tx work/ledger diff 1 2
"$sg" tx work/ledger restore --id restore-1 1
"$sg" tx work/ledger diff 1 3
"$sg" tx work/ledger compact --id compact-1
"$sg" tx work/ledger gc --keep 2
```

`query` uses the default graph unless the query specifies GRAPH.
`query --union` changes the default for that read only. The CLI writes JSON
to stdout and successful operation I/O counters to stderr. The query result
also contains its version and reader metrics. The latter cover the data
scan, while the database counters include metadata and pin traffic.
The CLI streams the answer inside that JSON object and writes final metrics
after the last row. A failed query can leave a partial document. Check the
process exit status before accepting it.

`Snapshot::query_stream(text)` and `PreparedSnapshot::execute_stream()`
borrow their pinned snapshots until the stream is dropped. Releasing a
stream stops evaluation. The owner keeps its pin until the owner is
dropped. For uncommitted data, `tx.query_with(text, |stream| ...)` holds
the private view for the callback. See [streaming results](README.md#streaming-results).

For S3, set up the [HTTPS client environment](README.md#s3-reads). Use
`s3graph tx "$PREFIX" --bucket "$BUCKET" update --id seed-1 work/seed.ru`
and the same database arguments for every operation. Use a nonempty prefix
ending in `/`. The client needs GET and PUT, including conditional PUT.
Every remote reader also needs create and delete access to its own pins.
Collection needs LIST, GET on all pins and retained data, conditional PUT
on HEAD, and DELETE. Trust the bucket, writers and summaries.
No client should overwrite immutable keys or expire pins via lifecycle rules.

## Time travel

[HTTP queries, comparison and restore](HTTP.md#time-travel) use the same
history index and retention rules as the CLI and Rust API.

Both `status` and `query` accept either `--version N` or `--at RFC3339`.
With neither option they use the current HEAD. Read the timestamp of
version 1 before running GC in the example above. The following example uses jq.

```sh
stamp=$("$sg" tx work/ledger status --version 1 | jq -r .timestamp)
"$sg" tx work/ledger query --at "$stamp" work/read.rq
```

A timestamp selects the last retained version at or before that instant.
The writer assigns microseconds since the Unix epoch, taking the larger
of UTC now and the previous logical timestamp plus one. It does this before
uploading the pack and publishing HEAD. This orders successful commits
even under clock skew. It cannot establish exactly when a change became
externally visible. Use a version number for exact reproducibility. Version
zero denotes the empty database and has no timestamp. Instants before the
first dated commit select zero if still retained in an all-dated history.
Expired versions fail. Legacy versions without dates require a number.

`diff FROM TO` pins one HEAD and compares two retained views. The output
includes created and dropped graph IRIs even for empty graphs. Added and
removed N-Quads use RDF set semantics and stored blank node identity.
Identical ordered section pins and masks skip a graph. Changes to a graph
can require reading that entire graph in both versions. The scan allows
32 MiB of serialized N-Quads across both inputs, plus normal reader limits.

`restore --id ID VERSION` creates a new commit over the selected graph and
segment roots. In the example, versions 1 and 3 have identical visible
data and version 2 remains readable until GC. The operation validates the
selected catalog pages, retains the current receipt and history indexes
and never rewinds the segment ID counter. Existing RDF objects stay in
place. A concurrent publication causes a conflict. A repeated ID with the
same target returns the original receipt even after the target expires.

`Database::diff_to_latest(from)` resolves both versions under one pin.
Use its `to` as the expected version in
`Database::restore_if_current(id, from, expected)` to reject an intervening
commit. This check and publication use the same transaction base.

## Rust API

```rust
use s3graph::{query::Answer, tx::Database};

fn main() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let before = db.snapshot(None)?;
    let mut tx = db.begin("transfer-1")?;
    tx.apply("INSERT DATA { <urn:s> <urn:p> 1 }")?;
    tx.apply("DELETE { ?s <urn:p> ?v }
              INSERT { GRAPH <urn:g> { ?s <urn:q> ?v } }
              WHERE  { ?s <urn:p> ?v }")?;
    let ask = "ASK { GRAPH <urn:g> { <urn:s> <urn:q> 1 } }";
    assert_eq!(tx.query(ask)?, Answer::Ask(true));
    let committed = tx.commit()?;
    assert_eq!(before.query(ask)?, Answer::Ask(false));
    let after = db.snapshot(Some(committed.version))?;
    assert_eq!(after.query(ask)?, Answer::Ask(true));
    let t = after.timestamp_micros.unwrap();
    assert_eq!(db.snapshot_at(t)?.version, committed.version);
    assert_eq!(db.diff(0, committed.version)?.added.len(), 1);
    let reset = db.restore("reset-1", 0)?;
    assert!(db.diff(0, reset.version)?.added.is_empty());
    assert_eq!(after.query(ask)?, Answer::Ask(true));
    Ok(())
}
```

Use `Database::s3(S3::from_env(bucket, prefix)?)?` for remote storage.
`Database::update(id, text)` executes one request. `begin` supports a sequence
of `apply` and `query` calls. Dropping the transaction aborts unpublished work.
A failed `apply` prevents commit. Reuse a snapshot for repeated reads.
`snapshot.reader.replay()` resets reader counters and budgets without evicting
pages. `db.take_io()` returns and resets totals across all database clones.

### Atomic batches and S3 publication

`Database::update_batch` and `Transaction::apply_batch` take ordered SPARQL
documents. Each is parsed independently. The planner collects the union
of the required graphs before executing the first operation and expands
to the full view when a scope is unknown. A single receipt covers the
document count and the length and bytes of each document in order.
Use `GroupUpdate::Batch` to include a whole batch as one member of a group.
There is no time-travel boundary between operations in the same batch.

```rust
use s3graph::{s3::S3, tx::{Database, PublicationOptions}};
use std::time::Duration;

fn save(client: S3) -> anyhow::Result<u64> {
    let db = Database::s3(client)?.with_publication_options(PublicationOptions {
        writer_pin_idle: Duration::from_secs(5),
        put_checksum: true,
        parallel_uploads: true,
    })?;
    let commit = db.update_batch("save-1", &[
        "INSERT DATA { <urn:item> <urn:revision> 1 }",
        "INSERT { <urn:item> <urn:published> ?v } WHERE { <urn:item> <urn:revision> ?v }",
    ])?;
    Ok(commit.version)
}
```

The example spells out the S3 defaults. To opt out before cloning a handle,
call `with_publication_options(PublicationOptions::disabled())`. Local
databases retain their original durability protocol. The
[HTTP example](HTTP.md#atomic-workflow-saves) covers the equivalent media type.

### Selective snapshots and shared metadata

`tx query` and the following Rust API bind a query to one retained snapshot.
Parsing and catalog selection happen during preparation. The reader is
private to that query, so other queries cannot accidentally see a partial
catalog. Use the ordinary `snapshot` API for multiple different queries,
status, or direct catalog inspection.

```rust
use s3graph::{query::Answer, tx::Database};

fn read(db: &Database) -> anyhow::Result<Answer> {
    let mut q = db.prepare_query(
        None, "SELECT ?v WHERE { GRAPH <urn:g> { ?s <urn:p> ?v } }", false,
    )?;
    let first = q.execute()?;
    q.replay(); // reset counters while retaining the reader's RDF buffers
    assert_eq!(q.execute()?, first);
    Ok(first)
}
```

The first argument is an optional version. `prepare_query_at` takes Unix
microseconds instead. The last argument enables the union default graph.
The [selector](src/tx/selective.rs) handles basic patterns, fixed and
variable GRAPH, simple joins, UNION, expression-free OPTIONAL, VALUES
and projection, DISTINCT, REDUCED and slice wrappers in SELECT, ASK and
CONSTRUCT. It takes the union of all possible matching branches. Fixed
graph names use exact directory lookups. Unrestricted graph variables
keep the whole graph directory, including empty names. Union-default
patterns cannot be restricted to the unnamed graph. For a mandatory
`GRAPH ?g` over a basic graph pattern, an outer
`FILTER(STRSTARTS(STR(?g), "urn:site:"))` restricts the graph directory
to the prefix interval in UTF-8 byte order. The reader checks each
candidate segment's graph before RDF prefetch. The original filter stays
in the query, including when the body filters a subject by prefix.
Explicit datasets keep their own selection. Unsupported algebra, including
other expression filters, grouping and property paths, uses the full
view. Missing summaries are conservative. Segment-local predicate postings
provide an exact second check when present.

Clones of a Database share an 8 MiB [LRU](src/tx/cache.rs) by default.
The key is a 16-byte pack ID plus a u32 page offset. Offset zero denotes
the complete verified immutable pack. A page hit checks expected pack
length, stored size, SHA-256 and level. A full pack hit checks length
and digest. Stored page bytes are hashed before decoding even when sliced
from a cached pack. Sibling pages share slices of the original `Bytes`.
The LRU charges the entire merged response once from the first retained
slice until the last slice leaves the cache, plus a descriptor allowance
per entry. Independent downloads have independent charges, even if their
byte ranges overlap. The budget excludes active reader buffers,
allocator overhead and decompression. The cache also admits verified
read-back buffers of newly written membership packs. Only a membership
probe can use those buffers. Snapshot readers must fetch and verify
the published root before sharing it with other readers. Receipt checks, GC, publication
and verification of newly written objects bypass it. Every open still acquires a lease, fetches
HEAD and checks retention. Reopening a CLI process starts with an empty
cache. Use `Options { cache_bytes: 0, lazy: false }` with
`Database::local_with_options` or `s3_with_options` for the original tree
control. `clear_metadata_cache()` leaves open views valid.

### Prepared catalog reuse

After acquiring a snapshot, a prepared query can reuse the most recent
eligible assembled catalog on the same database handle. The key includes
the selected version, all verified tree roots and a SHA-256 fingerprint
of the graph and predicate selection. Queries with different projections
or bindings can share the same selection. A prefix, a fixed graph and an
explicit dataset have distinct keys. The cache contains immutable leaf
buffers, the graph directory, object placement and deletion masks. Each
request gets a fresh reader with its own lease, execution state, visibility
policy and cancellation token. Neither pins nor answers are cached here.
Concurrent misses can assemble independent views without locking across I/O.

The 32 MiB default bounds one retained view. The charge includes decoded
leaf bytes, raw backing packs, directory capacities, routing arrays and an
allowance for descriptors. Active readers may keep old allocations alive
after eviction. A larger view executes without retention. Set
`db.with_catalog_cache_bytes(bytes)?` before cloning the handle to change
the target. Zero disables reuse. Setting `Options::cache_bytes` to zero
also disables it by default. `clear_metadata_cache()` clears both layers.
Use `db.io().catalog_hits` and `db.catalog_cache_bytes()` to inspect them.

## Visibility and conflicts

- Every operation in one transaction sees all preceding operations. A single
  DELETE/INSERT WHERE reads one frozen catalog and mask set. Deletes can only
  mask segments from that input, even after staging some inserts. This gives
  the effect of all deletes followed by all inserts. The query evaluator
  handles template blanks, unbound variables, WITH and USING. Graph IRIs
  refer to the local graph store.
- INSERT DATA creates fresh blank nodes per operation. A label shared across
  graphs in that operation identifies one node. Repeated triples have set
  semantics in each graph. Deleting a triple masks every visible copy.
  Reinsertion creates a fresh part. A DELETE in one graph leaves others alone.
- `Transaction::insert_nquads(&[u8])` appends a document to the private
  transaction with one blank node scope per call. It preserves the default
  and IRI-named graphs. A parse failure aborts the transaction.
- CREATE registers an empty graph. CLEAR retains its name. DROP removes it.
  DEFAULT, NAMED, ALL and SILENT are supported where applicable. The default
  graph always exists. LOAD, remote graph fetching and blank graph names
  are unsupported. The [HTTP server](HTTP.md) uses the same update path.
- Queries run on a pinned view. Successful writes serialize at replacement
  of the one HEAD, across all graphs in the database. Writers based on an
  older HEAD lose the conditional write, even for changes to unrelated graphs.
  Blind INSERT DATA and N-Quads batches reuse prepared
  segments, remap graph IDs by IRI and retry against the latest roots,
  giving up at 16 conflicts. An insert that skipped any visible triples
  or whole segments depends on the snapshot and returns `tx::Conflict`
  on a stale publication. A transaction that called `query`, a WHERE
  operation, deletion or compaction returns `tx::Conflict` on stale publication.
  Start a new transaction and reevaluate on the new snapshot. A read through
  a separate snapshot creates no dependency for a later blind append.
- The [HTTP server](HTTP.md#publication-and-retry) can replay an entire
  read-dependent request on a fresh snapshot after a confirmed conflict.
  The one-shot Rust methods `update` and `update_batch` also reevaluate
  once after a confirmed conflict on a reused HEAD for a read-dependent
  request. Explicit Rust transactions and the transaction CLI leave that
  choice to the caller. Failed attempts may leave unreferenced objects for GC.
- These guarantees require all clients to use the protocol, atomic local
  rename and working file locks, or strongly consistent GET and LIST with
  atomic conditional PUT. There is no transaction across separate prefixes.
  A compatible endpoint that ignores conditions is unsafe.

## Storage format

Integers are unsigned little-endian except for ordered tree keys. All SHA-256 values are 32 raw
bytes. Object keys use 32 lowercase hex digits after their prefix. The
wire format stores just the 16 bytes represented by those digits.
The [Rust codec](src/tx/wire.rs) writes fields consecutively without
alignment or reserved slots. An earlier JSON HEAD and zlib JSON manifests
remain readable. Publication writes the new format even when the parent
uses the earlier format.

### HEAD

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | ASCII `R226HDR1` |
| 8 | 8 | Current version |
| 16 | 8 | Oldest retained version, inclusive |
| 24 | 16 | Fresh fence nonce on every publication, including GC |
| 40 | 56 | Latest version reference, present only if version > 0 |

A version reference consists of the 16-byte suffix of a `tx-version-` key,
a u64 stored length and SHA-256 of the exact stored object. HEAD occupies
96 bytes, or 40 at version zero. A missing HEAD also denotes version zero.
HEAD is never compressed.

### Persistent catalog pack

Each publication writes an immutable `tx-version-…` root pack containing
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

| Tree / bit | Key | Leaf value | Rows per leaf, max |
| --- | --- | --- | ---: |
| 0 Segments | u64 stable ID starting at 1 | u32 tagged length, optional extent, part bytes, raw single-segment `R226CAT1` | 24 |
| 1 Graphs | u32 LE length and UTF-8 IRI, ordered by IRI bytes | Empty | 128 |
| 2 Receipts | SHA-256 of request ID | u64 original version and SHA-256 of intent | 24 |
| 3 History | u64 version then u64 timestamp | 56-byte version reference | 24 |
| 4 Activity | u32 LE length and UTF-8 IRI or a single zero byte for default | Four u64 values and optional membership page reference | 128 |
| 5 Projections | u32 LE length and UTF-8 projection IRI | [Model and source binding, object reference and digest](TRIPLE_PROJECTIONS.md#binary-layout) | 24 |

The optional projection root uses **bitmap bit 5** and **page kind 6**.
Kind 5 is already used by membership subtrees. A snapshot with no
projections has no projection root or extra reference. Readers built
before projection support reject packs with bit 5 set. Upgrade all
readers and writers before publishing the first projection.

The optional [activity index](ACTIVITY.md) stores live count, change version,
added and removed, in that order. A nonzero count carries a 61-byte
reference to a tree of kind 5. These subtrees have no bit in the root
bitmap. Their internal rows concatenate the canonical triple key with
the child reference. A leaf starts with bytes 5 and 0 followed by up to
512 sorted keys. Each key uses a one-byte length for 1–254 bytes or
0xff and a u32 LE length, then the key bytes. There is no offset table
on these sequential leaves. Old readers reject bit 4. Upgrade all clients
before initializing the index.

The graph registry preserves empty named graphs. A segment uses a local
graph table with ID zero for its IRI, or no named graph for the default.
The reader maps these to dense ordinals in the selected snapshot. Each
part contains the 16-byte `tx-data-` suffix, its 32-byte SHA-256 and
`(part_length - 48) / 12` deletion masks. These are sorted numeric triples
of u32 local IDs in SPO order. POS and OSP permutations rotate to SPO
before a binary search of the borrowed mask. This also applies to cached
subject ranges and adaptive joins. No fields are added to live triples.

The low 31 bits of the length give `part_length`. Bit 31 marks a shared
RDF object. The segment leaf value starts with these fields, with all
integers little-endian and no padding.

| Field | Loose byte offset | Packed byte offset | Size |
| --- | ---: | ---: | ---: |
| Tagged length | 0 | 0 | 4 |
| Segment base within physical object | — | 4 | 4 |
| Physical object length | — | 8 | 4 |
| Physical key suffix | 4 | 12 | 16 |
| SHA-256 of the entire physical object | 20 | 28 | 32 |
| Sorted SPO masks | 52 | 60 | 12 per mask |
| Raw local catalog | 4 + part_length | 12 + part_length | remainder |

The extent is outside the length. An unpacked value remains byte-for-byte
compatible. Readers predating the high bit reject packed leaves. The local
catalog contains the logical segment length. Each **segment** holds one
immutable section with compact adaptive-v1 indexes and an R226DIC1 dictionary. The segment catalog contains its size
and section-local predicate metadata. Statistics may count deleted rows
until compaction. A read shares raw page slices or the output of one
decompression per page decode. Parsing allocates routing data, entry
descriptors and graph ID mappings. A general snapshot open scans all live
graph and segment metadata. A prepared query can avoid unrelated subtrees.
The reader does not fetch RDF until needed.

### How lookup and publication scale

Both fields of the history key increase together for dated versions.
A predecessor search by either field descends one path, then opens the
selected pack. HEAD points to the latest pack directly. Lookup cost depends
on tree height and active catalog size, independent of the number of
intermediate versions that would have to be replayed in a delta chain.

Indexed standalone INSERT DATA reads the receipt and relevant graph
membership paths. It skips the scan of candidate segment metadata.
The segment-only control uses graph summaries to prune unrelated pages.
Read-dependent general updates expand the active catalog once. A sorted batch
rewrites the touched leaves and ancestors. Leaves target 64 KiB with an
exception for a single larger row. Empty children disappear. Partially
filled pages are not rebalanced after deletions. Sequential appends reuse
full leaves. The history index covers older versions, avoiding a cyclic
reference to its own pack.

Readers also support full `R226TXN1` and earlier JSON manifests by parent
traversal. The first new commit over these scans retained history once,
indexes legacy references with a zero date, and converts the active catalog
and receipts. This one-time conversion must fit in a pack. A legacy restore
re-encodes the selected metadata. Each S3 registration owns a unique immutable
`tx-pin-<32 hex digits>` key. Writers, administrative reads, historical
resolution guards and older clients use the six bytes `active`. A resolved
reader stores a 24-byte record without padding.

| Offset | Bytes | Value |
|---:|---:|---|
| 0 | 8 | ASCII `S3GRPIN1` |
| 8 | 8 | Snapshot version, unsigned little-endian |
| 16 | 8 | Bitwise complement of the version, unsigned little-endian |

The complement catches inconsistent version bytes. Unknown or damaged pins
stop collection. A pin deleted between LIST and GET no longer protects a
reader. A transport failure stops collection. The key is never reused.

## Independent S3 pin registration

Each enabled S3 pool uses one table owner and one idle cleanup worker by
default. To use inline registration with a mutex, call
`db.with_pin_owner(false)?` before cloning the database or start the
server with `--pin-owner=false`. Local databases keep their file locks.

The owner hands each caller a reference to the registration for its
version. One caller creates the remote pin outside the owner. Other
callers of that version await the same result. A failure propagates
to every waiter and the last release removes the failed entry so the
next request can try again. A slow historical registration leaves the
current version available. Only a successful registration can replace
the idle latest pin. The writer pool is separate and still hands off
each acknowledged HEAD at most once.

This changes local coordination. The acquisition fence, latest HEAD
validation, GC checks, conditional publication and on-disk format stay
the same. Message passing and same-version initialization can still wait.

## Publication and recovery

1. Acquire a shared reader lock on disk or an active writer pin on S3.
   With writer reuse enabled, handles cloned from the same database share
   an unversioned active pin, separate from reader pins. The idle interval
   starts after the last writer or commit group releases it. GC on this
   handle drains an idle registration. Other collectors defer sweeping
   while the pin exists. Continuous traffic may require a pause for GC.
   Crash recovery follows the same stale-pin rules as a single writer.
   A new registration requires a fresh HEAD read after acquiring protection.
   All paths check the version, digest, length and accessed pages.

   S3 writer HEAD reuse is enabled by default. To disable it, call
   `db.with_writer_head_reuse(false)?` before cloning the handle.
   Under one continuously active writer pin, a
   successful conditional HEAD PUT can supply its published root and one
   usable response ETag to the next `begin_group`, `update` or `update_batch`.
   A single writer consumes the pair. Expiring or draining the pin also
   discards the pair. Missing or unusable PUT validators simply leave the
   next writer to read HEAD. Acknowledged writes are never repeated to
   obtain a validator. Explicit `begin` and snapshot reads always read HEAD.

   This base is speculative. Publication still requires the store to enforce
   the exact `If-Match` condition. A stale base can cost extra uploads before
   the conflict is detected. Retry a confirmed group conflict with the same
   IDs and bodies on a new base. When a group only replays or rejects requests,
   it confirms the base with a GET before returning those outcomes. One-shot
   updates also validate replays and rejections and reevaluate if necessary.
2. Write new immutable dependencies under fresh names. By default the
   writer reads the referenced staged bytes back and verifies their length
   and digest. With `put_checksum`, a successful single-part PUT with one
   matching signed-request SHA-256 checksum echoed by the store can replace
   read-back. A missing checksum requires read-back. HTTP 501 on a
   checksummed immutable create permits one retry without the checksum,
   still with `If-None-Match: *` and mandatory read-back. A wrong or repeated
   checksum, other failed PUT or failed verification blocks HEAD publication.
   This relies on a trusted store that validates uploaded checksums.
   With `parallel_uploads`, small RDF objects can stay in transaction-private
   `Bytes` until commit. Private readers see checked slices of those bytes.
   Up to eight objects totaling up to 8 MiB of payload can be deferred per
   transaction. Larger or excess objects use the ordinary staging path.
   The bound excludes allocator capacity, in-progress encoding and metadata.
   The writer uploads each surviving deferred key once alongside the catalog
   and joins the workers before publishing HEAD. Failed writes can leave
   unreachable immutable objects for a future sweep.
   Previously committed objects remain immutable. The reader verifies
   accessed pages using existing pins.
3. Locally, sync each temporary file, persist immutable keys without replacing
   them and sync the containing directory. Under the stable `.tx-publish` lock,
   compare the observed HEAD digest to the current one, rename the staged
   HEAD atomically and sync the directory. S3 uses `If-None-Match: *` on all
   creates, including the first HEAD. Replacing HEAD uses `If-Match` with the
   [validator from the original GET](#s3-conditional-writes). HTTP 409 and
   412 are treated as conflicts.
4. Drop the lease. An interrupted writer can leave unreachable objects.
   Reopening follows HEAD and never promotes a staged pack on its own.

Receipts map SHA-256 of the request ID to its original version and intent
digest. The intent hashes each operation kind followed by the little-endian
u64 payload length and the payload bytes. Updates use the exact UTF-8 text
per `apply` call, N-Quads the raw document bytes with a distinct `nquads`
operation tag, imports the original pin bytes, restore a u64 target version
and compaction an empty payload. A conditional restore adds the
`expected-version` tag with the expected HEAD version as a little-endian u64.
A retry with a committed ID skips mutation and validates the digest
at commit. A mismatched request fails. Retried interactive transactions
must resubmit their original writes without repeating intermediate queries.
A lost HEAD response triggers a receipt lookup. If the outcome remains
uncertain, retry the same ID and contents. Receipts survive collection even
if their original snapshot has expired. External side effects are outside
this guarantee.

### S3 conditional writes

`S3::from_env` reads `S3GRAPH_S3_IF_MATCH` once per client. The setting
applies to the HEAD object for individual commits, grouped commits and GC
fences. It leaves create-only writes, including pins and immutable data,
unchanged.

- Unset or `verbatim` sends the original ETag, including the quotes in
  [standard HTTP entity tags](https://www.rfc-editor.org/rfc/rfc9110.html#section-13.1.1).
- `unquoted` removes one pair of surrounding double quotes. For example,
  `"aB12-7"` becomes `If-Match: aB12-7`. The token is opaque. Case and
  multipart suffixes are preserved. A bare token in either mode must be
  nonempty and contain only ASCII letters, digits, `-`, `.`, `_` or `~`.
  An unsafe conversion such as `"*"` fails when reading HEAD. Missing,
  duplicate, weak or list validators also fail before publication.

Some gateways compare the header literally against a stored bare ETag
([Ceph RGW 19.2.3](https://github.com/ceph/ceph/blob/v19.2.3/src/rgw/driver/rados/rgw_rados.cc#L6041-L6053)).
[Hetzner uses Ceph](https://docs.hetzner.com/storage/object-storage/overview/)
and [excludes conditional PUT on versioned buckets](https://docs.hetzner.com/storage/object-storage/supported-actions/).
Use an unversioned bucket there. Enable `unquoted` only for an endpoint
known to require it and to reject stale tags atomically. The client does
not check bucket versioning or probe the service. The [loopback tests](src/s3/conditional_tests.rs)
simulate both header conventions without qualifying any live endpoint.

A 412 alone cannot diagnose a quoting problem. Each publication attempt
sends one conditional PUT. No response causes a change of format or an
unconditional overwrite. A blind append may still rebase after a conflict
using the latest HEAD and receipts. On an uncertain PUT outcome, individual
commits check the request ID and intent, and groups check their exact final
root in the published history. If publication cannot be confirmed, retry
with the same IDs and contents. GC stops before sweeping on a failed fence.

## Packing RDF across graphs

### Checking individual triples

The [membership probe](src/tx/membership.rs) runs after graph-local
dictionary ordering and SPO sorting and before encoding the segment.
The same sorted input drives all three indexes. A reusable byte buffer
assembles one canonical key at a time. Each separator routes a contiguous
slice of candidate IDs. Sibling ranges are prefetched together where possible.
Leaves are verified and decoded once per visited path during the probe.
Their keys are compared as borrowed slices. There is no separate graph hash
table, per-triple disk field or filter-wide mutex. The read-back cache uses
short critical sections around immutable buffer lookup and eviction.

A hit mask and a dense-ID remap remove matches and unused terms in place.
[Transaction-local sections](ACTIVITY.md) retain the writer's SPO ID
rows. Subsequent batches probe earlier sections using fingerprints followed
by exact RDF comparisons. A sorted merge streams their canonical keys into
the persistent membership tree at commit. Private changes, including
spilled keys, override committed membership.
CLEAR and DROP invalidate the previous set. General updates, compaction and
physical rewrites keep their own staging semantics. An all-duplicate batch
still publishes a receipt and version for a new request ID. A failed or
replayed request adds nothing to `Io::deduplicated_triples`. This counter
tracks rows removed before encoding. No compressed byte estimate is
attributed to these rows.

This is an optimization of the observed snapshot. Two blind writers
with no existing matches can still race and publish partially overlapping
segments after rebase. Logical RDF remains a set. Existing overlap can be
removed with `compact --graph`.

### Reusing identical visible segments

With the segment-only policy or without index coverage, the writer checks
unmasked segments of the same graph in its current snapshot and its
staged inserts. The comparison uses the graph name, segment length, row
count and the offsets, sizes and SHA-256 digests of the dictionary and
three index roots. These roots authenticate the pages beneath them. A
whole-object digest would miss a repeated graph when its neighbors in a
pack changed. No RDF GET, new catalog fields or on-disk padding are needed.

The writer still parses, orders and encodes the incoming graph. On a
match it truncates that segment from the pending pack. Other graphs in
the request can still require an upload. A new request ID still publishes
a receipt, version and HEAD even if every graph matched. The
`Io::deduplicated_bytes` counter reports encoded segment bytes saved by
successful commits, excluding idempotent replays and already-staged bytes.

Masked segments, partial overlaps, different encodings and fresh blank
node identities take the ordinary write path. WHERE operations and
maintenance also bypass this shortcut. If a concurrent writer publishes
the same data after upload, rebasing a blind append can drop the redundant
reference. A later rebase checks the original staged inputs again.
Unreferenced objects remain eligible for GC.

### During INSERT

Both the streaming parser and the general SPARQL Update path group triples
by graph. The [transaction writer](src/tx/manifest.rs) automatically packs
the resulting segments **before** sending any of them to storage. A single
`INSERT DATA` can write many graphs in one physical RDF object. Graphs
retain separate dictionaries, postings, SPO/POS/OSP indexes and masks.
The operation creates no intermediate loose objects. It does not rewrite
previously committed data.

The target is 8 MiB of encoded RDF bytes. Each segment starts with fresh
segment-relative offsets and appends directly to the same `BytesMut`.
There is no separator or alignment padding. When the next complete segment
would cross the target, the writer splits off the preceding bytes and
keeps the suffix for the next object. A segment larger than the target
stands alone. A single segment uses the original loose representation.
Two or more segments use the existing eight-byte extent per catalog leaf.
The commit verifies each distinct staged object once before publishing
HEAD, including after multiple graphs share it. A blind append can reuse
the same immutable object if a concurrent writer wins publication.

Buffer growth can move bytes. The encoded buffer can hold a partial pack
plus one complete incoming segment, in addition to dictionary and writer
state. Splitting and freezing share the allocation. The blocking S3 client
accepts the resulting `Bytes` without an extra full-body clone. Compression,
transport and verification still have their own buffers.

Packing stops at an operation boundary. Separate `apply` calls and separate
operations in a compound request can each produce a new object. A
read-dependent INSERT template packs the graphs in each staging batch.
Later operations in the same transaction immediately see staged data.
See the [paired DKG writes](benches/INSERT_PACKING.md).

### Packing existing objects

```sh
s3graph tx work/live pack --id pack-1 --object-bytes 65536
s3graph tx work/live status
```

`db.pack("pack-1", 65536)?` commits one maintenance transaction.
`tx.pack(65536)?` stages the same changes inside an existing transaction.
The request kind is `pack-rdf-v1` with the target as a little-endian u32.
Reusing the same request ID checks this intent. Concurrent writes can cause
a conflict. Retry against the current catalog. A standalone pass that finds
no group returns `None` (CLI `null`) without publishing a receipt.

The target defaults to 8 MiB, with a maximum of 16 MiB. A smaller target
can work better for short ranges on loopback MinIO. See the [DKG
measurements](DKG_PACK.md). This explicit maintenance pass groups
loose segments up to 64 KiB separately from larger
segments, preserving catalog order within each group. This keeps candidates
for whole-section prefetch close. Oversized segments and singletons stay
in place. The standalone and transactional writers share the greedy
whole-segment grouping algorithm.

Each source is checked against its original digest before concatenation.
The writer buffers one output at a time, copies the unchanged segment
bytes with zero added padding and verifies each new physical object once
before the HEAD swap. Transport and verification can allocate further
buffers. Segment IDs, graph names, page pins, local term IDs and masks
survive. Each packed leaf costs eight extra bytes before compression.
Readers translate logical ranges to physical offsets, check bounds,
consistent hashes and lengths, and reject overlapping selected extents.
A selective view can start inside an object or skip segments altogether.
A single coalesced response supplies shared `Bytes` slices. Adaptive
indexes and compressed dictionary frames still need decoding.

A deletion mask or graph removal updates the catalog. Objects can retain
unreachable byte ranges. GC keeps the entire key while any retained
segment references it. Full `tx compact` can rewrite live RDF into loose
segments to reclaim holes, followed by another pack pass. Old versions
keep the previous keys until retention allows collection. The `objects`
field in `tx status` counts the physical RDF keys in the selected view.

## Incremental maintenance

```sh
s3graph tx work/live maintain --id pass-1 --small-segments 8 --catalog-packs 4
```

This is an explicit operation. The CLI defaults to the thresholds above.
Zero disables either pass. In Rust call
`db.maintain(id, Maintenance { small_segments: 8, catalog_packs: 4 })`.
It returns `None` (CLI `null`) without publishing a version or recording a
receipt if neither threshold is met. `tx.maintain(options)` instead stages
work in an existing transaction. Both thresholds enter the request
digest as two little-endian u32 values in the order shown.

- **RDF pass.** Select the graph with the most qualifying segments,
  including the default graph. Merge up to 256 segments of at most 64 KiB
  each from that graph. The minimum count is 2–256. Only selected segments
  supply RDF. The existing reader applies masks and deduplicates triples.
  Re-encoding carries blank node identity and the graph registry forward.
  Other segments keep their data keys and masks. The output may split at
  the normal writer limits. The 16 MiB input bound is on stored bytes.
- **Catalog pass.** Count distinct physical packs reached by the active
  graph and segment trees in the base snapshot. When the count reaches
  the configured threshold (at least two), write those trees into the new
  version pack, preserving stable segment IDs. A metadata-only pass never
  reads or rewrites RDF. The new pack still has to fit the 16 MiB limit.
  Receipt and history trees continue using ordinary path copying.

Both passes currently expand the active catalog. They can share one atomic
publication and can conflict with concurrent writers. Replan on conflict.
A segment staged and then merged within the same transaction becomes
unreachable and is eligible for GC. A pinned reader or retained historical
root continues to use the old objects. See [costs and limits](GET_COST.md).

## Compaction and GC

`tx import` reads a standalone local v1 or packed v2 snapshot into an empty
database without modifying its files. `tx compact` streams visible RDF,
preserves blank node identity and empty graph names, and publishes fresh
segments without old masks. Both re-encode data. The standalone `compact`
command still concatenates existing segment bytes.

`gc --keep N` keeps the newest N versions including HEAD. Retention can
only advance. The collector follows the retained catalog and activity roots,
nested membership trees, the current receipt and history trees and all
referenced page packs. It marks shared pages once and sweeps only
previously listed, unreferenced transaction keys. Expired versions immediately become inaccessible. The next commit
trims expired history keys. Packs that contain even one live page survive
until that page becomes unreachable and another collection runs. On disk
it needs an exclusive `.tx-readers` lock. Every local reader or transaction
has a shared lock. Dropping the final reference to a lease explicitly
unlocks its file so a transient duplicate descriptor from a concurrent
process launch cannot prolong the lease. Other leases keep their own locks.

S3 readers publish the version they need. The collector takes the minimum
across all owners. With HEAD at v1000, a ten-version retention window and
a reader at v980, GC keeps v980 through v1000. After that reader finishes,
the next collection can advance to v991. The bound never moves backward.

1. Read the existing pins and HEAD. A writer or other `active` pin stops
   collection because it can depend on objects outside the retained roots.
2. List candidates and mark all objects reachable from the retained range.
   Conditionally publish the new retention bound and a fresh fence on HEAD.
3. Read the pins again. An older registration that appeared during the
   first scan, or a new unversioned pin, defers deletion. Check the fence
   again before sweeping. A conflicting publication can also defer deletion.
   In either case the retention change can already be visible. Rerun GC
   after the conflicting operation finishes. All writers use fresh keys.

A new latest-version reader observes HEAD, registers its version, then
checks HEAD again before accessing the catalog. If GC retired the observed
version in the gap, the reader retries on the latest HEAD. Reuse requires
the same registration to exist before the fresh HEAD read. This ordering
also covers a reader registering after the collector's second scan.
Historical reads protect the history traversal with an unversioned pin
until the exact version has its own verified registration.

[Prepared queries](HTTP.md#sharing-s3-reader-pins) share one pin per
distinct active version on the same S3 database handle by default.
At most one idle pin remains for reuse, for one second after its last
reader. Moving to a later version retires an idle older pin immediately.
The server can therefore collect old objects during continuous reads.

S3 pins never time out. A crashed process or a failed pin DELETE can leave
a pin indefinitely. Stop all clients for that prefix and verify there are
no outstanding operations before offline recovery. List pins with
`tx "$PREFIX" --bucket "$BUCKET" pins`. Release only a confirmed abandoned
one using `release-abandoned-pin --owner-stopped NAME`, then rerun GC.
Removing a live pin can destroy an active snapshot.

## Limits

- Each pack may occupy at most 16 MiB. The active catalog row budget is
  64 MiB. A page must decode to less than 64 MiB. Tree depth is limited
  to level 16 and traversal to one million distinct pages per visited set.
  The traversal cache accounts for 16 MiB of stored buffers. Shared slices
  can outlive eviction. The writer separately checks 64 MiB of logical
  predicate and statistics expansion when materializing a catalog.
- Receipts never expire. Old packs can remain live due to shared pages.
  A graph with many single-row appends can accumulate many RDF segments.
  `compact` rewrites active data and masks. It does not repack receipt
  pages. General snapshots still read metadata for every active segment.
- For one INSERT DATA operation the [local spargebra extension](vendor/spargebra-zero-copy-stream/STREAMING.md)
  feeds triples directly into graph-local dictionaries. Unchanged tokens
  borrow the request text. Prefix expansion, escapes, blank nodes and other
  normalization can require owned terms. A compound request still goes
  through the standard parser, including cross-operation blank-node checks.
- N-Quads parsing consumes one quad at a time. For [streaming HTTP
  uploads](HTTP.md#streaming-uploads), `PreparedUpload::nquads` and
  `PreparedUpload::sparql` take a reader and an optional exact byte length.
  The latter returns the original bytes for a general update. Reuse a prepared
  insert only for retries of the same logical request. Each new request
  needs its own blank-node scope. Call `Transaction::apply_upload` before
  other writes, or supply `GroupUpdate::Upload`. The replay stream is private
  local scratch space. No new persistent RDF or catalog format is required.
- The writer sorts local IDs in memory per graph and batch. Buffered inserts
  use one batch. A streamed insert can produce several sections in a graph.
  The default membership index checks earlier batches in the same operation. An operation still allows 250,000 candidate changes before
  deduplication. Serialized terms must be shorter than 65,535 bytes.
  Read-dependent changes and compaction keep a 32 MiB staging target,
  counting ID rows and newly interned text. No request byte limit is
  implied by this target.
- The CLI loads a complete UTF-8 request. The streaming fold retains the
  input, dictionary, ID rows and any expanded subject group. Encoding,
  compression, verification and transport allocate additional buffers.
  General SPARQL updates can still build the full syntax tree. These
  checks do not bound process RSS. Limit untrusted requests at the
  application boundary. See [streaming measurements](benches/STREAMING_INSERT.md).
- Import, updates and compaction also use the [reader budgets](README.md#limits).
  A large multi-section scan can hit the cross-section deduplication limit.
  Deletion currently probes each relevant section. Inputs must be trusted.
  Compaction chunks output by graph and buffer size.
- Process exit tests cover both sides of publication on local disk. They
  do not establish behavior under hardware power loss, disk controller
  failures, network partitions or an arbitrary S3 provider.

## Measurements

The measurements below predate shared metadata caching and selective reads.
See [GET costs](GET_COST.md) for the six current controls.

The [Rust harness](benches/transactions.rs) used five fresh databases per
backend on Apple M3, macOS 15.5, Rust 1.93.0 in release mode. Remote trials
ran exclusively on HTTPS loopback MinIO. Each database began with two
two-writer races and a single insert, followed by DROP ALL. A single
INSERT DATA then wrote 6,000 quads across two named graphs. Each graph had
1,500 subjects, two predicates and one integer value per subject.
[All 260 observations](evidence/transactions-tree.jsonl) include per-trial
I/O. In the log, `legacy_*` labels the standalone reader. Both readers in
this run used binary metadata.

This is a small catalog. Here, an insert writes more bytes than the
[previous binary writer](evidence/transactions-binary.jsonl), 2,520 B
versus 1,933 B on MinIO. Initial transactional metadata also grew from
1,180 B to 2,387 B. The [growing history trial](HISTORY.md) shows
smaller writes with more segments and the cost of reopening older versions.
The earlier [JSON measurements](evidence/transactions.jsonl) and
[standalone catalog benchmark](benches/README.md#binary-catalog) remain available.

### Writes

All times are medians in milliseconds. Bytes are medians per operation for
the MinIO client, including pins and verification reads. GET includes LIST.
Writes count acknowledged payload bytes. No HTTP headers, failed response
bodies, TLS framing or storage-engine internal traffic are included.
`put_bytes` additionally counts bodies submitted to rejected PUTs. Local
counters count logical object operations, excluding lock files, fsync and
the internal HEAD comparison. Their duration is included in wall time.

| Operation | Disk ms | MinIO ms | GET / PUT / DELETE | Read B | Written B |
| --- | ---: | ---: | ---: | ---: | ---: |
| First HEAD race, two commits | 63.873 | 61.302 | 9 / 10 / 2 | 4,587 | 4,019 |
| Existing HEAD race, two commits | 65.408 | 40.117 | 12 / 10 / 2 | 9,554 | 5,615 |
| Insert one triple | 28.892 | 6.434 | 4 / 4 / 1 | 4,076 | 2,520 |
| Insert 6,000 quads | 60.930 | 28.510 | 5 / 5 / 1 | 78,356 | 77,351 |
| Delete one triple | 18.419 | 8.002 | 10 / 3 / 1 | 17,848 | 2,525 |
| Move 100 values via DELETE/INSERT WHERE | 34.148 | 15.081 | 17 / 4 / 1 | 61,695 | 4,176 |
| Reject stale WHERE, commit phase only | 13.569 | 3.593 | 4 / 2 / 1 | 6,882 | 2,711 |
| Retry already committed WHERE | 4.574 | 2.188 | 2 / 1 / 1 | 2,809 | 6 |
| Compact visible triples | 55.313 | 26.786 | 9 / 5 / 1 | 155,985 | 76,927 |
| CLEAR one graph | 18.448 | 4.824 | 4 / 3 / 1 | 4,945 | 2,485 |
| Collect and keep two versions | 14.573 | 19.197 | 8 / 1 / 20 | 13,201 | 96 |

The table above predates automatic INSERT packing. A transaction creates
a pin (PUT), opens HEAD and the current catalog pack (two
GETs for an existing database), loads any missing tree pages by range,
writes and verifies each physical RDF object (PUT and GET), writes and verifies one
catalog pack (PUT and GET), conditionally replaces HEAD (PUT), then removes the
pin (DELETE). An uncontended blind insert with N new physical RDF objects on an
existing database costs N + 3 GETs plus any extra page reads, N + 3 PUTs
and one DELETE. The first commit skips the current pack GET. One INSERT
DATA groups triples by graph. Multiple `apply` calls can create multiple
segments for the same graph.

Each pair of concurrent writers began from the same version. Exactly one
publication conflicted in each race, then both changes became visible.
Every stale WHERE commit returned a conflict. These counts reflect
deliberate contention. They do not estimate a production conflict rate.

### Reads

The fixture uses the same exact predicate index and RDF terms for both
readers. The query joins kind and value for one fixed graph. The harness
checks every sorted result row against generated expected bindings, with
1,500 rows initially and 1,399 after deletion and transfer. The old pinned
reader and reopened version still returned 1,500 rows. The 100 transferred
values went to the second graph. Its count rose from 3,000 to 3,100.

| View | Disk open + first ms | MinIO open + first ms | Disk warm ms | MinIO warm ms | MinIO GET / PUT on open + first | Data B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Standalone | 4.750 | 4.812 | 3.951 | 3.426 | 2 / 0 | 37,479 |
| Transactional | 6.528 | 6.887 | 4.757 | 3.914 | 3 / 1 | 37,479 |
| With 101 masked rows | 5.556 | 6.171 | 4.571 | 3.246 | 4 / 1 | 37,479 |
| After compaction | 4.825 | 5.651 | 3.824 | 3.792 | 4 / 1 | 36,520 |

Open plus first is the median of per-trial sums. Clients had established
connections. The reader page cache started empty. Neither OS nor server
caches were flushed. All warm queries issued zero requests. Dropping the
initial transactional reader cost another DELETE and a median 1.464 ms on
MinIO. Initial metadata reads totaled 734 B standalone and 2,387 B versioned.
Five trials on small, highly compressible graphs give no tail-latency or
large-catalog guarantee. Local writes include file and directory sync.
MinIO times end at server acknowledgements and depend on its configuration.

Peak client RSS from macOS `/usr/bin/time -l` was 30,588,928 B on disk and
32,653,312 B on MinIO. Peak physical footprint was 13,469,120 B and
12,895,680 B respectively. This covers the complete five-trial process
including fixture generation, checks and cleanup. The MinIO server was
outside the measured process. No hard RSS limit was imposed by the harness.

## Reproduction

The [two-server write comparison](benches/S3_WRITES.md) includes HTTPS
MinIO and RustFS, per-request overhead, DKG inserts and mutations.

```sh
cargo bench --locked --bench transactions -- disk
cargo bench --locked --bench transactions -- minio
# With the separate RustFS environment
cargo bench --locked --bench transactions -- rustfs
```

The second command requires the [local MinIO environment](benches/README.md#local-minio-matrix),
including `RFC226_BUCKET`, a non-versioned bucket, and exactly
`AWS_ENDPOINT_URL_S3=https://127.0.0.1:9000`. Leave `S3GRAPH_RUSTFS` unset.
Each trial checks a fresh random prefix, writes only there, cleans it and
verifies an empty listing. Setup and cleanup are outside operation timings.
For client RSS, build with `cargo bench --locked --bench transactions --no-run`
and run the reported executable under `/usr/bin/time -l` with one argument,
`disk`, `minio` or `rustfs`.

The [integration suite](tests/transactions.rs) covers snapshots, writer
races, retries, CLI, import, graph identity, duplicate removal, all index
orders and adaptive join parity. [Process tests](src/tx/tests.rs) inject
exit before and after publication and hide an acknowledgement. The
[W3C tests](benches/README.md#optional-original-files-and-w3c-tests) run 61
UpdateEvaluationTest cases across basic-update, clear, delete, delete-data,
delete-insert, delete-where and drop. They compare graph names and canonical
RDF graphs before and after compaction with both evaluator builds. The
separate query suite runs 272 checks across builds and reader configurations.
