# Graph activity at snapshot boundaries

[Dashboard and API](HTTP.md#dashboard) · [Wire format](TRANSACTIONS.md#persistent-catalog-pack) · [Writer](src/tx/membership.rs) · [Report](src/tx/activity.rs)

A quad is counted once per graph while it is visible in any segment.
The table and headline compare the start and end of the selected window.
Every point on the line has its own two endpoints. If the same quad is
inserted in minute two and deleted in minute four, the line can show +1
and −1 while the window shows zero additions and zero removals. Both
changes disappear when they fall inside one sample interval.

## Existing databases

New databases build the index on their first commit. For an existing
database, check `indexed` in `GET /api/activity/10`. It describes HEAD
only. An older binary may omit the field entirely.

1. Upgrade all readers, writers and collectors before enabling the index.
   Older binaries reject the new root bit. Keep a recoverable pre-upgrade
   snapshot if a downgrade is required.
2. With a fresh request ID, run the following once against the intended
   database. Allow time for one pass over its current RDF and free local
   scratch space for large inputs. A quiet period reduces CAS conflicts.

   ```sh
   s3graph tx "$DATABASE" index-activity --id activity-baseline-1
   ```

3. Reuse the same ID for an uncertain result or a conflict. The Rust API
   is `Database::index_activity(id)`. A successful call publishes a new
   version with unchanged visible RDF. It preserves request receipts and
   retained versions. A repeated ID returns the original receipt. A fresh
   ID on an indexed database publishes a no-op version without a rescan.
4. Check that the API returns `indexed: true` after the report cache
   expires (up to 15 seconds). Quads is available immediately at the new
   version. For fully indexed comparisons, both endpoints of each interval
   must be covered. Live windows move past the baseline with wall time.
   A **Last commit** window only advances with new commits. There is no
   need to shorten retention.

A regular write on an older unindexed database leaves it unindexed.
Initialization streams visible SPO rows with their segment dictionaries
and deletion masks, deduplicating across segments. It never rewrites RDF
objects or invents historical change counts. Restoring a retained
pre-index version into an indexed database builds membership for that
restored view as part of the restore.

For dated boundaries that predate coverage, the previous bounded scan
remains available. These comparisons can still read RDF. An exhausted
scan budget or a missing historical timestamp sets `partial` on affected
comparisons. Their Added and Removed fields must be treated as incomplete.
An unknown live count is null. The dashboard marks unavailable values with
a dash. Retention clips the window to the oldest available dated snapshot.

## Publication and reads

- The activity directory maps each graph IRI to a live count, change
  version, additions, removals and a persistent B+ tree of visible triples.
  A zero byte identifies the default graph and marks coverage even in an
  empty database. Missing named entries have zero members. The separate
  graph registry preserves empty named graphs.
- Each key concatenates the three canonical RDF terms with single spaces.
  Subjects and predicates have no spaces. The final object can contain
  spaces. These are full keys, so dictionary ordinals, hash collisions and
  pack placement cannot conflate terms. Blank nodes retain the identities
  assigned by the update parser. The writer reuses the normalized batch
  terms and rows before releasing them.
- Within a transaction, the last operation on a key wins. Within one
  DELETE/INSERT WHERE, insertion wins even when a later flush emits a
  delete. A graph clear discards earlier pending edits to that graph.
  The sorted edits update only touched membership paths. Leaf insertions
  and removals count actual transitions. A clear to empty drops the root
  using the previous count. A clear followed by repopulation compares the
  two sets to account for retained triples. Packing, maintenance and
  compaction preserve membership. Restore can reuse retained roots.
- The version pack references both RDF metadata and activity pages.
  Small changed membership paths stay inline. Bulk paths use verified
  immutable version packs, with a 2 MiB flush target and a separate final
  pack when the buffered data exceeds 32 KiB. A single HEAD CAS publishes
  everything. A rebased append re-evaluates its keys against the winning
  root. Receipt replays do no additional logical work. GC marks the nested
  trees of every retained snapshot, including pages shared with expired
  versions. A failed publication can leave unreachable packs until GC.
- A comparison against an empty set uses the other count. Adjacent commits
  can use their version-tagged counts. Otherwise two ordered cursors skip
  identical subtrees and merge changed leaves, counting left-only and
  right-only keys. This works across page splits and different tree heights.
  The refresh cache retains at most 1,024 page-pair results. A broad change
  can still require comparing most of both membership indexes.
- Transaction-local [sections](src/tx/membership/run.rs) keep the original
  12-byte SPO ID rows and one private copy of each distinct term. A u32
  offset per term plus a final sentinel indexes a contiguous byte buffer.
  The high bit on the start offset indicates Zstd. Only terms of at least
  1,024 bytes that shrink are compressed. This private representation can
  outlive borrowed request text and survive a retry.
- A second batch probing the same private graph builds a sorted array of
  two u32s per row, a randomized fingerprint of the three length-delimited
  terms and a row ordinal within that section. Lookup compares all three
  RDF terms on every candidate, including collisions. No hash is persisted.
  The normal single-batch path avoids allocating this array.
- At publication a sorted merge holds one current key per private section.
  The B+ writer streams edits against existing keys. It buffers at most two
  leaf targets or a single oversize key, then folds separators into parent
  pages as they fill. Untouched children keep their immutable references.
  Persistent keys and historical comparisons use the same full lexical
  order as before. Indexing an existing snapshot still stages full keys.
- The 32 MiB change buffer target includes ID arrays, offsets, term data
  and space for lazy probes. Overflow or a merge fan-in of 128 sections
  on one graph spills pending edits to an anonymous local redb file with
  an 8 MiB cache. Oversize batches can stream their keys directly there.
  Process RSS also includes HTTP bodies, parsing, graph bookkeeping,
  temporary allocations, page buffers and caches. Metadata packs and
  scratch storage contain sensitive RDF data.
- [HTTP measurements](evidence/membership-ids/README.md) cover 50 cases,
  including graph overlap, long literals and LUBM ingestion.
- Active RDF sums physical segment lengths including masked rows. Activity
  pages contribute to catalog storage. Inventory still lists objects and
  can include staged or orphaned writes. Covered reports still open catalog
  metadata for sampled versions. They perform zero RDF object reads.

## Local measurements

[Harness](examples/activity_cost.rs) · [Before](evidence/activity/before.jsonl) · [After](evidence/activity/after.jsonl)

Apple M3, macOS 15.5, Rust 1.93.0, release, local temporary directories.
The control was a copy of the working source before this change, including
the concurrent planner work at base `c331530`. Both builds used the same
harness, dependencies, graph, RDF payloads, operations and COUNT query.
Four pairs ran sequentially in alternating order. No remote storage or
existing database was used.

Each run inserted 204,429 triples into one graph in 14 disjoint segments.
The test retained v14 as the starting boundary, then performed four cycles
of a single insert, exact repeat, overlapping insert, cancellation and
deletion of an original member. All runs returned **+8, −4, 204,433** for
v14 → v34. SPARQL COUNT confirmed the live count. Both versions reported
1,596,285 active RDF bytes.

The refresh timer covers `activity_with_cache(10, LastCommit, ...)`,
inventory and JSON serialization. Each run took five pairs of measurements,
clearing the application metadata cache and creating a new activity cache
before the first in each pair. OS caches stayed in place. HTTP transport
and the server's 15-second response cache are excluded. Read and write
counts and byte lengths are database I/O counters. Directory enumeration
costs time but contributes no local payload bytes to those counters.

| Median per operation | Before ms | After ms | Reads before → after | Read B before → after | Written B before → after |
| --- | ---: | ---: | ---: | ---: | ---: |
| Cold application cache (20 each) | 154.102 | 2.057 | 27 → 8 | 1,725,799.5 → 46,970.5 | 0 → 0 |
| Warm application cache (20 each) | 2.677 | 1.479 | 1 → 1 | 96 → 96 | 0 → 0 |
| Small edits (80 each) | 20.997 | 21.021 | 6 → 10 | 14,523.5 → 23,249 | 6,484.5 → 9,014 |
| Seed batches (56 each) | 37.452 | 48.373 | 5 → 5 | 121,866.5 → 183,027.5 | 119,501.5 → 150,806 |

Cold refreshes dropped from 23 RDF reads (1,712,987 B) to zero. Both warm
paths read zero RDF objects. Across all 80 small edits, total writes stayed
at 192 operations. Written bytes grew from 466,233 to 660,051 (+41.6%).
Total reads grew from 1,756 to 1,876 and read bytes from 2,578,156 to
3,156,840. The RDF portion was identical at 1,408 reads and 1,626,288 B,
including existing deletion lookups and staged-object verification.
Median inventory grew from 1,712,537.5 to 2,217,288.5 B (+29.5%).
These are synthetic local results. Repetitive IRIs compress well. The
small latency difference on edits does not establish a general speedup
or a bound on remote write latency.

A separate upgrade rehearsal used 11 overlapping segments containing
2,044,290 physical rows and 204,429 distinct triples. After one additional
insert the old API returned `partial=true` and `quads=null`. Initializing
this disposable database took 2.32 s in one trial. The RDF file names and
digests were unchanged. A mixed window still had partial changes and an
exact 204,430 live count. The next covered comparison returned +1, −0 and
204,431, confirmed by SPARQL COUNT. This reproduces a scan-budget failure
on synthetic data without diagnosing a particular live database.

## Reproduction

Use the same example source on each build. Give each build its own target
directory. The example prints one JSON object per measurement. The saved
files also include a zero-based run number. The two ignored activity tests
exercise the overlapping data and large spilled writes respectively.

```sh
cargo run --release --example activity_cost
cargo test --release --lib tx::
cargo test --release --test activity -- --include-ignored
cargo test --release --test transactions --test get_cost --test http
```
