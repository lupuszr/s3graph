# Three-engine HTTP comparison

The measurement boundary is a loopback HTTP client reading the entire reply.
All servers use persistent connections and a fresh on-disk database per trial.
The benchmark launches its own HTTPS RustFS process and checks that each test
prefix is empty after deletion. Never point this harness at an existing store.

s3graph uses its release HTTP endpoint with the default B+ tree, Hypergraph
planner and an explicit group limit of 8. The two test adapters directly
invoke the PyOxigraph store and Blazegraph Sail APIs. They are bound to an
ephemeral loopback port and only implement what these fixtures need.
Blazegraph uses DiskRW in quad mode, disables text indexing, inference and
truth maintenance, and acquires a native unisolated connection per write.
The JVM has a 1 GiB maximum heap. In
the agents read suite and LUBM, the query uses Blazegraph's default
include-inferred setting. No inferred data are generated. On this jar
requesting an extra explicit-only filter raised an AssertionError in
FastRangeCountOp on COUNT(*). The verification and scale suites retain
the prior explicit-only option. Oxigraph uses the persistent RocksDB
store, a shared Store object and one update per HTTP call. The counter test
adds a separately labeled Oxigraph control with a process-wide lock around
Store.update. All other Oxigraph runs use the native store directly. The client sends the
same idempotency header to each server. Only s3graph processes it.
The two adapters have no authentication and must only be used locally.

## Reproduce

Run from the repository root. Use the [pinned LUBM workflow](../lubm/README.md)
to generate the two workspaces. Each must contain the original queries,
common.nt, input.json and answers.json. The DKG replay additionally requires
authorized access to the original 136 private request bodies. The runner
verifies their ordered hash before writing. Do not publish those files,
database files or server logs.

Dependencies on this run were macOS arm64, OpenSSL 3, Python 3.9.6,
pyoxigraph 0.5.14, boto3 1.42.59, psutil 7.2.2, JDK 21.0.9, Blazegraph
2.1.6-SNAPSHOT (jar SHA-256
`930c38b5bce7c0ae99701c1f6ef3057c52f3f385d938e1397a3e05561c7df5de`),
and RustFS 1.1.0 (macOS aarch64 ZIP SHA-256
`952482d9a68feab924efd9e42ca6c7eecca3235c53f424a1b97a12c63662efb4`).
Use the same release binary throughout. Do not run the cases concurrently.

```sh
set -eu
umask 077
export BLAZE_JAR=/absolute/path/to/blazegraph.jar
export PYTHONDONTWRITEBYTECODE=1
export DKG_INPUT=/absolute/path/to/side-testnet
export GRAPH_IRI=did:dkg:context-graph:agents
mkdir -p work
out=$(mktemp -d "$PWD/work/full.XXXXXXXX")
ln -s /absolute/path/to/authorized/inputs "$out/inputs"
cp /absolute/path/to/rustfs "$out/rustfs"
cargo build --locked --release --bin s3graph --example overlap
javac -cp "$BLAZE_JAR" -d "$out" benches/full/BlazeHttp.java
python3 benches/overlap_concurrency.py "$out/inputs" "$out/rustfs.jsonl" \
    --rustfs "$out/rustfs" --rounds 3 --modes tree --clients 1 2 4 8 --groups 8
for db in oxigraph blazegraph; do
    python3 benches/full/run.py "$out" writes --engines "$db"
done
python3 benches/full/run.py "$out" counter
python3 benches/full/trace_counter.py "$out"
python3 benches/full/run.py "$out" reads
python3 benches/full/run.py "$out" lubm --lubm work/lubm
python3 benches/full/run.py "$out" scale
python3 benches/full/report.py "$out" "$out/evidence" "$out/results.html"
```

The report script can read the compressed evidence directly. It needs the
two LUBM answers.json files to audit the binding multisets. It does not need
the DKG source or a running database to regenerate the chart.

## Measurement boundaries

- DKG replay uses 20, 10, 56 and 47 concurrent FIFO inserts with a delete
  barrier between adjacent waves. It measures the wall time of the whole
  replay, including all three deletes. The client pool starts before the
  timer. Each connection has at most one outstanding request. All submitted
  requests are counted. Acknowledged latency includes upload and queueing.
  p50, p95 and p99 use nearest-rank percentiles within each run. Throughput
  and each latency percentile use the median of three independent runs.
  Every trial checks a new reader on persisted data against the same sorted
  SHA-256 digest of 203,882 unique triples in the target named graph.
- The dependent update suite uses the [same increment](../group_race.py)
  136 times after inserting zero. One server handles all clients of each
  engine. A comparable run must end with exactly one binding equal to 136. The
  evidence keeps native Oxigraph outcomes even on mismatches. The
  throughput table always uses the serialized Oxigraph control on this
  workload. The untimed trace reads server counters after each increment.
- The scale suite reuses the five request hashes and three queries in
  [the streaming read reference](../../evidence/streaming-read.json).
  It needs the 544 original N-Triples files under DKG_INPUT/nt. A fresh
  server accepts a single INSERT DATA and shuts down. A new server reads
  the complete graph projection, name predicate and GROUP BY twice, with
  exact binding checks after each response. Three runs rotate engine order.
- The DKG read fixture is a separate sequential replay. Each LUBM fixture
  is loaded via application/n-quads in chunks of up to 175,000 statements.
  The reference is a SQLite multiset oracle over the materialized dataset.
  No query has an added LIMIT. The auxiliary full-store COUNT is recorded
  separately. If it fails, the driver checks the same query through the CLI
  on the same database and accepts only the known cross-section budget error.
  It still checks all 14 queries against the independent oracle. After loading, the database server restarts.
  Each suite runs one full ordered pass followed by three repeated passes.
  The OS and storage caches stay live. First pass means that the first
  query for a suite sees a new database process. Later queries may reuse
  cached data from previous queries. Each suite total is the median of
  per-pass sums. Client-side parsing, validation and hashing happen after
  timing. Responses are SPARQL Results JSON, including their wire encoding
  costs. PyOxigraph materializes the JSON buffer in the adapter. Blazegraph
  and s3graph stream their responses.
- Process CPU is user plus system time. RSS is sampled at 50 ms and at
  boundaries, excluding the load generator. The comparison shows each
  process separately and the sum of process peaks for s3graph plus RustFS.
  The peaks can occur at different times and shared pages can count twice.
  The sampler can miss short spikes. No RSS limit is enforced.
- Server startup, initial health checks, validation, cleanup, and fixture
  generation are outside write timings. No CPU pinning, OS cache flush or
  network delay is applied. Temporary prefixes are isolated. This is a
  single-host measurement, with different transaction implementations,
  durability policies, runtimes, HTTP paths, and storage backends. It
  cannot predict throughput on a networked or replicated object store.

## CPU, memory and storage

The resource view reads CPU and RSS from the original HTTP trials. The read
timings end at the last HTTP byte. Resource sampling spans the whole pass
including the intervals during which the separate client validates responses.
Server background work such as GC during those intervals can contribute to
CPU. CPU seconds sum user and system time across threads and may exceed
wall time. RAM uses the sum of individual sampled RSS peaks for each trial,
then the median across trials. The individual process medians shown under
the sum may differ slightly from that total. First passes are single samples.

The original trials removed their stores. A separate macOS run recreates
the same fixtures in disposable stores and verifies the answers after
reopening. It samples disk use once per engine and fixture, after the
writer exits and before opening a reader. The sequential DKG store is
used for the SELECT comparison. Separate eight-client DKG and counter
runs supply the storage measurements for the write view. No sizes for
other concurrency levels are inferred. The five single inserts use
the original pinned requests. S3 prefixes are isolated and checked empty
after cleanup.

- Disk space sums allocated blocks of regular files (st_blocks × 512),
  counting an inode once. It covers the complete new RustFS data directory,
  the Oxigraph RocksDB directory, or the Blazegraph journal. This includes
  history, engine metadata and logs inside those locations. The switch
  excludes RustFS CPU and RAM and restricts the disk figure to the bucket.
  A separate S3 size sums object payload lengths. Neither size estimates
  SSD wear or underlying device compression.
- Disk I/O sums the changes in ri_diskio_bytesread and ri_diskio_byteswritten
  from macOS proc_pid_rusage across the database and storage processes.
  It includes background work during the sample. Write counters stop at
  the end of the load, before process shutdown. Cached access can contribute
  zero bytes. Filesystem I/O and S3 requests have different accounting.
- The optional RocksDB control uses its own fresh databases and compares
  three stages. It checks the answers after reopening and again after an
  explicit Store.optimize() and flush(). Compaction may change file layout
  asynchronously. These are diagnostics for the initial disk numbers.

Run after the original data and reference files are prepared. The supplemental
scripts reuse the work directory, its locally compiled Java adapter, the
verified RustFS executable and the authorized input paths. They need the
committed or local JSONL references under evidence/http-full.

```sh
cc -O2 -Wall -Werror -dynamiclib benches/full/disk_io.c -o "$out/disk_io.dylib"
python3 benches/full/resource_run.py "$out"
python3 benches/full/rocks_check.py "$out"
python3 benches/full/report.py evidence/http-full "$out/evidence" "$out/resources.html" \
    --disk "$out/disk.jsonl" --rocks "$out/rocks-check.jsonl"
```

For the SELECT view, compare disk space at the same boundary across all
engines. In three isolated runs, close the writer, open a fresh reader,
verify the answers, close it and measure the files again. Reopening can
release old RocksDB WAL files. The Disk tab shows both stages. The
optional explicit optimize step is only an Oxigraph control.

```sh
python3 benches/full/rocks_check.py "$out" --engine rustfs
python3 benches/full/rocks_check.py "$out" --engine blazegraph
```

## Exact-range cache simulation

This analysis adds tracing to a disposable copy only. Use a fresh empty
directory for the copy and keep the original checkout intact. It requires
the isolated macOS measurement setup described above. The release source
revision is bc7599d. The tracing patch emits a hash of each immutable RDF
object name, an offset and a byte length. The analyzer converts those
identifiers to ordinal numbers. No production process is modified.

```sh
mkdir "$out/trace"
git archive bc7599d Cargo.toml Cargo.lock src vendor benches | tar -x -C "$out/trace"
(cd "$out/trace" && git apply - < "$OLDPWD/benches/full/ranges.patch" && \
    cargo build --release --locked --bin s3graph --target-dir "$out/target")
python3 benches/full/range_trace.py "$out" --binary "$out/target/release/s3graph" \
    2>"$out/ranges.raw"
python3 benches/full/range_trace.py "$out" --analyze "$out/ranges.raw"
python3 benches/full/report.py evidence/http-full "$out/evidence" "$out/resources.html" \
    --disk "$out/disk.jsonl" --rocks "$out/rocks-check.jsonl" \
    --reopen "$out" --ranges "$out/ranges.jsonl"
```

Run the pinned query order twice, starting with a fresh HTTP reader.
Validate both passes against the original binding hashes. Only the exact
same immutable object, start and length can hit in the model. Replay the
order of request starts through one initially empty LRU per database.
Each entry costs the range length plus an assumed 128 bytes for metadata.
A range larger than the budget bypasses the cache. Count other requests
using the difference between server GET counters and traced RDF ranges.
Do not discount metadata or freshness checks. The simulation assumes
concurrent requests for one range share its fetch. It does not model
eviction of in-flight buffers, changes of query order, network retries,
decoding cost or allocator overhead. The simulated budget is not an
observed RSS increment. It does not predict latency or CPU savings.

## Independent HTTP read controls

[Measured results](../../evidence/read-ablation/README.md) use one release build
for every condition, including the all-off control. The serial workloads use
the DKG replay, LUBM directories and earlier three-engine reference files
described above. The eight-client workloads send one identical query per
connection. A separate deterministic control loads 32 small RDF objects.
Only RustFS is started. The two other engines supply recorded answer oracles.

Use a fresh output directory. The macOS disk helper requires libproc.

```sh
set -eu
umask 077
export PYTHONDONTWRITEBYTECODE=1 GRAPH_IRI=did:dkg:context-graph:agents
export PATH="/opt/homebrew/opt/openssl@3/bin:$PATH"
out=$(mktemp -d "$PWD/work/read-ablation.XXXXXXXX")
ln -s /absolute/path/to/authorized/inputs "$out/inputs"
cp /absolute/path/to/pinned/rustfs "$out/rustfs"
cargo build --locked --release --bin s3graph
cp target/release/s3graph "$out/s3graph"
cc -dynamiclib -o "$out/disk_io.dylib" benches/full/disk_io.c
python3 benches/full/read_ablation.py "$out" --lubm work/lubm
python3 benches/full/read_report.py "$out" "$out/evidence" "$out/results.html"
```

Regenerate the report from the included evidence without running any servers.

```sh
python3 benches/full/read_report.py evidence/read-ablation "$out/review" "$out/results.html"
```

Keep the raw request bodies and local test credentials out of the report.
The report accepts the full matrix of three trials with one and eight clients.
Each fixture's inventory must be unchanged at the object level and cleanup
must confirm an empty prefix.

## Read memory experiment

Use the setup for [independent HTTP reads](#independent-http-read-controls)
through the disk helper build, with a new empty output directory. Keep both
the original DKG replay and LUBM input pins. The memory experiment reuses
the four transport and diagnostics options in every run. The extra tests
require no running services. Each fixture owns its loopback RustFS process,
checks its object inventory and verifies cleanup.

```sh
python3 benches/full/memory_reads.py "$out" --lubm work/lubm
python3 benches/full/memory_sweep.py "$out"
python3 benches/full/memory_spill.py "$out"
python3 benches/full/memory_report.py "$out" "$out/report"
```

The report script checks the full 1, 2, 4, 8 and 16 client matrix with two
repeats. It also accepts the [archived samples](../../evidence/memory-read)
as input. Short exploratory runs can pass `--suites agents --clients 1 8`
to the first command. The synthetic spill test is independent of both
private DKG input and LUBM. It writes two overlapping N-Quads documents
with exact insert filtering disabled, then restarts the reader for each
configuration. No metadata shortcut is enabled for that control.


The archived HTTP and read experiments predate the new database defaults.
The transport and memory ablation drivers explicitly choose reader settings
for each trial. For a manual legacy control, use `--indexed-counts=false
--compact-seen=false --decoded-cache-mib 0` and keep `--workspace-mib 0`.

## Live-process comparison with Oxigraph

[Results and limits](../../evidence/compare50/README.md) cover 50 workloads,
three restart controls and a separate decoded-cache experiment. Start with a
new directory and the same authorized inputs, pinned RustFS executable,
macOS Python environment and LUBM 10 fixture used above. The main command
uses current server defaults. Both HTTP adapters keep the application alive
between writes and reads in each fixture. Leave enough disk for temporary
RustFS objects and RocksDB files. Each engine runs separately.

```sh
set -eu
umask 077
export PYTHONDONTWRITEBYTECODE=1 GRAPH_IRI=did:dkg:context-graph:agents
export PATH="/opt/homebrew/opt/openssl@3/bin:$PATH"
export DKG_INPUT=/absolute/path/to/side-testnet
out=$(mktemp -d "$PWD/work/compare50.XXXXXXXX")
ln -s /absolute/path/to/authorized/inputs "$out/inputs"
cp /absolute/path/to/pinned/rustfs "$out/rustfs"
cargo build --locked --release --bin s3graph
cp target/release/s3graph "$out/s3graph"
cc -O2 -Wall -Werror -dynamiclib benches/full/lifecycle.c -o "$out/lifecycle.dylib"
cc -O2 -Wall -Werror -dynamiclib benches/full/disk_io.c -o "$out/disk_io.dylib"
python3 benches/full/lifecycle.py "$out"
python3 benches/full/lifecycle.py "$out" --round 2 --idle
python3 benches/full/lifecycle_cache.py "$out"
python3 benches/full/lifecycle_report.py "$out" "$out/report"
```

Run the last command with `evidence/compare50` as the input directory
to verify archived results without starting a database. Optional
`--suites agents lubm` or `--suites base single split replicas large updates`
select subsets. Only complete, matched runs are accepted by the report.
Private request bodies and response data must stay outside the repository.

## HTTP upload memory

[Results](../../evidence/http-stream/README.md) include the live-process
comparison above plus one separate eight-client upload workload. Use the
same input pins, RustFS binary, Python environment, libraries and fresh
output directory. The `uploads` suite streams 32 KiB client sends with
Content-Length for every implementation. It writes eight different graph
IRIs and verifies each complete graph after timing. The 50 standard cases
keep their original HTTP clients.

The control is the membership-ID build with buffered HTTP. To reconstruct
it from the sources of this experiment, put the previous revision in a
temporary source directory and overlay only the membership changes.
The shared manifest includes the sorted-iterator refactor. The control
still calls the original in-memory batch entry point.

```sh
mkdir "$out/buffered"
git archive e7e9137 | tar -xf - -C "$out/buffered"
cp src/tx/manifest.rs src/tx/membership.rs src/tx/tree.rs src/tx/update.rs "$out/buffered/src/tx/"
cp -R src/tx/membership "$out/buffered/src/tx/"
(cd "$out/buffered" && cargo build --release --locked --bin s3graph)
cp "$out/buffered/target/release/s3graph" "$out/before"
cargo build --release --locked --bin s3graph
cp target/release/s3graph "$out/after"

run_upload_suite() {
    build=$1
    trial=$2
    shift 2
    cp "$out/$build" "$out/s3graph"
    python3 benches/full/lifecycle.py "$out" --engines rustfs --round "$trial" "$@"
    python3 benches/full/lifecycle.py "$out" --engines rustfs --suites uploads --round "$trial"
}
run_upload_suite before 3
run_upload_suite before 4 --idle
run_upload_suite after 1
run_upload_suite after 2 --idle
python3 benches/full/lifecycle.py "$out" --engines oxigraph --suites uploads --round 1
python3 benches/full/lifecycle.py "$out" --engines oxigraph --suites uploads --round 2
python3 benches/full/upload_report.py "$out" "$out/report"
```

To compare fixed parser windows, use the streaming build with
`let window = text;` in `PreparedUpload::sparql` in place of the newline
heuristic. Run trials 1 and 2 for this build in a separate directory.
Copy their RustFS JSONL files including the idle sample into
`$out/plain/` before generating the report. To recheck the archived
measurements without starting servers or accessing original RDF documents,
run `python3 benches/full/upload_report.py evidence/http-stream "$out/verified"`.
