# WDBench integration tests

The [WDBench sample workflow](.github/workflows/wdbench.yml) runs on pull
requests, pushes to `main` and `test/wdbench-*`, and manual dispatch. Both
default and minimal builds parse **2,658** SPARQL queries and execute **22**
of them on the first **100,000** N-Triples records. This is a deterministic
correctness test. The prefix is biased toward low-numbered entities and the
queries were selected for coverage. Its timings do not estimate full-dump performance.

## Run the sample

Run from the repository root with Rust 1.93, Bash and curl. The Rust tests
are ignored by ordinary offline Cargo runs. CI invokes the sample explicitly.

```sh
bash tests/wdbench/fetch.sh
cargo test --locked --test wdbench wdbench_sample -- --ignored --exact --nocapture
cargo test --locked --no-default-features --test wdbench wdbench_sample -- --ignored --exact --nocapture
```

The fetcher requests only bytes 0–1,048,575 of the compressed archive,
requires HTTP 206 and limits each transfer to 1 MiB. The Rust loader checks
SHA-256 for each query file, the compressed prefix and the first 11,727,129
decoded bytes. The latter end on record 100,000. It builds two local default
graph segments and reopens the saved catalog through the s3graph reader.
The sample contains 99,690 distinct triples.

[Expected answers](tests/wdbench/sample.json) use the upstream family and
one-based query ID. Each pattern is wrapped in `SELECT * WHERE { … }`.
The sample uses no LIMIT or DISTINCT. It covers single patterns, star and
chain joins, empty results, OPTIONAL with unbound variables, paths and joins
with paths (C2RPQs). For example, `paths/311` reaches five entities including
four beyond the first edge. `paths/317` and `paths/625` test the multiplicity
of [alternative paths](https://www.w3.org/TR/sparql11-query/#defn_evalPP_alternative).

RDFLib 7.6.0 independently evaluated each complete result on the same
N-Triples. The reference contains the row count and SHA-256 of the projected
variable names in lexical order followed by sorted binding rows. Each line
is one compact UTF-8 JSON array ending in LF. Cells are RDF term strings or
JSON null. Duplicate rows remain in the hash. Any mismatch fails the test.
To audit the reference in a separate environment with `rdflib==7.6.0`:

```sh
python3 tests/wdbench/reference.py sample > target/independent.json
diff -u tests/wdbench/sample.json target/independent.json
```

RDFLib may warn about ancient dates outside its Python date range. Literal
normalization is disabled and those dates are not projected here. Neither
Python nor a live query service is needed to run the sample.

## Optional isolated runner

Only an owner push to `lupuszr/s3graph` on `test/wdbench-ci` with
`[wdbench-vm]` in the head commit message requests a third sample job.
Review that commit and queue the job before registering a disposable Linux
runner with Rust 1.93.0 and the single label `wdbench-<full commit SHA>`.
Use `--ephemeral --no-default-labels`. A label routes jobs but does not
control access. Isolate the VM from private networks and credentials, check
the event and SHA independently on the runner, and restore a clean image
after every job. Pull requests use GitHub-hosted workers only.

## Full dataset and all query families

Use a dedicated machine with large local scratch space. The published dump
is 9,153,289,264 compressed bytes. The [paper](https://iswc2022.semanticweb.org/wp-content/uploads/2022/11/978-3-031-19433-7_41.pdf)
reports 1,257,169,959 triples and a 128 GB RAM host. A [standard public Linux
runner](https://docs.github.com/en/actions/reference/runners/github-hosted-runners#standard-github-hosted-runners-for-public-repositories)
advertises 16 GB RAM and 14 GB SSD. The [first full index build](https://github.com/lupuszr/s3graph/actions/runs/51843952838/job/160280939571)
produced 18.62 GiB of segment files in 16,015.5 seconds. Its query phase
was interrupted after 1,250 results. Provision ample scratch separately from
the archive and check available disk and RAM before starting. There is no
automatic full download.

### Follow a full run in GitHub Actions

The separate [WDBench full workflow](.github/workflows/wdbench-full.yml)
starts the release test directly on an isolated Linux runner. Only an owner
push to `lupuszr/s3graph` on `test/wdbench-ci` with `[wdbench-full]` or `[wdbench-reuse]` in
the head commit message requests this job. Use the same single-use runner
and SHA approval procedure as above. Authorize only the `full` job of
`wdbench-full.yml` for that commit. Never authorize a pull request.

Mount a dedicated filesystem at `/mnt/wdbench`. Give the worker read-only
access to the archive at `data/wikidata.nt.bz2` and a private writable
`actions/` directory on that filesystem for Cargo, temporary files and logs.
The runner needs Rust 1.93.0, Python 3, GNU time, Bash and curl. Do not run
another benchmark on the same VM. The job checks the input size, derives
and verifies the counts, builds the test, then verifies the archive MD5
before indexing in `[wdbench-full]` mode.

Use `[wdbench-reuse]` for a query-only rerun on a runner with the saved
index mounted read-only at `/mnt/wdbench/index-34816081-v1`. This mode takes
precedence if both markers are present. It verifies the index and runs all
queries from the beginning with an empty reader cache. It fails on a missing
or changed file and never falls back to a rebuild. The test recomputes the
SHA-256 of the ordered manifest from the [original build](https://github.com/lupuszr/s3graph/commit/9427d74dd0adf2ecb2b7423c830b80c5a18fda0f)
using the equivalent of `sha256sum *.bin catalog.z pin.json sizes.json | sha256sum`
for the 629 numbered segments and three metadata files. The saved index
survives job cancellation. A rerun measures verification and query time
separately and does not include the original build time.

Open **WDBench full** in Actions, select **Wikidata full**, then expand
**Verify or build the index and run all 2,658 queries**. Each completed segment build reports
input rows, elapsed time, stored bytes and peak RSS. Query IDs appear as
they start, followed by timings, logical I/O and count checks. Each completed
query also prints cumulative counts of matches, unchecked queries, mismatches
and errors, including decode and I/O budget failures. The job fails
on a nonzero test exit or incomplete totals. The summary distinguishes
matched counts from unchecked queries. The raw log remains in
`actions/run-<run ID>-<attempt>/full.log` on the runner.

### Run directly on a large machine

On the large machine only, download [Figshare file 34816081](https://ndownloader.figshare.com/files/34816081)
to a new path. Set `WDBENCH_DUMP` to its absolute path and `TMPDIR` to
the scratch directory. The following commands also fetch the small inputs
and derive a local count reference from the upstream workbooks using the
Python 3 standard library.

```bash
set -eo pipefail
df -h "$TMPDIR"
free -h
bash tests/wdbench/fetch.sh
python3 tests/wdbench/reference.py full-counts > target/wdbench/full-counts.json
cargo test --locked --release --test wdbench wdbench_full -- --ignored --exact --nocapture \
    | tee target/wdbench/full.log
```

For the same query-only run locally, set `WDBENCH_INDEX` to the directory
containing the pinned index before running Cargo. This overrides `WDBENCH_DUMP`.
Unset `WDBENCH_INDEX` to build a fresh temporary index.

The full build checks the archive length and published MD5. Row 28,068,467
contains an object IRI with two fragment separators. Only the verified full
archive uses the parser's lenient mode, which skips some RDF validation and
preserves the original IRI spelling. The sample remains strict. Parse errors
still fail the run and all 1,257,169,959 input rows are required.
The test parses one continuous bzip2 stream into 629 segments of up to two million input rows, then
runs all 280 single BGPs, 681 multiple BGPs, 660 paths, 498 OPTIONALs and
539 C2RPQs. The temporary index is removed when the test returns. As in
[the upstream runner](https://github.com/MillenniumDB/WDBench/blob/6767ee2612ad0cde510c3e2791f4ad7acf7794ab/Execution/benchmark.py),
it streams `SELECT *` with `LIMIT 100000`. For 2,082 IDs, at least two of
Blazegraph, Jena and Virtuoso reported success and all successful counts
agree. The Rust test checks the derived file digest and those counts. It
reports the other 576 IDs as unchecked when execution succeeds. Count
agreement at the limit cannot establish binding equality or total cardinality.
Query errors and disagreements fail the test after the remaining queries run.

Only the full test raises the [per-query reader limit](src/reader.rs) from
128 MiB to 1,024 MiB of cumulative range reads. This does not allocate a
1 GiB cache. The sample and other readers retain the default range limit.
All readers allow 4 GiB of cumulative decoded bytes per budget interval.
The 32,768 read limit and 180-second elapsed check on reads still apply.
The elapsed check cannot interrupt computation between reads.
Expensive queries can exhaust these budgets. The test does not implement the paper's
60-second server restart protocol. Use an external job timeout.

## Reading the output

JSON lines report index construction time, stored object and catalog bytes,
per-query wall time through result consumption, and reader range counts and
bytes. Query timing excludes sample comparison. Reader counters reset between
queries while caches stay warm. Local range bytes exclude catalog open and
are logical I/O, not OS disk traffic or S3 GETs. Peak RSS is the process
high-water mark including input preparation on Linux and macOS. Timings and
resource measurements are observations without pass thresholds.

## Sources and terms

- Angles et al., [WDBench](https://github.com/MillenniumDB/WDBench/tree/6767ee2612ad0cde510c3e2791f4ad7acf7794ab),
  ISWC 2022. The pinned tree has no explicit repository license.
- [Wikidata Truthy direct properties](https://doi.org/10.6084/m9.figshare.19599589.v1),
  based on the 2021-06-23 snapshot. The [file metadata](https://api.figshare.com/v2/articles/19599589)
  lists no separate license. Wikidata publishes [structured data under CC0](https://www.wikidata.org/wiki/Wikidata:Database_download#License).

Only our test code, identifiers, checksums and derived sample expectations
are committed. Query text, upstream programs, result workbooks and dump bytes
stay outside the repository. Check upstream terms before redistributing them.
