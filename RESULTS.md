# Rust range query measurements

December 23, 2026, macOS arm64, Rust 1.93, optimized builds. The retained
configuration is **compact pages, adaptive index widths, R226DIC1 flags 7
and borrowed page views**. It reduced the three real objects by 53.41%
against raw u32 indexes with the same compressed dictionary. Eight-byte
alignment added 115,715 bytes and required five additional GETs on this
query. No consistent cold latency benefit justified enforcing alignment.

[Machine-readable summary](evidence/summary.json) · [Exact byte layout](FORMAT.md) · [Reproduction](benches/README.md)

The later [predicate index experiment](PREDICATES.md) is a separate
matrix on the testnet corpus. Its variable-graph replay still performs
storage reads. The zero-read replay statement below applies to the
original matrices only.

## What passed

The recorded matrices contain 244 independent cold/warm pairs, 488 executions.
240 used HTTPS MinIO on loopback. 248 used local files. Every replay
needed zero storage reads. Every result retained the expected multiplicity.
Catalog transfer, verification and parsing, query parsing, range reads,
decoding and collecting results are timed. Client initialization, staging,
process startup and independent answer checks are outside the timer.
Cold means empty client caches. Filesystem, TLS infrastructure and server
caches can be warm. No outlier was removed from the paired trials.

The [first matrix](evidence/trials.jsonl) overlapped compilation and local
verification and has large latency swings. The tables below use the
separate [named graph](evidence/named.jsonl), [layout](evidence/layouts.jsonl)
and [codec](evidence/codecs.jsonl) runs. Changing order across rounds
reduces order bias. These data cannot establish a reliable tail latency or
a general ranking across hosts.

The largest process high-water mark was **240,812,032 bytes (229.66 MiB)**
in a full MinIO scan. Each pair ran in a fresh process with a thread
checking getrusage roughly every 2 ms and rejecting peaks above 256 MiB.
The final peak is checked again. This measures the Rust process, including
the evaluator, catalog, caches and TLS client. It excludes MinIO, external
OS caches, Cargo, staging and the build. The watchdog cannot reserve memory
or impose a kernel cap. There was no Python worker. All 11,018 uploaded
objects across six unique prefixes were deleted and each final listing was
empty. The unversioned local service configuration was unchanged.

## Real RDF documents

[Source preparation](evidence/prepare.jsonl) verified the input digests.
Each sorted dictionary matched the original PoC SHA-256. The DBpedia
parser rejected precisely lines 9,654,322 and 15,803,534. The sort removed
one duplicate. GO contained 185,247 document-local blank nodes. DBpedia
used 104 sorted term runs and the preparation process peaked at 109.5 MiB.

| Graph | Distinct triples | Terms | Longer than 64 B | Longest bytes | Query rows |
| --- | ---: | ---: | ---: | ---: | ---: |
| DBpedia | 18,746,171 | 5,901,217 | 581,838 | 1,006 | 87 |
| GO | 1,445,043 | 605,611 | 84,338 | 1,945 | 56 |
| Schema.org | 17,515 | 9,519 | 1,883 | 4,287 | 19 |

The [nine-subject GRAPH query](benches/fixtures/query.rq) returned 162
rows with the same sorted answer digest as the reference,
`ab756eb4617d95d4ae41163e25eb972f5e8780f143a20feb496ce5178ebd299a`.
[Complete readback](evidence/verified.jsonl) compared every decoded
dictionary and every index order to the sorted inputs in all four physical
layouts. The same check passed for all eight original Schema.org
[legacy variants](evidence/legacy.jsonl). Schema.org with ordinary indexes
reproduced the 827,976-byte input byte for byte. Its new adaptive object
occupies 376,668 bytes.

All real variants below have 48,344,460 bytes of compressed dictionary
pages, 1,258,901 bytes of dictionary roots and 1,343,520 bytes of index
directories and roots. Object sizes exclude the zlib catalog and the trusted
local pin. The adaptive catalog is 820 bytes. Each latency pair is the
median of three trials, cold then warm in milliseconds.

| Index codec | Index leaf bytes | Object bytes | Cold bytes | GETs | Local ms | MinIO ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [Raw u32](evidence/build-raw.json) | 727,514,244 | 778,461,125 | 2,095,575 | 134 | 10.51 / 0.93 | 100.55 / 1.07 |
| [Frame](evidence/build-packed.json) | 351,988,607 | 402,935,488 | 1,979,016 | 134 | 10.86 / 0.94 | 91.71 / 1.07 |
| [Adaptive](evidence/build-real.json) | 311,772,641 | 362,719,522 | 1,961,612 | 134 | 10.48 / 0.92 | 86.84 / 1.05 |

All 22,212 adaptive leaves shrank. The column choices were 43,999 frames,
21,878 monotone deltas, 168 bitmaps and 591 ZigZag deltas. The raw fallback
is exercised on small test data. The real query primarily looks up dictionary
entries. All three codecs transfer far less than a full object. The compact
single-page control used 139 reads for the same bytes instead of 134 grouped
reads. The old PoC omitted catalog transfer from its real-file counters.

## Padding and buffer ownership

The compact writer emits no alignment bytes between fields, restart
blocks or pages. It leaves **155,840 unused bits**, equivalent to 19,480
bytes, inside final column bytes. There are 12,573 unused row positions
across final leaves and 389 unused dictionary positions. Neither occupies
a slot. A fixed 12-byte decoded row allocation would have wasted another
150,876 bytes. Rounding every page independently to 4 KiB would add
90,248,926 bytes. With 64-byte slots, 114,546,191 bytes would be empty
for short real terms and 668,059 terms would overflow. These are
counterfactual counts. The [aligned control](evidence/build-aligned.json)
actually wrote 362,835,237 bytes across the three objects.

The [original S64 example](evidence/s64.jsonl) had 236 zero bytes in
property slots and 12,639 in class slots. Its two sections shrank from
110,700 to 8,920 bytes in total, including index and metadata changes.
The Rust comparison checked all 805 terms and all three permutations in
both sections. It also checked graph routing, summaries and counts for
each of the 11,000 original catalog entries.

[Small dictionaries](evidence/small.jsonl) use 16 evenly spaced windows per
corpus at three lengths and eight encodings, 1,152 samples in all. The table
gives medians in bytes for flags 7. Root padding is the actual difference
when aligning the standalone dictionary root after its compressed page.
The last two columns model an alternative with aligned u16 lengths and
four-byte restart boundaries before compression. Those bytes are absent
from the format. Medians are computed independently.

| Graph | Terms | Compact bytes | Root padding to 8 | Field padding to 2 | Restart padding to 4 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Schema.org | 16 | 346 | 3 | 8 | 0 |
| Schema.org | 64 | 1,068.5 | 3 | 30 | 4.5 |
| Schema.org | 512 | 6,363.5 | 2.5 | 240 | 45 |
| GO | 16 | 209 | 4.5 | 8 | 0 |
| GO | 64 | 293 | 4.5 | 33 | 5 |
| GO | 512 | 730.5 | 2.5 | 247 | 43.5 |
| DBpedia | 16 | 373.5 | 4.5 | 9 | 0 |
| DBpedia | 64 | 881.5 | 4 | 35 | 5.5 |
| DBpedia | 512 | 3,909.5 | 2 | 289 | 47 |

Flags 6 (front coding and Zstd) gave 364 bytes for 16 DBpedia terms and
3,917 bytes for 512. Prefixes can cost space on small segments. The
[map comparison](evidence/prefixes.jsonl) ran five times per structure.
Both generated identical ordered tables on each corpus. For DBpedia the
median for reading the term stream and selecting prefixes was 655.23 ms
with HashMap and 774.28 ms with BTreeMap. Peak process RSS was 5.02 and
4.95 MiB respectively. The reader uses an array of prefixes. Each cold
real query parsed three dictionary roots and performed 578 nonzero prefix
expansions, including searches and page first-key checks.

Eight pairs per backend and layout with balanced order gave the following
medians. RSS columns are the largest observed per-process peaks.

| Layout and buffer policy | GETs | Local ms | MinIO ms | Local MiB | MinIO MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Compact borrowed | 134 | 10.900 / 0.960 | 95.793 / 1.038 | 14.33 | 19.94 |
| Compact copy | 134 | 10.896 / 1.077 | 93.028 / 1.172 | 15.09 | 20.27 |
| Aligned borrowed | 139 | 10.986 / 0.972 | 92.523 / 1.051 | 14.23 | 19.80 |
| Aligned copy | 139 | 10.968 / 1.075 | 99.782 / 1.150 | 15.28 | 21.47 |

The control copies stored subranges and decoded cache hits. The compact
borrowed path avoids 3,394,791 explicit bytes copied cold and 2,898,431
warm. It had a smaller warm median. Cold differences were mixed. A
separate [Criterion run](evidence/criterion.txt) estimated 877 µs borrowed
and 969 µs copied for the warm real query. The [leaf microbenchmark](evidence/criterion-codec.txt)
uses generated rows and measures only the codec.

A local read fills one owned range buffer. HTTPS/TLS also materializes
response bytes. Subsequent Bytes slices share the allocation. The reader
uses safe little-endian loads from unaligned byte slices. Zstd and packed
leaves need one output buffer on a cache miss. Plain dictionary cells can
borrow a slice. Front reconstruction, namespace concatenation, parsing RDF
terms, the query engine and output materialization may allocate. The copy
counter measures the explicit control, not all system copies. No mmap or
end-to-end zero-copy claim is made.

## Named graphs

Both splits contain 15,811,072 triples across ten graphs. The
[1,000-object split](evidence/build-1000.json) stores 41,117,575 object
bytes and a 346,610-byte catalog. The [10,000-object split](evidence/build-10000.json)
stores 90,869,433 object bytes and a 2,999,305-byte catalog. Each object
has separate property and class sections. Every matched property needs
a domain and range from different objects. Matching uses complete terms.
The benchmark compares the full result multiset to a numeric formula.

Three pairs per plan, backend and view. The routed build uses lateral
joins and summary pruning, the full control uses hash joins and reads
eligible property sections. Plan and pruning effects are combined. The
GET column includes one catalog request. Warm replays used zero GETs.

| Objects | Plan | View | Rows | GETs | Cold bytes | Local ms | MinIO ms | MinIO peak MiB |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | Routed | Fixed 03 | 102 | 101 | 472,314 | 8.18 / 1.42 | 46.46 / 1.51 | 18.94 |
| 1,000 | Routed | Variable | 1,000 | 979 | 1,575,112 | 33.32 / 14.20 | 192.02 / 14.73 | 31.72 |
| 1,000 | Routed | Union | 1,000 | 979 | 1,575,112 | 47.30 / 20.19 | 223.22 / 21.15 | 31.58 |
| 1,000 | Full | Fixed 03 | 102 | 101 | 472,314 | 16.48 / 9.11 | 59.26 / 9.51 | 28.81 |
| 1,000 | Full | Variable | 1,000 | 1,001 | 1,599,784 | 132.74 / 115.36 | 319.23 / 117.63 | 117.12 |
| 1,000 | Full | Union | 1,000 | 1,001 | 1,599,784 | 125.32 / 97.77 | 278.49 / 106.78 | 113.69 |
| 10,000 | Routed | Fixed 03 | 102 | 205 | 3,163,551 | 49.51 / 3.28 | 124.09 / 3.30 | 68.23 |
| 10,000 | Routed | Variable | 1,000 | 2,001 | 4,609,647 | 104.59 / 33.13 | 616.08 / 35.25 | 84.98 |
| 10,000 | Routed | Union | 1,000 | 2,001 | 4,609,647 | 185.13 / 108.17 | 611.28 / 118.55 | 83.64 |
| 10,000 | Full | Fixed 03 | 102 | 1,001 | 3,789,481 | 79.52 / 13.00 | 214.08 / 12.98 | 82.64 |
| 10,000 | Full | Variable | 1,000 | 10,001 | 10,901,392 | 376.25 / 158.37 | 1,268.47 / 164.73 | 229.66 |
| 10,000 | Full | Union | 1,000 | 10,001 | 10,901,392 | 404.30 / 144.47 | 966.67 / 146.15 | 223.20 |

The ordinary default returned zero rows and read only the catalog. The
small and dense controls returned 2 and 1,000 rows. The published W3C
subset passed 34 executions with each build, [lateral](evidence/w3c-lateral.txt)
and [hash](evidence/w3c-hash.txt). This covers selected cases only.

A separate [local reproduction](evidence/local-rebuild.jsonl) reran the
[sort](evidence/rebuild-prepare.jsonl) and built all six datasets from source.
Every file compared equal to the measured dataset, including all objects,
[catalogs and pins](evidence/rebuild.sha256). These nine additional local
pairs are outside the 488 executions above. After the measured runs the
reader gained earlier bounds checks on cache hits and grouped ranges. The
local reproduction used these checks. Remote timings are from the measured
revision before this final defensive change.
