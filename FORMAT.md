# Binary layout

This is the graph-aware catalog extension `r226dic1-v1`. The dictionary is the
original `R226DIC1`, including all eight flag combinations. Each segment has
one graph and one or more independent sections. Section bytes start with the
SPO leaves. There is no object header at byte zero. Binary page offsets are
zero based within a segment. Sizes exclude alignment gaps. Tables use
inclusive end offsets. All integers in binary records are little-endian.

## Pin and catalog

A trusted local `pin.json` holds `{"bytes":N,"sha256":"…"}` for the exact zlib
bytes of `catalog.z`. Its payload is UTF-8 JSON.

| JSON field | Meaning |
| --- | --- |
| format | `rfc226-graphs-1` for one segment per object, `rfc226-graphs-2` for explicit segment placement |
| layout | `r226dic1-v1`, required to distinguish the new sections from the original two-block S64 fixture |
| codec | `raw`, `packed-v1` or `adaptive-v1` for all three orders |
| alignment | 1 for compact, 8 for aligning each stored page start with 0–7 zero bytes |
| graphs | Array of distinct named graph IRIs, without angle brackets |
| objects | V2 array of physical lengths in bytes, in object ID order. Omitted for an empty snapshot and absent in v1 |
| predicate_index | Optional predicate postings and, in bloom-v1 mode, a filter shared by all sections |
| segments | Array in logical segment order. V1 uses the segment index as the object ID |

Each segment has `graph_id` (null for default or a zero-based graph index),
`bytes` and `sections`. Each section has `start`, `triples`, `indexes` (three
pins in SPO, POS, OSP order) and `root` (dictionary pin). A JSON pin is
`[offset, stored, decoded, lowercase SHA-256 hex]`. The optional `predicates`
and `objects` arrays are complete value sets. The optional `subjects` pair
gives inclusive low and high keys. Keys use serialized RDF spelling. Missing
or empty filters imply no pruning. The writer must be trusted to include
all input data and supply correct summaries. The reader checks the graph
IRI in every dictionary it opens against the selected catalog graph.

### Predicate postings

`predicate_index` has a `mode` and an `entries` array. An entry is
`[serialized_predicate, list]`. Keys are complete angle-bracketed IRIs in
strict UTF-8 byte order. Posting lists are nonempty. Only the default
`bloom-v1` mode allows zero exact entries. The section ordinal is zero based across the entire catalog, traversing segments in order and
then each segment's sections in order. It is independent of the physical
object ID and graph ID. Compaction preserves these ordinals.

| Mode | List of u32 values | Absent key |
| --- | --- | --- |
| `presence` | `[section, section, ...]` | No matches |
| `local` | `[section, local_id, section, local_id, ...]` | No matches |
| `frequent` | Same pairs for keys present in at least four sections | Fall back to ordinary lookup |
| `bloom-v1` | Same exact pairs as frequent | Probe the rare filter for the candidate section |

For example, `["<urn:p>",[0,19,3,6]]` in local mode assigns predicate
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
The table lives inside the checked zlib catalog and needs no extra GET,
per-row bytes or padding.

### Join statistics

The optional JSON object `predicate_index.frequencies` maps serialized
predicate IRIs to arrays of records in strictly increasing section order.
Each record is `[section, triples, subjects, objects, pos_bytes]`. The
section ordinal fits u32. The other four fields are positive u64 counts.
Subjects and objects are distinct local terms for this predicate, each
at most the triple count. POS bytes are the sum of stored leaf payload
lengths covering the predicate. A shared leaf contributes once to each
predicate it contains. Adding these values across keys can double count
bytes. The structure is inside the existing zlib stream and covered by
the catalog pin. Index and dictionary bytes, offsets and padding are unchanged.

The writer collects these hints for sections larger than one leaf
(2,730 rows). Adjacent (subject, predicate) pairs in SPO and (predicate,
object) pairs in POS are counted across leaf boundaries during encoding.
The writer charges a separate 2 MiB budget, 192 bytes per tracked
section and predicate pair plus the serialized key length when saved.
A partial collection is allowed. Missing statistics never exclude a
section. The planner uses the section's total triple count as a conservative
scan estimate for missing keys. If the entire table is missing or empty,
the reader uses the general evaluator. Only the predicate postings and
the Bloom test described here can prove predicate absence in the index.

### Rare predicate Bloom filter

Only `bloom-v1` includes the required `predicate_index.rare` field. This
is a lowercase hex string of packed bytes inside the pinned JSON. The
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
keys. Compaction keeps section ordinals and the bit array unchanged.

The subject cache and graph directory are ephemeral reader structures.
They add no fields or alignment bytes to any catalog or data object.

### Physical placement

In v1, the only segment in an object starts at byte zero. In v2, every
segment also has `"placement":{"object_id":0,"offset":0}` with a zero-based
u32 object ID and a u64 byte offset. All sizes and offsets in the catalog
are JSON integers. File names are numeric object IDs zero-padded to at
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
The only new metadata is in the pinned compressed catalog. Recompaction
can change object IDs and bases without rewriting any pin inside a segment.

The [two-file example](README.md#compact-a-local-snapshot) produces the
following layout in `00000.bin` with the default writer.

| Segment | Graph ID | File bytes (inclusive) | Length | Dictionary root in file |
| ---: | ---: | ---: | ---: | ---: |
| 0 | 0 | 0–611 | 612 | 490–611 |
| 1 | 0 | 612–1236 | 625 | 1116–1236 |

The second root pin still stores offset 504. The reader adds 612 at the
storage boundary. The 1,237 payload bytes exactly match the concatenated
source files. In this example the compressed catalog grew from 459 to
499 bytes. Its size depends on the catalog content and compressor.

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
| 8 | 1 | Flags, mask 1 namespace, 2 front coding, 4 Zstd. Bits 3–5 select frame width. Bits 6–7 are zero |
| 9 | 4 | Term count T |
| 13 | 2 | Graph IRI byte length G |
| 15 | G | Raw UTF-8 graph IRI, empty for default |
| 15+G | 1 | Prefix count P, at most 63 |
| 16+G | variable | P cells, one per namespace in ID order |
| following | variable | ceil(T / 512) pairs of first full term cell and PageRef |

A cell is a u16 byte length followed by exactly that many bytes. The
sparse keys are complete serialized RDF terms, independent of compression.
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

The default Zstd writer uses code 3 (64 terms, flags 31 with all features).
It stores up to eight independent frames per 512-term page. Frame code
`flags >> 3 == 0` preserves the original eight modes and remains the
only encoding without Zstd.
Codes 1, 2, 3 and 4 require Zstd and select F = 16, 32, 64 and 128 terms
respectively. With all three original features enabled the new flag bytes
are 15, 23, 31 and 39. A reader that only understands flags 0–7 rejects
the extension. The enclosing root, graph, sparse keys, local IDs and page
pins are unchanged. The page uses a custom leading offset table with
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
relative to byte 128. The reader verifies the entire page digest, checks
frame boundaries, sizes and expansion bounds before decoding selected
frames, and caches decoded frames separately. The first sparse key is
checked against the first term when frame zero is read. Reverse lookup
binary searches the first keys of frames before searching one frame.
The compressed input is borrowed. The Zstd output requires a buffer.
A direct GET of one isolated frame would require finer integrity pins.

### Dictionary size limits

For the actual page count C, let R = ceil(C / 16). The maximum decoded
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
The source importer caps a serialized term at 65,534 bytes to leave room
for that tag. The prefix counter accepts candidates up to 1,024 bytes and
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
