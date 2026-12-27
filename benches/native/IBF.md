# Plain SPARQL on local RustFS

Interleaved Bloom filters (IBF) can save substantial I/O when a bound subject
or object occurs in very few of the available sections. A predicate index or
a fixed graph can already identify most of the relevant sections. Some plans
use local IDs and skip the filter entirely.

## Adaptive routing

New standalone builds with at least eight nonempty inputs persist a
[paged IBF](PERSISTENT_IBF.md) in `ibf.bin`. Transactional writes use
section-local IBFs. A bound subject or object can prune the very first
scan. The size of the RDF input does not determine whether a persistent
index is usable. `reader.set_adaptive_ibf(false)` disables both persistent
and learned routing. Explicitly attaching an IBF takes precedence.

### Learning on snapshots without a persistent index

On a legacy snapshot the reader can learn an in-memory IBF. The first broad
scan with a bound subject or object records demand. A second eligible scan
can learn from the sections it visits. Both scans must have at least eight
candidate sections covering at least half the catalog after ordinary routing.
These are scans, so one query with several patterns can trigger learning.
Predicate-only patterns and narrow fixed graph selections skip the filter.

The learning scan can prefetch whole sections up to the smaller of 1 MiB
and the configured range limit. This can increase first-pass transfer. A
temporary reader builds from the shared byte slices at the end of the scan
and has no network or disk access. Uncovered sections always pass. Every
positive goes through normal RDF lookup and deletion masks. A failed build
leaves the exact scan available. No filter is written into RDF objects.

Automatic learning covers at most 8,192 sections totaling at most half the
reader cache, capped at 32 MiB. Bit arrays have a separate cap of one eighth
of the cache or 8 MiB, whichever is smaller. These bounds exclude temporary
decode buffers, transposition and slot metadata. Single-range and full-scan
controls and explicit aggregate workspace budgets bypass automatic routing.
The database shares one layout across readers, identified by ordered section
counts, dictionary roots and SPO roots. Readers holding an older snapshot
can keep their own reference. A new process starts without learned filters.
Use `reader.set_adaptive_ibf(false)` to opt out. Explicitly attaching a
verified IBF takes precedence.

### Earlier in-memory default versus disabled on local RustFS

Two paired runs per suite in opposite order, with a fresh reader per arm.
Times are medians in milliseconds for a complete pass, **including learning**
and all attempts. GETs exclude the single catalog read. The small sample
shows the I/O tradeoff better than small differences in elapsed time.
The [raw runs](../../evidence/ibf-sparql/) have the prefix `adaptive-`.

| Workload | Matched answers | First, off → auto | Repeat, off → auto | First GETs | Repeat GETs |
|---|---:|---:|---:|---:|---:|
| DKG, subject | 16/16 | 2,371 → 1,113 | 2,670 → 125 | 5,837 → 537 | 5,837 → 3 |
| DKG, subject and object | 24/24 | 6,344 → 3,365 | 6,237 → 2,570 | 9,610 → 1,290 | 9,610 → 1,221 |
| DKG, name predicate | 2/2 | 82 → 79 | 6.84 → 6.71 | 191 → 191 | 0 → 0 |
| QALD, 53,716 records | 142/150 | 228 → 220 | 50 → 13 | 277 → 235 | 0 → 0 |
| LUBM 10, 16 sections | 14/14 | 956 → 930 | 800 → 826 | 363 → 363 | 0 → 0 |

The two DKG point suites overlap. For subject queries, first-pass transfer
fell from 124.45 to 34.41 MB. Learning decoded an additional 284 MB and
retained 3.53 MB of bit arrays. Median peak reader RSS was 191.6 MiB off
and 195.8 MiB on. The QALD slice needed **more bytes** on the first pass,
18.34 to 26.01 MB, and reader RSS rose from 70.3 to 78.0 MiB. The same
eight unsupported `xsd:date` cases failed in both arms. The predicate and
LUBM controls performed zero automatic builds and probes. The LUBM answers
also matched the SQLite reference. These measurements do not cover the full
DBpedia corpus.

## Prebuilt filter experiment

The earlier runs below explicitly attached filters before timing, including
on narrow scans. Reproduce them without the driver's `--adaptive` option.

The [summary](../../evidence/ibf-sparql/summary.json) contains the per-run
totals, medians, CPU, RSS, setup, transferred and decoded bytes. The
[per-query table](../../evidence/ibf-sparql/by-query.csv) contains medians
for successful matched queries. The compressed JSONL files alongside them
hold the raw observations including errors, query hashes and cleanup checks.

### Prebuilt results

The figures are milliseconds per complete pass over the matched queries.
GETs and RSS refer to the first pass. The DKG groups overlap. The two
DBpedia layouts with 355,458 triples have different successful query sets.

| Workload | Pairs | Successful in both | First, off → on | Repeat, off → on | GETs, off → on | Reader peak MiB, off → on |
|---|---:|---:|---:|---:|---:|---:|
| DKG, subject | 6 | 16/16 | 2,384.74 → 140.98 | 2,355.81 → 106.04 | 5,837 → 73 | 216.6 → 66.1 |
| DKG, subject and object | 6 | 24/24 | 5,789.94 → 2,527.50 | 5,709.98 → 2,004.33 | 9,610 → 1,300 | 704.9 → 662.3 |
| DKG, name predicate | 6 | 2/2 | 81.65 → 75.66 | 7.36 → 6.99 | 191 → 191 | 52.6 → 57.4 |
| QALD, 53,716 records, 151 sections | 6 | 142/150 | 211.53 → 106.33 | 49.57 → 6.03 | 277 → 195 | 70.1 → 39.2 |
| QALD, 355,458 triples, one section | 2 | 142/150 | 24,370.90 → 16,255.72 | 24,106.01 → 15,928.00 | 596 → 596 | 169.2 → 169.2 |
| QALD, 355,458 triples, 151 sections | 1 | 135/150 | 24,623.74 → 807.27 | 24,720.27 → 630.29 | 151 → 151 | 53.8 → 92.3 |
| LUBM 1 | 6 | 14/14 | 58.13 → 58.79 | 42.66 → 42.86 | 38 → 38 | 19.4 → 20.4 |
| LUBM 10 | 6 | 14/14 | 436.50 → 435.17 | 321.44 → 320.29 | 240 → 240 | 57.5 → 61.3 |
| LUBM 10, 16 sections | 6 | 14/14 | 905.37 → 917.51 | 742.56 → 732.15 | 363 → 363 | 98.4 → 91.4 |

### DKG

The subject probes span 544 graphs and return 590 rows. IBF reduced segment
checks from 8,704 to 45, transfer from 124.45 MB to 0.61 MB, and combined
reader plus RustFS CPU from 3,259 ms to 145 ms. The narrower working set
fit in the page cache on repeat. All six pairs improved on both passes.
The mixed suite also improved in every pair. One object lookup alone
returned 1,116,391 of the 1,121,133 rows. That query including result collection took
2,389 ms without the filter and 2,310 ms with it. It dominates the filtered
runtime and explains why a large reduction in I/O does not eliminate the
output memory cost.

The name predicate already has catalog routing. With a fixed graph, the
reader checked one segment without IBF and 273 with IBF before restricting
to that graph. With a variable graph, checks fell from 544 to 273. The two
queries together transferred identical bytes in both arms, and only three
of six pairs improved on the first pass. The time difference is inconclusive.

Building from S3 for the subject run took 1,578 ms and 2,818 data GETs
(21.87 MB), plus a catalog GET. Its local attachment took a median 99 ms
and the bit arrays occupied 3,540,432 bytes. The scan peaked at 131 MiB
of reader RSS. Adding measured setup and catalog opens to each first-pass
time gives median totals of 2,393 ms without IBF and 1,835 ms with IBF.
This is a sum of measurements, excluding process startup and staging. For
just the two name queries the same calculation gives 90 ms versus 1,740 ms.
A short-lived reader should not blindly build filters on every open.

### DBpedia and LUBM

Eight queries used unsupported xsd:date in both modes. The smaller DBpedia
fixture yielded 94 empty SELECT results among 142 successes. Its filter
build took 283 ms, more than the first-pass saving. On the larger single
section fixture only 17 SELECTs were empty. QALD IDs 7 and 4 contributed
about 7.89 s of the 8.12 s saving through fewer unnecessary local lookups.
The two complete pairs ran in opposite orders. This supplementary run was
stopped after those pairs, so its raw header still records six requested
rounds. The cleanup record confirms that its bucket was emptied.

For the same 355,458 triples split into 151 sections, one supplementary
pair illustrates a limit of the matched comparison. Without IBF, IDs 4, 7,
13, 87, 95, 113 and 213 hit the default 512 MiB cumulative decoded byte
budget per query. With IBF all seven succeeded, and every one of the 142
answers matched the single-section control. The baseline returned 135
answers. **The 807 ms figure omits those seven expensive queries.** Over
all 150 attempts the first pass took **47.65 s without IBF and 24.87 s
with it**, including errors. Reader RSS during the entire pass rose from
about 54 to 175 MiB as the extra queries ran to completion. Both arms
fetched the same 151 data ranges. On the common 135 queries, decoded
volume fell from 3,962 MB to 35 MB. This is a CPU and decompression
effect. The initial strict driver rejected differing error status, so
the pair was rerun with separate error accounting and verification of
every successful answer.

Only LUBM Q6 and Q14 probed IBF. Both still needed all the sections.
All layouts preserved the independent LUBM references. There is no
consistent time or GET improvement for these suites.

## Design

- Apple M3, macOS 15.5, arm64, Rust 1.93.0 release, RustFS 1.1.0 on loopback
  HTTPS. This measures the checkout containing the interleaved reader.
  No embeddings, vector search, entity index, lazy expansion, batch expansion
  or question-to-query generation. Only the presence of an attached IBF varies.
- Each suite stages one immutable snapshot in a disposable RustFS instance.
  Workers run serially. The main series has six pairs in alternating order.
  Each new worker opens a reader with the default 64 MiB page cache, then
  runs all queries twice in the same order. RustFS and OS caches persist.
  The first pass starts cold at the reader level. Later queries in that
  pass can reuse earlier pages.
- The timer covers parsing, planning, execution and complete result collection
  by `Reader::query`. Sorted multiset checks and ASK comparison happen outside
  it. RAM is the sampled peak during query execution, including output and
  allocator pages left over from earlier work. Samples are taken at the start,
  end and approximately every 10 ms. The worker samples itself and RustFS.
  CPU includes sampling overhead. These are embedded reader tests, not HTTP
  response streaming or production throughput.
- Report the median of per-pass sums across workers. For RSS take the maximum
  observed during the pass before finding the median. Totals omit queries
  with an error in either arm. Cache hits can still require decompression.
  Segment checks are in-memory routing work. GETs are actual requests for
  data, excluding one catalog GET per open. Setup scans dictionary and SPO
  pages through S3, writes local scratch and runs separately. Each IBF
  worker verifies, transposes and attaches the filters before timing.
- Each series must preserve projected columns, term identities, duplicates
  and row counts. LUBM uses independent SQLite references. Both DKG name
  queries also matched archived Oxigraph and Blazegraph answers, with 101
  and 1,645 rows. Other checks compare both modes and repetitions. They
  do not establish that a DBpedia slice has every QALD reference answer.

## Reproduction

Use the [native driver](README.md#plain-sparql-with-interleaved-bloom-filters).
For example, with the local LUBM fixtures and a new output directory:

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked --bin s3graph
cargo build --release --locked --manifest-path benches/native/Cargo.toml
out=$(mktemp -d "$PWD/work/plain-ibf.XXXXXXXX")
target/release/s3graph build "$out/lubm10" work/lubm/ten/common.nt
target/release/bench-run ibf "$out/lubm10" work/lubm/ten/queries "$out/lubm10.jsonl" \
  --rustfs "$RUSTFS_BIN" --oracle work/lubm/ten/answers.json --rounds 6
```

Inputs are local fixtures and are excluded from the evidence. Hashes in
each run identify the precise statements and catalog. To reproduce the layouts:

- LUBM 1 and 10 use 173,606 and 2,160,529 triples respectively in the default
  graph. The 16-section control splits the second file every 135,034 lines
  and passes the chunks as separate default graph inputs in order.
- DKG has 2,523,009 quads in 544 named graphs. Build one input per
  `urn:sha256:<snapshot key>` in inventory order, then run `s3graph compact`
  with its 8 MiB target. The result has 544 segments in four data objects.
  The names suite uses fixed.rq and variable.rq. For the point probes divide
  the inputs into 16 consecutive groups of 34 files. Take the first IRI
  subject and the first IRI object not previously selected in each group,
  scanning N-Triples in file order. Eight groups supplied a new object.
  Run one unrestricted GRAPH ?g lookup per term in group order, object
  before subject. The separate subjects run replays just those 16 queries
  starting with a fresh reader. Do not add the two suites together.

```sparql
SELECT ?g ?p ?o WHERE { GRAPH ?g { <urn:subject> ?p ?o } }
SELECT ?g ?s ?p WHERE { GRAPH ?g { ?s ?p <urn:object> } }
```

- DBpedia uses the 150 reference SPARQL queries in QALD-9 test order. Write each
  prepared query to a file named by its zero-padded ordinal and ID. 126
  were used as supplied and 24 needed prefix or syntax repairs. Use
  `--record-errors`. The 53,716-record snapshot uses `--union` over the
  151 sections of the prior retrieval experiment. It has 51,551 distinct
  triples. The second fixture uses 355,458 triples from valid.nt in the
  default graph, in one section or split every 2,355 lines. Both are
  slices, not the full DBpedia index. The layout controls use the same
  input bytes in the same order.
