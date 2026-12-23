# Reproduce the trials

For the [three-engine LUBM comparison](lubm/README.md), use its separate
Rust, Java and Python harness. The s3graph-only benchmarks below implement
data processing, page codecs, query execution, result checks, S3 operations
and statistics in Rust. POSIX shell scripts select the matrix
and launch fresh processes. No Python or external C++ sorter is required.
Criterion and the benchmark dependencies live under dev-dependencies.

## Build and input verification

Use the three public files identified in [sources](fixtures/sources.txt),
stored under their short names. The pinned [input digests](fixtures/inputs.sha256)
are mandatory. The latest upstream versions may change. Supply the exact
snapshots for parity. The benchmark decompresses db.ttl.bz2 in process.
Its line-oriented Turtle parser requires one statement per data line and
accepts exactly the two known invalid lines as rejections. Normal CLI
imports fail on syntax errors.

```sh
mkdir -p work
sh benches/run.sh work/local-run "$INPUTS"
```

This runs the full local preparation, four real layouts, two synthetic
partitions, complete file verification, small dictionary samples, prefix
comparison, Criterion and local query checks. The output must be new. Plan
for several GiB of temporary files and compiled dependencies.

```sh
cargo bench --locked --bench s3graph
cargo bench --locked --bench s3graph -- criterion work/local-run/real
cargo bench --locked --bench s3graph -- pair work/local-run/n10000 --view fixed
cargo bench --locked --no-default-features --bench s3graph -- pair work/local-run/n10000 --view variable --full
```

The default Criterion group measures adaptive encoding and decoding of
a generated 2,730-row leaf. The criterion subcommand measures warm query
evaluation over the supplied real snapshot. Pair runs use a separate
cold/warm driver so that one cold cache and one process high-water mark
belong to each pair. The no-default-features build disables sep-0006.
The hash control uses --full to disable subject and object summaries.
Graph and predicate filters still apply.

## Local MinIO matrix

Use an existing unversioned local test bucket. Provide the existing local
test environment privately, including AWS_ENDPOINT_URL_S3 set to
`https://127.0.0.1:9000`, RFC226_BUCKET, AWS_DEFAULT_REGION, AWS_CA_BUNDLE,
AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY. Leave S3GRAPH_RUSTFS unset
for MinIO. The harness never starts, stops or reconfigures a service.

```sh
sh benches/run.sh work/range-run "$INPUTS" --minio
```

Each dataset has a separate random prefix. The harness checks versioning
and an empty inventory before a conditional upload. It checks key names
and lengths, issues range queries, then verifies and deletes only the
receipt's inventory. It lists each prefix again to prove emptiness. The
shell trap attempts cleanup on failure. After a forced interruption, retain
the local files and use the same private settings to run the following
for each directory with a remaining minio.receipt.

```sh
work/range-run/lateral cleanup work/range-run/n10000
```

After the run, check medians, answer equality, zero warm reads, peak RSS
and all cleanup counts offline.

```sh
cargo bench --locked --bench s3graph -- report evidence
```

The [first matrix](trials.sh) includes default graph, single-page and
small/dense controls. [Layouts](layouts.sh) balances the order of the four
buffer/alignment combinations. [Codecs](codecs.sh) rotates the order of
three representations. [Named](named.sh) alternates plans and backends.
Measured values vary with service caches, the filesystem and host load.
The saved runs used separate invocations of these same matrices. The first
matrix overlapped other local work. Later runs tested the factors separately.

## Optional original files and W3C tests

Use the original real data folder containing all eight schema-*.bin files,
the corresponding schema-files.json pin collection and the old directory
containing 00078.bin and both minio/catalog-*.z files.

```sh
work/local-run/lateral verify "$OLD_SCHEMA_DIR" work/local-run/prepared --pins "$SCHEMA_PINS"
work/local-run/lateral legacy "$OLD_NAMED_DIR" work/local-run
```

The first command decodes every original dictionary and every permutation.
The second checks all routing entries and the single available S64 object.
It does not imply that all 11,000 old objects were available for comparison.

For the W3C subset, supply the [rdf-tests checkout](https://github.com/w3c/rdf-tests/tree/03a6561af4a7e4ef782b00a37716ec1f8d3b76b3/sparql/sparql11)
at commit `03a6561af4a7e4ef782b00a37716ec1f8d3b76b3` with sparql/sparql11.
Point W3C_SUITE at its Git root. The test verifies HEAD and uses local files.
It runs each of 17 cases with whole and split input documents, both
before and after compaction, for 68 checks per evaluator configuration.

```sh
cargo test --release --locked --test w3c -- --ignored --nocapture
cargo test --release --locked --no-default-features --test w3c -- --ignored --nocapture
```

The subset covers pp01–03, pp06–12, pp14, exists01–02, constructwhere01–03
and constructlist. Each case uses one object per document and then one
object per triple. Results are checked as solution multisets, ordered rows
for pp14, Boolean values or canonicalized RDF graphs.

The same commands run the [transactional update suite](../tests/w3c/updates.rs).
It reads 61 UpdateEvaluationTest entries from seven manifests, checking
the expected graphs immediately after each update, after a physical packing
pass and after compaction.

## Binary catalog

Run the [Rust comparison](catalog.rs) against an existing standalone
snapshot directory and an optional SELECT file. It reads the snapshot
without modifying it. For a quick check use the [bundled example](../README.md#quick-start).
To generate the larger synthetic snapshots on their own, use fresh output
paths and the commands below.

```sh
cargo bench --locked --bench catalog -- work/demo examples/join.rq
for n in 1000 10000; do
  cargo bench --locked --bench s3graph -- synthetic "$n" "work/graphs-$n" --frame-terms 512
  cargo bench --locked --bench catalog -- "work/graphs-$n" benches/fixtures/catalog.rq
done
```

The [recorded trials](../evidence/catalog-binary.jsonl) used Apple M3,
macOS 15.5 and Rust 1.93.0. Each cell gives stored bytes and median open
time in milliseconds across eleven trials. The synthetic join used
ten graphs and two sections per object. The next two rows use the
544-document DKG inventory with the [Bloom](#query-optimization-matrix)
and [local](#predicate-index-comparison) builds and their `variable.rq`
query for `https://schema.org/name`. The two DKG snapshots predate the addition
of join statistics. The comparison preserves their existing metadata.
A newly built snapshot may include extra statistics. The last two controls
use [LUBM(1)](lubm/README.md) with statistics and the two-file quick start.

| Snapshot | JSON + zlib B / ms | Binary B / ms | Binary + Zstd B / ms | SELECT rows |
| --- | ---: | ---: | ---: | ---: |
| 1,000 objects | 346,610 / 5.787 | 894,562 / 2.000 | 191,895 / 0.637 | 1,000 |
| 10,000 objects | 2,999,305 / 52.991 | 8,749,808 / 19.451 | 1,622,032 / 5.812 | 1,000 |
| 544 graphs, Bloom | 109,144 / 1.726 | 220,715 / 0.581 | 86,266 / 0.399 | 1,645 |
| 544 graphs, local IDs | 177,616 / 3.464 | 965,090 / 2.306 | 128,997 / 0.929 | 1,645 |
| LUBM(1), Q9 | 1,156 / 0.0170 | 3,446 / 0.0081 | 1,198 / 0.0072 | 208 |
| Quick start | 459 / 0.0076 | 493 / 0.0016 | 317 / 0.0035 | 1 |

For each snapshot the harness encodes the same logical catalog three ways.
The JSON control uses fast zlib. The binary default chose a single level 1
Zstd frame for the first five cases. It kept the 493-byte quick start
catalog raw. Its Zstd form saved 176 bytes but took longer to open.
The timed call is `CatalogView::open` over
already resident bytes, including SHA-256, decompression when applicable,
parsing and validation. The input byte count changes the hashing cost.
Disk, network, encoding, dropping the view, building the graph directory
and evaluating SPARQL are outside this interval. The times measure the
whole open path for each encoding. They do not isolate the cost of copying.

The harness also checks a full catalog round trip and compares sorted
SELECT bindings, including duplicates. It independently sums binary fields
and directory lengths. Each raw body had zero unaccounted bytes. When named
graphs exist, the first name in a raw view points into the input buffer. Compressed views
borrow the expanded buffer. Both paths leave the editable catalog
unmaterialized after the query. See the [layout](../FORMAT.md#pin-and-catalog)
and the [separate end-to-end trials](../TRANSACTIONS.md#measurements).

For the LUBM control, rebuild a single default-graph snapshot from
`common.nt` and pass the snapshot and `queries/q09.rq` to the catalog
benchmark. The 1,635,528-byte RDF object was byte-identical across the
change. The [binary run](../evidence/lubm/adaptive/binary-choices.jsonl)
matched the [earlier run](../evidence/lubm/adaptive/choices.jsonl) across
all 732 observations from the 14 queries, including warm-ups. The query,
trial, automatic or forced selection, join plan, answer hash, calls and
reads all matched. The harness also checks the independent reference
answers. This check covers one university.

## Transaction benchmark

The [concurrent client test](CONCURRENCY.md) has a separate runner for
mixed readers and writers on disk, MinIO or RustFS, with profiles from
10 seconds to 24 hours and a version-ordered reference model.

See the [reproduction guide](../TRANSACTIONS.md#reproduction) for the
standalone Rust harness. Use a loopback HTTPS MinIO or RustFS server. The fixture
builder, validation, concurrent writers and cleanup run in the same binary.

The [streaming read comparison](STREAMING_READ.md) measures full results,
predicate queries and grouped aggregates after the same five inserts.
The [graph reuse comparison](GRAPH_REUSE.md) repeats those queries with
each reader optimization alone, both together and both disabled.

The [INSERT packing comparison](INSERT_PACKING.md) alternates the streaming
writer with and without multi-graph packing on the same server. The
[streaming INSERT comparison](STREAMING_INSERT.md) covers the parser
controls. The earlier [write comparison](S3_WRITES.md) uses the same commit code on both
servers, checks graph changes after reopening, and times individual S3
requests on synthetic objects. Run only one backend at a time. Use the
[MinIO setup](#local-minio-matrix) with `S3GRAPH_RUSTFS` unset. For RustFS
use the [separate loopback setup](#dictionary-frame-comparison). The
requested backend must agree with the endpoint and environment flag.
The commands below assume the [prepared DKG copies](../DKG_PACK.md#reproduction),
including `gc-proof` with only v545 retained. Run in the scratch directory
containing `packed` and `gc-proof`.

```sh
# Export TX_BIN as the executable from cargo bench --locked --bench transactions --no-run
# Set SERVER to minio or rustfs in its corresponding private environment.
"$TX_BIN" "$SERVER" >"$SERVER-tx.jsonl"
"$TX_BIN" probe "$SERVER" >"$SERVER-probe.jsonl"
"$TX_BIN" sizes "$SERVER" >"$SERVER-sizes.jsonl"
python3 "$ROOT/benches/dkg_insert.py" "$SERVER" >"$SERVER-insert.jsonl"
"$DKG_BIN" mutate "$SERVER" "$DKG_INPUT" gc-proof >"$SERVER-mutate.jsonl"
python3 "$ROOT/benches/dkg_scale.py" "$SERVER" >"$SERVER-scale.jsonl"
python3 "$ROOT/benches/dkg_scale.py" "$SERVER" --preloaded >"$SERVER-preloaded.jsonl"
# macOS only. Supply the PID of the local server listening on the configured endpoint.
python3 "$ROOT/benches/dkg_scale.py" "$SERVER" --preloaded --server-pid "$SERVER_PID" >"$SERVER-memory.jsonl"
python3 "$ROOT/benches/dkg_scale.py" "$SERVER" --chunks >"$SERVER-chunks.jsonl"
```

For the embedded controls, run the following separately with the pinned
Blazegraph jar, compiled Java class and Oxigraph binary from the
[packing guide](../DKG_PACK.md#reproduction). Each run clones the stores.
The 256 MiB and 1 GiB trials use separate result files. A memory failure
produces a record without a latency. Only completed inserts are verified.

```sh
for engine in oxigraph blazegraph; do
  python3 "$ROOT/benches/dkg_scale.py" "$engine" >"$engine-scale.jsonl"
  python3 "$ROOT/benches/dkg_scale.py" "$engine" --gib >"$engine-gib.jsonl"
  python3 "$ROOT/benches/dkg_scale.py" "$engine" --gib --preloaded >"$engine-large.jsonl"
done
```

The insert worker uses copies of all retained objects in `packed`. In the
mutation check the same active graph data is staged from the much smaller
retained file set in `gc-proof`. The source copies are never modified.
Only the benchmark programs need the Python orchestration environment.
The S3-only insert path needs neither a Java jar nor an Oxigraph server.

### GET cost comparison

Run the [six treatments](../GET_COST.md#reproduction) with the
[Rust driver](get_cost.rs). Each invocation covers one configuration,
one backend and three isolated databases. The remote mode accepts only
the local MinIO configuration above.

The [transactional DKG driver](dkg_get.rs) uses the 544-snapshot inventory
and both pinned SPARQL queries. It checks the full RDF export, the original
layout and an update replay over the same triples. The [reproduction
guide](../DKG_GET.md#reproduction) covers both templates, eight modes,
disk and loopback MinIO.

The [cross-graph packing comparison](../DKG_PACK.md#reproduction)
adds four object targets, packing followed by graph maintenance, and a
[process runner](dkg_compare.py) for embedded Rust Oxigraph, Blazegraph
and s3graph. It checks typed, multiplicity-preserving bindings.
The [INSERT runner](dkg_insert.py) uses fresh copies for each trial and
compares all inserted RDF terms after reopening. Run it from the same
scratch directory with the same worker paths as the SELECT runner.

### Persistent history

The [history harness](support/history.rs) creates 97 named graphs, appends
one triple per transaction, opens four versions by number and time, and
checks SELECT bindings, retries, retention, diff and restore. See the
[history report](../HISTORY.md#reproduction) for the control writer, disk
and loopback MinIO commands. Every remote trial uses a fresh random prefix.

## Predicate index comparison

The local snapshot directory must contain the ordered inventory with
pairs of snapshot key and source length in `inventory.json`, the original
`nt/0000.nt` through `nt/0543.nt` files, and the two checked SELECT files
`variable.rq` and `fixed.rq`. The script pins both result multisets to
their source-derived SHA-256 digests. The source corpus and results
containing individual bindings stay outside the repository.

```sh
mkdir -p work
cargo bench --locked --bench s3graph --no-run 2>work/compile-predicates.log
runner=$(sed -n 's/.*(\(target\/release\/deps\/s3graph-[0-9a-f]*\)).*/\1/p' work/compile-predicates.log | tail -1)
base=work/predicate-run
"$runner" predicate-build "$SOURCE" "$base" > work/predicate-storage.jsonl
sh benches/predicates.sh "$runner" "$SOURCE" "$base" > work/predicate-files.jsonl
```

`predicate-build` requires a fresh destination and temporary disk space.
It prepares each RDF document once, writes four layouts with the same
object names and verifies all corresponding object digests. Run
`"$runner" predicate-storage "$base"` to recompute the size report.

With the local MinIO environment described above, use the following to
run both backends, five cold/warm pairs per query and mode.

```sh
sh benches/predicates.sh "$runner" "$SOURCE" "$base" --minio > work/predicate-pairs.jsonl
```

Every new prefix has its own receipt. Stage and cleanup counters remain
in the base directory. When repeating the measurement, preserve the
earlier JSON outputs first. The general pair driver accepts
`--query-file` with `--answer-sha256` for external SELECT workloads.
It checks both answers even if the repeat still issues reads.
The macOS footprint field is null on other operating systems.

## Dictionary frame comparison

Use the 544 original DKG inputs, inventory and two SELECT files described
above. Set SOURCE to the directory containing them. Each layout is built
from the same prepared terms. The writer checks index and dictionary
identity across all five builds. Use a fresh destination.

```sh
mkdir -p work
cargo bench --locked --bench s3graph --no-run 2>work/compile-frames.log
runner=$(sed -n 's/.*(\(target\/release\/deps\/s3graph-[0-9a-f]*\)).*/\1/p' work/compile-frames.log | tail -1)
base=work/frame-comparison
"$runner" frame-build "$SOURCE" "$base" > work/frame-storage.jsonl
sh benches/frames.sh "$runner" "$SOURCE" "$base" disk > work/frame-disk.jsonl
"$runner" frame-trace "$base" "$SOURCE/variable.rq" --cache-mib 32 > work/frame-trace.jsonl
```

For local MinIO, supply the restricted environment above. For RustFS,
use a separate unversioned test bucket, its own short-lived credentials,
AWS_CA_BUNDLE, region, and an HTTPS endpoint on 127.0.0.1 with port
1024–65535 other than 9000. Set S3GRAPH_RUSTFS=1 only for that run.
Switch the environment between commands. The two runs must be sequential
because the receipt in each snapshot directory is shared.

```sh
sh benches/frames.sh "$runner" "$SOURCE" "$base" minio > work/frame-minio.jsonl
S3GRAPH_RUSTFS=1 sh benches/frames.sh "$runner" "$SOURCE" "$base" rustfs > work/frame-rustfs.jsonl
```

The trace wraps the local store and counts full and partial reads of small
objects on the variable-graph workload. Repeat with `--cache-mib 34` or
`--cache-mib 64` against the same five snapshots. The original frames.sh
matrix pins 32 MiB for historical comparisons. Set CACHE_MIB=64 to
measure the new budget. The trace runs all variants in-process and only its I/O
counts and buffer occupancy are used. Use the separate pair workers for
memory and latency. The [report](../FRAMES.md) lists external engine
versions, setup, timing boundaries, checks and raw pairs. Those external
database drivers are independent of the Rust runner.

### New defaults and projection control

Use the f64 snapshot from frame-build. To reproduce the disk cache control,
repeat the following pairs with five fresh processes per setting. Rotate
the order between trials. The first invocation below warms with a different
projection before the original query. Omit both second-query options and
use the original query twice for the same-query control.

```sh
sed 's/SELECT ?g ?s/SELECT ?s/' "$SOURCE/variable.rq" > work/project.rq
full=81df32fed42a21f86057bd9cb0e447ffc5f027aea5634a2316d1ec794c1d4600
project=97d8fb4d1bc3571b59b0b7f0a02c83c32923738bedf1d556b5c82e666b0cba27
"$runner" pair "$base/f64" --query-file work/project.rq --answer-sha256 "$project" \
    --second-query "$SOURCE/variable.rq" --second-sha256 "$full"
for cap in 32 34 64; do
    "$runner" pair "$base/f64" --cache-mib "$cap" \
        --query-file "$SOURCE/variable.rq" --answer-sha256 "$full"
done
```

For the fixed control, replace the first query and its digest with the
fixed pair from frames.sh. Compare the second query_ms in each pair.

## Optional joins across five named graphs

This run used the f64 snapshot above and the Agent Blackbox partition
query. The graph list consists of the first five documents in inventory
order with a DependencySignal type assertion, at zero-based positions
25, 26, 31, 36 and 38. Each contributes 50 DependencySignal and 50
InjectionSignal subjects. All 544 graphs remained in the stores.

The query projects 29 variables, combines two branches with UNION and
uses 34 OPTIONAL clauses. One OPTIONAL is in the legacy branch, which
has no matches here. The 33 remaining clauses look up properties of the
same subject. It orders distinct results by graph and subject with a
50,000-row limit and zero offset. These are testnet fixtures with many
absent properties. The five documents contain 3,000 triples in total.

For a replay with access to the source corpus and application, pass the
five graph IRIs to the application's `_partition_threats_sparql` with its
default arguments. Save the returned UTF-8 string without appending a
newline. The application, input data and individual answers stay outside
this repository. Verify the query bytes and run the pair worker from
the dictionary frame experiment.

```sh
q=work/partition.rq
sha=10a304b5f9fe990b1072e4ea57825221a9c1097b0765355794c4d357c1e76bc2
echo "$sha  $q" | shasum -a 256 -c - &&
  "$runner" pair "$base/f64" --query-file "$q" \
    --answer-sha256 ffa18944bf291d0a5db1dc212ac4101650f4696105f8926d40f2a54114b6439a
```

The expected rows were built directly from the five N-Triples files,
grouping by graph and subject, checking for single-valued properties
and filling absent columns with nulls. The pair worker compares sorted
bindings with the expected digest. A separate CLI check compared all
29 column names and the ordered rows. The embedded engine drivers
checked ordered rows and column names after normalizing RDF escapes.

[Recorded pairs](../evidence/join-pairs.jsonl) use the [same engines and
timing boundaries](../FRAMES.md#limits-on-comparison). Five fresh processes
per configuration each ran the query twice. Disk, Blazegraph and
Oxigraph with an explicit graph list rotated order. Local HTTPS MinIO
and RustFS ran in separate batches. Both prefixes were empty after
deleting 545 objects each. The 256 MiB RSS watchdog covered the query
process only. The additional Oxigraph run without the API graph list
was one completed diagnostic pair during development, outside the
rotating series. It overlapped local work. An earlier probe hit its
120-second limit for the pair and is excluded from timings.

Before graph selection, s3graph exceeded the same RSS budget on this
workload. The reader now derives a candidate graph list when VALUES
binds the graph variable of a single supported GRAPH pattern. The
original VALUES join still determines row multiplicity. UNDEF, nested
graph scopes and unsupported expressions fall back to normal evaluation.

## Query optimization matrix

The CLI and Rust defaults enable graph routing, subject range reuse,
OPTIONAL pruning and the `bloom-v1` catalog. The benchmark `pair` driver
starts with the three reader optimizations disabled so it can measure
each independently. The scripts select all eight combinations with
`--graph-index`, `--subject-cache` and `--prune-optional`. The benchmark
layout named `bloom` stores the default `bloom-v1` index.

Use the [same source inventory](#predicate-index-comparison), runner and
[checked partition query](#optional-joins-across-five-named-graphs).
Use an empty destination. All four catalogs share byte-identical data
objects. Storage verification checks every known predicate against
every section using the exact presence table.

```sh
base=work/optional-run
"$runner" predicate-build "$SOURCE" "$base" --joins > work/optional-storage.jsonl
"$runner" predicate-storage "$base" --joins > work/optional-recheck.jsonl
cmp work/optional-storage.jsonl work/optional-recheck.jsonl
sh benches/optional.sh "$runner" "$base" work/partition.rq disk > work/optional-disk.jsonl
```

For the dense control, copy the original graph list into a query with six
properties present for every selected subject. For rare predicates, use
one unscoped named-graph query per property. The expected hashes are in
[optional.sh](optional.sh). The two ordered tests check the header and
all rows before sorting a second time for the multiset check.

```sh
{
    cat <<'RQ'
PREFIX dp: <urn:defender:p:>
PREFIX schema: <http://schema.org/>
SELECT ?sourceGraph ?threat ?severity ?name ?description ?packageName ?packageVersion ?packageEcosystem WHERE {
RQ
    sed -n '/VALUES ?sourceGraph /p' work/partition.rq
    cat <<'RQ'
  GRAPH ?sourceGraph {
    ?threat a <urn:defender:DependencySignal> .
    OPTIONAL { ?threat dp:severity ?severity }
    OPTIONAL { ?threat schema:name ?name }
    OPTIONAL { ?threat schema:description ?description }
    OPTIONAL { ?threat dp:package ?packageName }
    OPTIONAL { ?threat dp:version ?packageVersion }
    OPTIONAL { ?threat dp:ecosystem ?packageEcosystem }
  }
} ORDER BY ?sourceGraph ?threat
RQ
} > work/dense.rq
mkdir -p work/rare
for p in containedInPlace isPartOf touristType; do
    printf 'SELECT ?g ?s ?o WHERE { GRAPH ?g { ?s <https://schema.org/%s> ?o } }\n' "$p" > "work/rare/$p.rq"
done
sh benches/optional.sh "$runner" "$base" work/dense.rq disk > work/optional-dense.jsonl
sh benches/optional.sh "$runner" "$base" work/rare disk > work/optional-rare-disk.jsonl
sh benches/optional-controls.sh "$runner" work/local-run "$base/frequent" "$SOURCE" > work/optional-controls.jsonl
```

The last command also uses the `real`, `n1000` and `n10000` directories
from [run.sh](run.sh). Repeat the partition and rare commands with the
last argument changed from `disk` to `minio` or `rustfs` and save each
output separately. Switch the local HTTPS environment between backends
as in the [frame comparison](#dictionary-frame-comparison). Each S3
invocation stages and cleans four independent prefixes. Archive its stage
and cleanup JSON files before the next invocation on the same backend.

For the [report](../OPTIONAL.md), group pairs by backend, dataset, query
and the three reader settings. Use the median of five `runs[0].ms` values
for first including open, and the median of `runs[1].ms` for repeat.
Use the maximum process high-water mark for memory. Compare
`runs[*].io` counters separately from the timing fields.
