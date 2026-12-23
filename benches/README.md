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
