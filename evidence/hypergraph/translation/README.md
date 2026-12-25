# Joining across section dictionaries

> Historical reproduction commands below use the [archived benchmark checkout](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028). For new runs use the [Rust runner](../../../benches/native/README.md).

With eight dictionaries on LUBM(10), Q9 took **602 → 272 ms** on loopback
MinIO and **526 → 227 ms** on RustFS when both builds ran the same plan.
Both issued 99 query GETs. The larger change below comes from admitting a
different plan. These measurements compare two s3graph builds. Both request
`--planner hypergraph`. Adaptive remains the default.

## What changed

The [previous executor](../bindings/README.md) could already join RDF terms
across dictionaries. It used compact bindings only for one section. The new
[adapter](../../../src/query/ids.rs) keeps the single-section path and
[translates](../../../src/query/ids/translated.rs) other eligible joins on demand.

- The local number 17 in one section can describe a different RDF term in
  another. On a translation miss we hash the expanded dictionary entry with
  XXH3-64. A hash hit requires an exact comparison of the complete RDF bytes,
  including lexical form, language, datatype and scoped blank node identity.
  Constants are interned in the same table. Equal terms receive the same
  nonzero u32 within this query. Different queries build independent tables.
- A binding slot including the unbound state is 4 B. The lookup table holds
  4 B IDs and a vector stores a 16 B entry per distinct term, comprising its
  8 B hash and an 8 B location. The forward LRU stores blocks of 128 IDs
  with an 8 MiB payload target. Up to 16,384 reverse lookups cache hits and
  misses for lateral probes. These are logical targets excluding allocator
  and table overhead. Short spellings share a 4 MiB byte pool. Constants
  can extend it. Longer entries (over 1,024 B) and overflow entries point
  back to a section and local number. Comparison or projection can reread
  a frame. Compressed frames need decoding and some spellings are copied.
  The term table and hash join still scale with distinct terms and build rows.
  There is no hard process memory cap. The file layout is unchanged.
- The scan fixes both graph and predicate. After applying deletion masks
  it [deduplicates](../../../src/query/ids/translated/seen.rs) the exact
  pair of subject and object IDs as one u64 across candidate sections.
  On growth beyond the 8 MiB per-scan target it moves to a temporary redb
  table. The set tracks input triples. Repeated projected rows are preserved.
  The ordinary reader and adaptive control retain the 250,000 match guard.
- This applies to [eligible connected SELECT patterns](../../../HYPERGRAPH.md)
  in the default graph or a fixed named graph. Variable graphs, multiple graph
  scopes, union default, OPTIONAL, aggregates and CONSTRUCT still use the
  existing paths.

## Eight sections, 2,160,529 triples

Each cell lists the previous and current median. Time is in milliseconds,
RSS in MiB. GETs exclude one catalog request at open on S3. The disk rows
use local reads. All repeat passes made zero additional reads.

### Predicates kept together, same plan

Each predicate occurs in one section. Joins must still resolve identifiers
from other dictionaries. Every plan ID, scan count and byte count matched
between builds. This comparison measures translation and compact execution
together. It cannot isolate the cost of the hash function alone.

| Store | Query | First ms | Repeat ms | Peak RSS | GETs |
| --- | --- | ---: | ---: | ---: | ---: |
| [MinIO](minio/10-pred/) | Q9 | 601.9 → 272.3 | 510.0 → 159.7 | 83.1 → 59.7 | 99 → 99 |
| [MinIO](minio/10-pred/) | Q2 | 299.1 → 159.7 | 192.7 → 68.2 | 43.3 → 39.1 | 104 → 104 |
| [MinIO](minio/10-pred/) | Q8 | 496.7 → 404.7 | 171.7 → 86.9 | 34.1 → 41.5 | 487 → 487 |
| [RustFS](rustfs/10-pred/) | Q9 | 525.5 → 227.0 | 459.0 → 155.4 | 83.0 → 58.9 | 99 → 99 |
| [RustFS](rustfs/10-pred/) | Q2 | 238.2 → 119.2 | 176.6 → 59.7 | 42.0 → 39.3 | 104 → 104 |
| [RustFS](rustfs/10-pred/) | Q8 | 339.0 → 256.8 | 159.7 → 82.5 | 33.8 → 40.5 | 487 → 487 |
| [Disk](disk/10-pred/) | Q9 | 422.7 → 191.0 | 399.7 → 141.1 | 63.5 → 56.6 | – |
| [Disk](disk/10-pred/) | Q2 | 174.3 → 70.0 | 154.6 → 53.9 | 38.8 → 39.1 | – |
| [Disk](disk/10-pred/) | Q8 | 180.2 → 101.5 | 162.8 → 81.9 | 27.9 → 36.3 | – |

On Q9 the eight sections contain 915,247 local entries. The new MinIO
reader performed 279,833 per-term hashes including constants, reused
515,909 local translations and checked 152,945 candidate equalities,
yielding 126,888 distinct IDs. Both builds read 2,689,819 bytes and
decoded 4,239,169 dictionary bytes on the first pass. Q8 used more memory
on all three backends. On MinIO its median peak grew by 7.4 MiB. Q8 interned
108,316 distinct terms with zero forward-cache hits. The table still
costs memory when a scan seldom revisits the same local identifier.

### Round-robin rows, different plan

The old planner delegated all three queries because the upper bound for
one predicate across sections exceeded 250,000. The new pair set can
spill, so the planner can choose a hash plan. On both S3 stores Q9 dropped
from 158,909 internal calls to six scans. First-pass S3 transfer fell from
16,292,017 to 7,220,296 bytes. The local plan used 7,623 calls and read
16,880,154 bytes, slightly more than before. All runs returned 2,540 Q9
solutions. The S3 rows have three pairs each. The disk rows are single
observations.

| Store | Query | First ms | Repeat ms | Peak RSS | GETs |
| --- | --- | ---: | ---: | ---: | ---: |
| [MinIO](minio/10-8/) | Q9 | 11,026.9 → 566.8 | 10,611.3 → 281.9 | 223.8 → 92.5 | 870 → 125 |
| [MinIO](minio/10-8/) | Q2 | 2,438.5 → 643.6 | 1,132.9 → 90.8 | 220.5 → 72.7 | 2,250 → 882 |
| [MinIO](minio/10-8/) | Q8 | 1,592.9 → 559.3 | 842.3 → 161.7 | 151.1 → 73.1 | 946 → 619 |
| [RustFS](rustfs/10-8/) | Q9 | 10,152.6 → 502.0 | 9,718.5 → 327.2 | 228.4 → 85.7 | 870 → 125 |
| [RustFS](rustfs/10-8/) | Q2 | 2,012.4 → 467.7 | 1,150.0 → 97.4 | 221.4 → 70.5 | 2,250 → 882 |
| [RustFS](rustfs/10-8/) | Q8 | 1,240.8 → 474.6 | 794.7 → 170.3 | 150.0 → 76.6 | 946 → 619 |
| [Disk](disk/10-8/) | Q9 | 9,455.1 → 805.8 | 9,726.6 → 714.8 | 230.0 → 105.5 | – |
| [Disk](disk/10-8/) | Q2 | 1,278.4 → 184.8 | 1,145.4 → 90.0 | 205.3 → 74.9 | – |
| [Disk](disk/10-8/) | Q8 | 900.3 → 264.0 | 802.4 → 193.8 | 143.2 → 71.0 | – |

## Section count, 173,606 triples

The following values are medians of per-round sums of isolated query times.
On each S3 store we ran Q1, Q2, Q4, Q8, Q9, Q11 and Q12. Disk includes all
14 queries, including single-pattern Q6 and Q14, which delegate. Compare
builds within a row. Section counts change physical size and I/O.

| Store | Sections | First ms | Repeat ms | First GETs, either build |
| --- | ---: | ---: | ---: | ---: |
| [MinIO](minio/1-2/) | 2 | 361.0 → 200.4 | 211.9 → 50.8 | 243 |
| [MinIO](minio/1-8/) | 8 | 557.2 → 418.1 | 200.5 → 64.5 | 812 |
| [MinIO](minio/1-32/) | 32 | 826.6 → 824.7 | 217.6 → 81.4 | 1,922 |
| [RustFS](rustfs/1-2/) | 2 | 357.5 → 162.7 | 220.4 → 52.7 | 243 |
| [RustFS](rustfs/1-8/) | 8 | 464.0 → 285.7 | 218.9 → 65.7 | 812 |
| [RustFS](rustfs/1-32/) | 32 | 536.2 → 395.1 | 225.0 → 79.9 | 1,922 |
| [Disk](disk/1-2/) | 2 | 231.5 → 115.8 | 198.8 → 84.4 | – |
| [Disk](disk/1-8/) | 8 | 343.9 → 186.4 | 268.4 → 117.0 | – |
| [Disk](disk/1-32/) | 32 | 478.3 → 301.1 | 304.7 → 126.7 | – |

The MinIO first-pass total at 32 sections hardly changed. Q9 itself rose
from 186.1 to 192.9 ms with 192 GETs, winning two of five initial pairs.
Its repeat fell from 70.1 to 24.8 ms with all data cached. Other first-pass
MinIO regressions were Q11 and Q12 at two sections and Q12 at eight.
The timings include local scheduling and server variance. The small sample
sizes support a direction on this host, with no claim of statistical significance.

## How to check the results

All 1,944 executions in 972 workers matched the independent SQLite answer
columns, row counts and SHA-256 of the sorted binding bag. Of 972 candidate
executions, 912 used translated IDs and 60 were single-pattern controls.
The LUBM runs never spilled. A [separate stress test](overlap.json) joined
two sections with 300,000 subject-object pairs each and 100,000 in common.
It spilled once and verified each of the 500,000 expected pairs exactly
once. The standalone release test measured with macOS `/usr/bin/time -l`
peaked at 62.94 MiB RSS and 43.86 MiB physical footprint, including fixture
generation, snapshot construction and verification.

The [regressions](../../../tests/hypergraph.rs) include overlapping local
numbers, language tags, long literals, scoped blank nodes, named graphs,
masks, reinsertion and retained snapshots. A unit test forces distinct
spellings to share a hash across table growth. The W3C subset passed 68
reads per policy and 61 updates. The hypergraph planner delegated those
68 reads, so the direct coverage comes from the regressions and LUBM.

Each pair alternates build order across rounds. Each worker opens a fresh
reader and runs the same query twice. Timers include parsing, planning and
streaming through the last row. The harness retains results for verification.
Opening, JSON serialization and reference checks are outside the query timer.
Peak RSS is for the client process over both passes, including the answer
and caches, excluding the S3 service. We took the larger of sampled RSS and
the OS high-water mark. The harness enforced 256 MiB and 120 seconds per
worker. The maximum measured was 231.88 MiB. No OS or server caches were
flushed. All cells have five pairs except the round-robin ten-university case.
We used local HTTPS MinIO on port 9000 and temporary RustFS 1.1.0 on a separate
loopback port. Both used dedicated prefixes, read-back verification and checked
cleanup. Each folder above contains the worker, query and input hashes,
catalog pin, object digests and gzipped raw JSON lines.

From the project root, audit the archived pairs with the [reporter](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/lubm/compare_lubm.py).

```sh
H="$PWD/benches/lubm"
D="$PWD/evidence/hypergraph/translation"
for store in minio rustfs disk; do
  for layout in 1-2 1-8 1-32 10-pred 10-8; do
    oracle="$PWD/evidence/lubm/answers.json"
    trials=5
    case "$layout" in 10-*) oracle="$PWD/evidence/lubm/ten/answers.json" ;; esac
    if [ "$layout" = 10-8 ]; then
      trials=3
      if [ "$store" = disk ]; then trials=1; fi
    fi
    python3 "$H/compare_lubm.py" "$D/$store/$layout/runs.jsonl.gz" \
      "$oracle" --baseline baseline --trials "$trials" --require-custom || exit 1
  done
done
cargo test --release --locked --test planner_cost translated_large_overlap -- --ignored --nocapture
```

## Rerun

Generate the [LUBM inputs and answers](../../../benches/lubm/README.md) first.
Set LUBM1 and LUBM10 to the two absolute workspace paths. Use the
[trace runner and local TLS setup](../../../HYPERGRAPH.md#reproduction).
BEFORE and AFTER are absolute paths to the previous and current release
sg-lubm binaries. The previous build is the final local build from the
[single-section study](../bindings/README.md). Each manifest pins both
binaries. To reconstruct its behavior in a separate source copy, return
`Ok(None)` in the second-section branch of `Bindings::for_bgp` and restore
the `leaf.sections > 1 && *upper > MAX_SEEN as u64` guard for every planner
in `Graph::extract`. That reproduces the control logic, not its binary digest.

```sh
H="$PWD/benches/lubm"
CLI="$PWD/target/release/s3graph"
RUN="$(mktemp -d)"
for k in 2 8 32; do
  python3 "$H/sections.py" "$CLI" "$LUBM1" "$RUN/1-$k" "$k"
done
python3 "$H/sections.py" "$CLI" "$LUBM10" "$RUN/10-pred" 8 --by-predicate
python3 "$H/sections.py" "$CLI" "$LUBM10" "$RUN/10-8" 8
cd "$RUN/10-pred"
python3 "$H/remote_planner.py" "$AFTER" minio --trials 5 \
  --variant "baseline=$BEFORE" --engines baseline hypergraph --queries q09 q02 q08
python3 "$H/planner_matrix.py" "$AFTER" disk --series stream --trials 5 \
  --variant "baseline=$BEFORE" --engines baseline hypergraph --queries q09 q02 q08
```

Repeat the remote invocation with a fresh output directory and the RustFS
environment. For each other layout use its trial count and query list above.
The [partitioner](https://github.com/lupuszr/s3graph/blob/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/lubm/sections.py) assigns each input line
to its zero-based row number modulo the section count. With `--by-predicate`
it instead takes the first eight bytes of the SHA-256 of the N-Triples
predicate as a little-endian integer modulo eight and uses the complete
local predicate index. Each section has its own dictionary and object in
the same default graph. No data or index changes occur between builds.
