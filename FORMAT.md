# Binary layout

This is the graph-aware catalog extension `r226dic1-v1`. The dictionary is the
original `R226DIC1`, including all eight flag combinations. Each segment has
one graph and one or more independent sections. Section bytes start with the
SPO leaves. There is no object header at byte zero. Binary page offsets are
zero based within a segment. Sizes exclude alignment gaps. Example byte ranges use
inclusive ends. Segment and standalone catalog integers are little-endian.

## Versioned databases

The [transaction protocol](TRANSACTIONS.md#storage-format) uses the same
segment bytes. Its [R226BPT1 packs](TRANSACTIONS.md#persistent-catalog-pack)
hold four persistent B+ trees with ordered keys, page hashes, segment-local
catalogs and deletion masks. Packs have a raw header and independently
compressed pages. A [packed segment leaf](TRANSACTIONS.md#packing-rdf-across-graphs)
adds an explicit eight-byte extent before the part bytes. Multiple graphs
can refer to the same RDF object. Index and dictionary pins remain relative
to each segment. The local pin below applies to standalone snapshots.

## Pin and catalog

A trusted local `pin.json` holds `{"bytes":N,"sha256":"…"}` for the exact
stored bytes of `catalog.z`. The SHA-256 here uses lowercase hex. The
catalog itself is binary. The file name stays the same for raw and
compressed objects. A reader verifies the length and digest before decoding.
Earlier zlib-compressed JSON catalogs remain readable.

### Framing and ownership

The first eight bytes identify a raw catalog (`R226CAT1`), a legacy version
manifest (`R226TXN1`) or a compressed object (`R226ZST1`). The compressed
form adds a u32 exact expanded length at offset 8 followed at offset 12
by one Zstd frame containing the entire raw body, including its magic.
The decoder rejects trailing frames and mismatched sizes. The writer
keeps bodies under 1,024 bytes raw. For larger bodies it uses level 1
Zstd if the framed result saves at least one eighth or the raw body exceeds
16 MiB. The maximum stored size is 16 MiB. Decoded size must be below 64 MiB.

The [Rust reader](src/catalog/mod.rs) uses `Bytes` slices over the received
buffer for raw catalogs. A compressed object needs one output buffer.
Graph IRIs, directories, predicate keys, postings, Bloom bits and statistics
are views into the same raw body. Fixed integers and digest arrays are
read by value. Integer fields use explicit little-endian byte loads at any
offset. The layout contains **zero alignment bytes** between fields, records,
tables or at EOF. A table directory is useful data and counts toward size.

Opening fetches and validates the entire object. Validation uses temporary
storage for graph uniqueness. The graph routing directory, page cache and
RDF values have separate memory costs. Use `reader.catalog.graph_names()`,
`segment_graph(i)`, `sections(i)` and `range(i, offset, len)` to keep the view.
Accessing owned fields through `Deref` (for example `reader.catalog.segments`)
materializes a `Catalog` on demand. `writer::load_catalog`, edits, standalone
compaction and legacy JSON reads also use owned structures.
[Measurements and reproduction](benches/README.md#binary-catalog).

### Record layout

All lengths are in bytes. A `block` is a u32 length and its bytes.
A variable-width table `T(X)` starts with a u32 record count N followed by
N cumulative u32 **exclusive** ends relative to the payload start. The
payload consists of the N records back to back. The first start is zero.
Later starts equal the preceding end. An empty table occupies four bytes.
The reader checks order, bounds and exact consumption of records.

| Raw offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | ASCII `R226CAT1`, using `r226dic1-v1` segment layout |
| 8 | 1 | Placement 0 for `rfc226-graphs-1`, 1 for `rfc226-graphs-2` |
| 9 | 1 | Triple codec 0 raw, 1 packed-v1, 2 adaptive-v1 |
| 10 | 1 | Segment page alignment 1 or 8. Catalog fields always use alignment 1 |
| 11 | 1 | Low 5 bits select predicate mode (0 off, 1 presence, 2 local, 3 frequent, 4 bloom-v1). Bit 5 selects compact frequencies. Bit 6 signals the IBF directory. Bit 7 signals a value statistics block |
| 12 | variable | `T(graph)` of distinct UTF-8 IRIs without angle brackets, in graph ID order |
| next | 4 + 8 × M | u32 physical object count M, then M u64 lengths in object ID order. M is zero in v1 |
| next | variable | `T(segment)` in logical order |
| next | variable | Only for nonzero mode, `T(posting)`, a Bloom block for mode 4 only, then `T(frequency)` |
| next | variable | Only when bit 7 is set, one `block` of 16-byte value hints |
| next | variable | Only when bit 6 is set, one `block` with the [IBF directory](#paged-interleaved-bloom-filters) |

A segment starts with a u32 graph ID (0 for the first named graph,
`0xffffffff` for default) and a u64 segment length. In v2 only, the next
fields are a u32 object ID and a u64 base offset. A nonempty `T(section)`
follows at byte 12 in v1 or byte 24 in v2. The graph ID occurs once per
segment. A reader compares each opened dictionary's graph IRI with it.

| Section offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | Start within the segment |
| 8 | 8 | Triple count |
| 16, 60, 104, 148 | 44 each | SPO, POS, OSP and dictionary root references in that order |
| 192 | 1 | Summary flags, only bits 0–3 allowed |
| 193 | variable | Optional IBF block (bit 3), then summaries in bit order (0–2) |

A root reference is a u64 segment-relative offset, u32 stored length and
32 raw SHA-256 bytes. Roots are uncompressed, so the decoded length is
implicit. Page references **inside segments** still use 48 bytes.
Bit 0 adds two blocks for the inclusive low and high subjects. Bits 1 and 2
add a nonempty table of predicates and objects respectively. All term summary
values use serialized UTF-8 RDF spelling. Present lists cover all values.
Absent summaries permit all candidates. The writer is trusted for
completeness of the input, summaries and predicate associations.

### Paged interleaved Bloom filters

All integers below are unsigned little endian. There are no alignment
bytes. A reader that understands the pre-IBF catalog only will reject the
new flags. A current reader can still query a catalog without these fields.

A standalone snapshot stores the directory in the catalog and the pages in
a single immutable object named `ibf.bin`. That object is outside the numbered
RDF object list. Its identity is bound to the snapshot through the catalog
pin and the SHA-256 of every range. An ordinary query needs no extra directory
GET. Bit 3 of a transactional section's summary flags instead adds a section
directory as the first block in its summary. That directory covers one local
ordinal and travels with the section in its versioned B+ tree leaf.

| Directory offset | Bytes | Field |
|---:|---:|---|
| 0 | 8 | ASCII `S3IBFP01` |
| 8 | 1 | 0 external object, 1 inline bytes, 2 segment prefix, 3 grouped pages in a packed INSERT |
| 9 | 4 | Buckets B per role, a power of two from 1 through 65,536 |
| 13 | 4 | Section count |
| 17 | 32 | SHA-256 of the sequence of section bindings in ordinal order |
| 49 | 80 × B | B subject entries followed by B object entries |
| 49 + 80 × B | variable | Only in mode 1, the concatenated pages |

Each section binding is the dictionary root digest, the SPO root digest
and the physical triple count as a u64. Neither placement nor a delete
mask changes this binding. In modes 0–2 each entry is an exclusive u64 byte end followed
by a 32-byte SHA-256 of the page. The first start is zero. Empty ranges
use the empty digest and need no GET. Positions are relative to the
sidecar, the first inline byte, or the section start respectively.

During a transactional write, pages totaling at most 2,048 bytes stay
inline. The catalog already authenticates those bytes. Mode 2 stores
larger pages before SPO in their own section. Mode 3 groups them as described below.
SPO, POS, OSP and the dictionary retain their existing encodings and
segment-relative addressing. The directory and data become visible together
through the regular commit. Repacking preserves the logical order. Rewriting
a graph regenerates filters for the new sections. Old versions and GC
follow the existing segment references.

**Grouped INSERT pages (mode 3).** Multi-segment graph INSERTs use a
different address in each 40-byte external page entry. Bytes 0–3 are the
u32 page offset from byte zero of the logical RDF blob (after the
`R226INS3` catalog checksum), bytes 4–7 are the u32 page length, and
bytes 8–39 are the page SHA-256. There is no padding. An empty bucket
has length zero and the digest of the empty byte sequence. The directory
still describes one section. Neither the number of bits nor the seven
probe positions change. Readers must support mode 3 before enabling these
writes. Existing modes keep their cumulative byte ends.

The writer buffers external pages through the segment that reaches 1 MiB
of pending filter bytes, or the last segment, whichever comes first.
Within this window it sorts by role, bucket count, bucket and segment
ordinal. The window is stored contiguously before the closing segment's
SPO, even when that segment's own filters are inline. The blob still
consists of complete consecutive segment extents. Its checksum can be
computed while streaming. Keep the entire packed blob and its original
offsets together when promoting or filtering sections.

For a bound term the reader selects the matching bucket independently
in each eligible section. It combines adjacent pages of the same object
within the range budget, in batches of up to 1,024 sections. Each page
has its own digest and borrows the shared response. A bound subject
can exclude a section before an object probe. Grouped offsets must fit
the referenced RDF blob, including in a selective snapshot.

Hash the serialized RDF term bytes with unseeded XXH3-64. The high 64 bits
of the 128-bit product of the hash and B select a page. For the seven
Bloom positions use wrapping u64 math. Let `x = rotl(hash * 0x9e3779b97f4a7c15, 19)`
and `step = rotl(x,32) | 1`. Position i is the high half of
`(x + i * step) * (64 * W)`, with the left operand wrapped before the
wide multiply. Each nonempty section bucket targets 10 bits per distinct
term in that role. Round up to a whole number of u64 words, then round
up to a multiple of max(1, next power of two of the word count divided
by 32). W is the resulting word count.

A page concatenates groups. Each group begins with a u8 lane count L
(1, 2, 4, 8, 16, 32 or 64), a u32 W, L u32 section ordinals and W × L
u64 words. Bit position p of lane j occupies bit p × L + j, least
significant bit first. Equal widths share groups. The last group splits
into powers of two without unused lanes. Missing lanes represent sections
with no term in this bucket. The reader intersects seven masks and still
checks candidate RDF pages and delete masks. Pages enter the normal
byte-bounded reader LRU after verification. A digest or layout mismatch
is an error, never an empty answer.

### Example bytes

The [two-file snapshot](README.md#see-how-an-answer-changes) produces a 493-byte `catalog.z`.
Its first twelve bytes are `52 32 32 36 43 41 54 31 00 02 01 04`.

| Bytes (inclusive) | Length | Contents |
| ---: | ---: | --- |
| 0–11 | 12 | Header, v1, adaptive-v1, compact, bloom-v1 |
| 12–30 | 19 | One graph, end 11, `urn:factory` |
| 31–34 | 4 | Zero explicit physical lengths |
| 35–46 | 12 | Two segments, ends 213 and 426 |
| 47–259 | 213 | Graph 0, 612 data bytes, one 193-byte section and its directory |
| 260–472 | 213 | Graph 0, 625 data bytes, one 193-byte section and its directory |
| 473–476 | 4 | Empty exact posting table |
| 477–488 | 12 | u32 length 8 and eight bytes of Bloom bits |
| 489–492 | 4 | Empty statistics table |

### Predicate postings

Each posting record is a block containing the serialized predicate, then
its flat list of little-endian u32 values to the record end. Keys are
complete angle-bracketed IRIs in strict UTF-8 byte order. Posting lists
are nonempty. Only the default `bloom-v1` mode allows zero exact entries.
The section ordinal is zero based across the entire catalog, traversing
segments in order and then each segment's sections in order. It is independent of the physical
object ID and graph ID. Standalone compaction preserves these ordinals.

| Mode | List of u32 values | Absent key |
| --- | --- | --- |
| `presence` | `[section, section, ...]` | No matches |
| `local` | `[section, local_id, section, local_id, ...]` | No matches |
| `frequent` | Same pairs for keys present in at least four sections | Fall back to ordinary lookup |
| `bloom-v1` | Same exact pairs as frequent | Probe the rare filter for the candidate section |

For example, a block for `<urn:p>` followed by `[0,19,3,6]` in local mode assigns predicate
IDs 19 and 6 in sections 0 and 3 respectively. An indexed key always
covers all its occurrences. Section ordinals must be strictly increasing
within each list. The reader checks ordering, list shape, section bounds
and the local ID against the opened dictionary. It trusts the pinned
writer for correct term-to-ID associations, as for section summaries.
The supplied RDF predicate can thus be used directly in returned quads.
Unbound predicates always follow the ordinary scan.

The writer collects distinct IDs from each sorted POS stream and resolves
them while writing the dictionary. An 8 MiB construction budget charges
16 bytes per posting and 96 bytes plus the serialized key length for each
distinct predicate. This is an accounting heuristic. If exhausted, the
writer drops the **entire** optional index. A missing table always permits
the original lookup path, as does a missing key in frequent mode.
The table lives inside the checked catalog and needs no extra GET,
per-row bytes or padding.

### Join statistics

Each frequency table row starts with a serialized predicate block, then
one or more records in strictly increasing section order. Keys
use the same ordering as the postings. Each record is `[section, triples, subjects, objects, pos_bytes]`. The
section ordinal is a little-endian u32. When bit 5 of byte 11 is set,
the other four fields are positive little-endian u16 counts (12 bytes
per record). Otherwise they are positive little-endian u64 counts (36
bytes per record). There are no alignment gaps. A compact table must be
nonempty. The opt-in `compact-path-stats` writer chooses a single width for the entire table and
falls back to the wide format if any count exceeds 65,535. The reader
borrows the original bytes in either case. Readers predating this flag
reject compact catalogs. Upgrade all readers before writing them.
Subjects and objects are distinct local terms for this predicate, each
at most the triple count. POS bytes are the sum of stored leaf payload
lengths covering the predicate. A shared leaf contributes once to each
predicate it contains. Adding these values across keys can double count
bytes. The catalog pin covers these statistics. Index and dictionary bytes, offsets and padding are unchanged.

The `compact-path-stats` writer also collects hints for single-leaf sections.
The default writer keeps the previous wide format and collects hints only
for sections larger than one leaf (2,730 rows). Adjacent (subject, predicate) pairs in SPO and (predicate,
object) pairs in POS are counted across leaf boundaries during encoding.
The writer charges a separate 2 MiB budget, 192 bytes per tracked
section and predicate pair plus the serialized key length when saved.
A partial collection is allowed. Missing statistics never exclude a
section. The planner uses the section's total triple count as a conservative
scan estimate for missing keys, including empty or absent tables. Only the predicate postings and
the Bloom test described here can prove predicate absence in the index.

### Bound value statistics

Bit 7 of byte 11 requires a nonzero predicate mode. If clear, the
frequency table ends the index as before. If set, the following u32 byte
length must be positive and divisible by 16. Records are packed in strictly
increasing order by (section ordinal, fingerprint). All integers are little
endian. There is no padding, including before the u64.

| Record offset | Bytes | Meaning |
| ---: | ---: | --- |
| 0 | 4 | Dense section ordinal, u32 |
| 4 | 8 | Predicate, position and constant fingerprint, u64 |
| 12 | 4 | Positive local run length, saturating u32 |

Let H(x) be the first eight bytes of SHA-256 over x in digest byte order.
The middle eight bytes are H(H(predicate) || position || H(value)). The
inputs are the exact UTF-8 dictionary spellings including RDF delimiters.
Position is one byte, 1 for a subject and 0 for an object. The stored
fingerprint is interpreted as a little-endian u64 for sorting and lookup.
The reader validates lengths, section bounds, strict order and positive
counts before binary search directly on the shared buffer. The underlying
page and catalog digests still cover all bytes.

The writer keeps the 256 largest complete (subject, predicate) and
(predicate, object) runs together per multi-page section, with a minimum
length of eight. It fingerprints selected terms in the existing dictionary
pass. Each collector emits at most 8,192 hints across its sections. A
transaction snapshot can combine multiple collectors. Short runs, ties at
the cutoff, masks and overlapping segments can make estimates incomplete.
A miss uses the predicate average. A match is capped at the section's
predicate count. A collision can change only the cost estimate. No value
hint controls RDF equality, filtering or deduplication.

### Rare predicate Bloom filter

Only `bloom-v1` includes a block of raw Bloom bytes. The
writer inserts every (section ordinal, predicate) pair omitted from the
exact list. For N such pairs the array length is `max(8, ceil(10*N/8))`
bytes. The reader accepts 8 bytes through 1 MiB. A catalog may have only
rare predicates, or a zero-filled filter if all keys are frequent.

Each insertion computes SHA-256 over the section ordinal as a little-endian
u32 followed immediately by the angle-bracketed predicate in UTF-8. Read
digest bytes 0–7 as little-endian u64 A and 8–15 as little-endian u64 B.
Set B's low bit. For i from 0 through 6 the bit position is
`((A + i * B) mod 2^64) mod (8 * array_length)`. Bit zero is the low bit
of byte zero. Any unset bit proves absence in that section. Seven set
bits require normal lookup. Exact postings take precedence for their
keys. Standalone compaction keeps section ordinals and the bit array unchanged.

The subject cache and graph directory are ephemeral reader structures.
They add no fields or alignment bytes to any catalog or data object.

### Physical placement

In v1, the only segment in an object starts at byte zero. In v2, every
segment also has a zero-based u32 object ID and a u64 byte offset.
File names are numeric object IDs zero-padded to at
least five digits followed by `.bin`. The object table supplies the total
for exact HTTP Content-Range validation.

Segments cover each object in catalog order, beginning at zero with no
overlaps, holes, unused objects or trailing bytes. Objects may contain
different graph IDs, including the default graph. The reader checks
`offset <= object_bytes`, `segment_bytes <= object_bytes - offset` and
the analogous relative bounds within the segment before computing
`physical_start = offset + page_offset`. A page cannot cross a segment
boundary. A grouped range can cross several segments of the same object.
Each referenced page retains its own digest. Gap bytes have no authority
as a page or result.

Compaction preserves segment order and bytes, including internal padding
from an aligned build. It adds **zero bytes** between segments, at the end
of an object or for the placement table inside an object. Alignment 8 is
relative to the segment base. That base may be unaligned in the enclosing
object. The reader uses byte slices and little-endian field loads throughout.
The only new metadata is in the pinned catalog. Recompaction
can change object IDs and bases without rewriting any pin inside a segment.

The [two-file example](README.md#compact-a-local-snapshot) produces the
following layout in `00000.bin` with the default writer.

| Segment | Graph ID | File bytes (inclusive) | Length | Dictionary root in file |
| ---: | ---: | ---: | ---: | ---: |
| 0 | 0 | 0–611 | 612 | 490–611 |
| 1 | 0 | 612–1236 | 625 | 1116–1236 |

The second root pin still stores offset 504. The reader adds 612 at the
storage boundary. The 1,237 payload bytes exactly match the concatenated
source files. The raw catalog grows from 493 to 525 bytes. One physical
length adds 8 bytes and two placements add 24 bytes.

One graph can span many objects. Terms are sorted within each section and
assigned zero-based IDs. Equal integers from two sections have no identity
relationship. The query adapter resolves each ID to an oxrdf term before
spareval compares it. Default and named graph patterns remain separate.
An explicit union default collapses duplicate triples across all graphs.
An empty graph can be represented by a graph entry without segments.

## Section order

For each of SPO, POS and OSP in order, write all leaves, then the leaf
directories, then a root directory. Finally write all term pages and the
dictionary root. A section starts at zero or immediately after the previous
dictionary root. In aligned mode the next page can start after a gap. Every
root and directory is uncompressed. A reference points to the stored bytes
of one child page. The digest covers those bytes, before decompression.

| Offset in PageRef | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | Offset |
| 8 | 4 | Stored length |
| 12 | 4 | Exact decoded length |
| 16 | 32 | SHA-256 binary digest |

Index root and directory entries are exactly 60 bytes each. A 12-byte first
key (three u32s in that index order) precedes a 48-byte PageRef. Root
entries point to directories. Directories contain at most 128 leaf entries.
The next first key bounds a page from above, exclusively. Binary search
starts at the predecessor of the lower bound and includes every subsequent
first key through the requested upper bound. A leaf holds 1–2,730 unique
sorted rows. Decoded length is 12 times the actual row count. No final slot
is reserved for missing rows. A page stores no fourth graph column.

## Triple pages

If stored length equals decoded length the payload is a sequence of
three-u32 records, including the fallback when packing would fail to shrink
a page. The raw codec accepts only this case. For the two other codecs, a
strictly smaller stored length identifies this 20-byte header.

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 2 | Row count N |
| 2 | 3 | One mode byte per column |
| 5 | 3 | One width in bits per column, 0–32 |
| 8 | 12 | Three u32 bases |

Column streams follow in index order. Low bits come first. Each column
starts on a byte boundary. Unused high bits in its last byte are zero.
For a fixed width w and k entries the length is ceil(k × w / 8).

| Mode | Base | Entries |
| --- | --- | --- |
| 0, frame of reference | minimum | N unsigned differences from minimum |
| 1, monotone delta | first | N−1 nonnegative steps |
| 2, bitmap | minimum | remaining bytes, bit i denotes base+i |
| 3, ZigZag delta | first | N−1 steps, d maps to 2d if d ≥ 0 or −2d−1 otherwise |

A constant column needs zero bits. Bitmap is valid only for the strictly
increasing final column after two constant columns. Its width is zero and
its population must equal N. The first bit is set and the last byte is
nonzero. `packed-v1` uses mode 0 only. `adaptive-v1` chooses a delta stream
if strictly smaller, then a bitmap when eligible and no larger. Deltas
wider than 32 bits lose to the frame. Predicate IDs have no special limit.
The writer verifies every compressed leaf by decoding and comparing all
original row bytes before storing it.

## Dictionary root

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | ASCII `R226DIC1` |
| 8 | 1 | Flags, mask 1 namespace, 2 front coding, 4 Zstd. Bits 3–5 select frame width. Bit 6 selects wide cells and sparse separators. Bit 7 signals a sparse frame directory |
| 9 | 4 | Term count T |
| 13 | 2 | Graph IRI byte length G |
| 15 | G | Raw UTF-8 graph IRI, empty for default |
| 15+G | 1 | Prefix count P, at most 63 |
| 16+G | variable | P cells, one per namespace in ID order |
| following | variable | ceil(T / 512) pairs of sparse key cell and PageRef |
| following | variable | With bit 7, one or more frame directory records up to the end of the root |

In a standard section a cell is a u16 byte length followed by exactly that
many bytes. Its sparse keys are complete serialized RDF terms.
ID lookup uses page id/512 and within-page position id%512. Reverse lookup
binary-searches sparse keys, then the selected page. The prefix table
arrives with the root. It never needs a separate read.

A page contains up to 512 sorted terms. With flag 4 and frame code zero its stored representation
is one Zstd level-3 frame, with exact content size checked on read.
The decoded page begins with
ceil(count / 16) u32 offsets relative to the end of that array. Each offset
points to an independent group of up to 16 terms. Its first word is a cell.
With flag 2 the next words are a u8 common byte count (capped at 255),
then a suffix cell. Reconstruct from the previous word in the same group.
Without flag 2 each word is a cell. No byte boundary needs to be a UTF-8
character boundary until reconstruction finishes.

### Independent dictionary frames

The default Zstd writer uses code 3 (64 terms, base flags 31).
It stores up to eight independent frames per 512-term page. Frame code
`(flags & 0x38) >> 3 == 0` preserves the original eight modes and remains the
only encoding without Zstd.
Codes 1, 2, 3 and 4 require Zstd and select F = 16, 32, 64 and 128 terms
respectively. With all three original features enabled the new flag bytes
are 15, 23, 31 and 39. A reader that only understands flags 0–7 rejects
the extension. The original graph, sparse keys, local IDs and page pins keep their
positions ahead of the optional directory. The page uses a custom leading offset table with
ordinary independent Zstd frames. It does not use the standard seekable
Zstd footer.

For a page of C terms and K = ceil(C / F) frames, bytes `0..4*K` hold K
little-endian u32 offsets measured from byte `4*K`. The first is zero,
offsets strictly increase and the final end is the pin's stored length.
There is no end sentinel, alignment or unused slot. At frame j, decompress
one Zstd frame for `min(F, C - j*F)` terms. Its first restart starts at
decoded body offset zero, now implicit. All subsequent restart offsets
are u32 values at the beginning of the decoded frame, relative to the
body after those values. Cells and front coding use the original rules.
One u32 moves from inside each frame to the outer table. The total number
of offset slots stays `ceil(C/16)`. The pin's decoded length includes the
outer table and the sum of the frame content sizes.

For example, ID 381 at F = 16 selects page 0, frame 23 and term 13. On a
full page, offset words at bytes 92 and 96 locate the compressed slice
relative to byte 128. For pages without individual frame pins the reader
verifies the entire page digest and checks all frame boundaries and
expansion bounds. Reverse lookup compares the first terms of frames
before searching one frame. Both paths cache decoded frames separately.
The compressed input is borrowed. The Zstd output requires a buffer.

### Authenticated frame ranges

A root with bit 7 (`0x80`) carries a sparse trailer. This bit requires
Zstd and a nonzero frame code. The default frame width produces flags 159
with this trailer or 223 with both the trailer and wide cells. Older
readers reject the new flag. New readers still read all previous layouts.
Only newly encoded dictionaries acquire frame pins.

The writer considers compressed pages larger than 65,536 bytes with at
least two frames. The entire root, including the trailer, still has to
fit 4 MiB. If the combined root would overflow, the encoder drops the
optional directory and retains the original page pins. A separator that
does not fit a u16 length disqualifies only its page. Pages without
directory entries always use the authenticated whole-page path.

The root digest authenticates the trailer. Each record starts with a u32
zero-based page number in strictly increasing order. The page's actual
term count determines K. Exactly K entries follow, in frame order.
All integers are little-endian. There is no record count, padding, or
fixed-width slot for variable-length keys.

| Bytes per frame | Field |
| ---: | --- |
| 4 | Stored Zstd length |
| 4 | Decoded Zstd content length, excluding the implicit first restart |
| 32 | SHA-256 of exactly these compressed frame bytes |
| 0 for frame zero, otherwise 2 + L | u16 length L and L separator bytes |

For each frame after the first, use the shortest byte prefix of its first
term strictly greater than the preceding frame's last term. Frame zero
inherits the page key. Compare as raw bytes, then confirm the complete
RDF term in the selected frame. The directory adds
`4 + 40*K + sum(2 + L)` bytes per indexed page with K-1 separators.

Frame j starts at the page offset plus `4*K` plus the preceding stored
lengths. Stored lengths must exactly cover the payload after the page
table. Decoded lengths plus `4*K` must equal the original decoded page
length. Check each range, per-frame expansion bound and separator order
when parsing the root. On an isolated read, verify the frame digest,
Zstd extent and declared length before decompression. This proves the
bytes consumed by that lookup. A corrupt unused frame is detected when
read or during a full dictionary scan. Full scans still authenticate the
entire page, including the original offset table.

For a section with more than 1 MiB between the last index and dictionary
root, a cold root read can include the preceding bytes. This also applies
to older sections because flags become available only after reading the
root. The extra range is bounded by 4 KiB, the configured gap, one eighth
of the root size and the remaining range allowance. A zero gap turns this
off. The extra bytes are untrusted until a complete frame fits and its
digest matches. Both slices share one charged buffer. A dense index leaf
that needs every frame of a page can prefetch the complete page instead.

### Wide dictionary sections

The offline writer sets bit 6 (`0x40`) when a serialized term occupies at
least 65,535 bytes. Without a frame directory the default flag byte then becomes 95. In word, suffix
and sparse key cells only, lengths below 65,535 retain their original u16.
For larger lengths write `ff ff`, a little-endian u32 length and exactly
that many bytes. No alignment bytes are inserted. An extended length below
65,535 is invalid. Graph names and namespace cells retain the original u16.
Sections with bit 6 clear still interpret `ff ff` as a regular u16 length.

To avoid duplicating large literals in the root, a wide sparse key is the
shortest byte prefix of the page's first term strictly greater than the
previous page's last term. For the first page use its first byte. The
separator can end inside a UTF-8 character. The reader compares raw bytes,
checks the prefix against frame zero and verifies equality using the full
term inside the selected page. A separator is never returned as RDF.

### Dictionary size limits

For the actual page count C, let R = ceil(C / 16). In standard sections the maximum decoded
length is `4*R + C*(2 + 65535) + (front ? C-R : 0)` bytes. A prefix tag
is part of its cell. The maximum for 512 terms with front coding is
33,555,552 bytes. The reader checks this bound using the actual term
count, including the short final page, before allocating the decoded
buffer. A compressed payload must fit Zstd's compression bound for its
declared decoded size. An uncompressed payload must match that size.
Directory and sparse root metadata retain a separate 4 MiB budget each.
Frame width does not change the 512-term ID mapping.

With flag 1, each reconstructed word begins with prefix ID 0 for a complete
term or 1..P for a namespace followed by its suffix. Namespace matching uses
the last slash, hash or colon of an IRI including its initial angle bracket.
Wide sections allow a single cell to use more of the page. The same
33,555,552-byte ceiling applies to every decoded wide page, including its
restart table and the final partial page. The offline extension does not
change the transaction staging format or its term limit.
The prefix counter accepts candidates up to 1,024 bytes and
retains at most 4,096 after each update. A miss always has the full-term
escape. Blank nodes are consistently relabeled per imported document.
Shared blank identity across different input documents is outside this API.

## Measured example

[Original pins decoded by Rust](evidence/original.json) and
[new Rust object](evidence/layout.json) both describe Schema.org, 17,515
triples and 9,519 terms. The measured file uses compact adaptive-v1 and the original `--frame-terms 512` setting.

| Component | First byte | Last byte | Bytes |
| --- | ---: | ---: | ---: |
| SPO leaves | 0 | 63,140 | 63,141 |
| SPO directory | 63,141 | 63,560 | 420 |
| SPO root | 63,561 | 63,620 | 60 |
| POS leaves | 63,621 | 127,394 | 63,774 |
| POS directory | 127,395 | 127,814 | 420 |
| POS root | 127,815 | 127,874 | 60 |
| OSP leaves | 127,875 | 180,191 | 52,317 |
| OSP directory | 180,192 | 180,611 | 420 |
| OSP root | 180,612 | 180,671 | 60 |
| 19 term frames | 180,672 | 372,816 | 192,145 |
| Dictionary header including graph and prefix count | 372,817 | 372,849 | 33 |
| 38 namespace cells | 372,850 | 374,534 | 1,685 |
| Sparse dictionary entries | 374,535 | 376,667 | 2,133 |
| **Whole file** | **0** | **376,667** | **376,668** |

The uncompressed-index control is byte-identical to the 827,976-byte
reference, SHA-256 `4885a36481d8108f43e43c9bc747752dc94b73d8beae009577e1c6a96a22fdad`.
The first adaptive leaf decodes from 11,620 bytes into 32,760 bytes.
