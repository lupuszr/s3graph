# Jurij bench

The required GitHub Actions job compares the proposed s3graph server with the
base server on the same Linux runner. It measures HTTP reads on local disk.
No S3 credentials, external datasets or model downloads are needed. It covers
the cost of named-graph selection, reading and caching. S3 latency and the
number of concurrent network requests require separate measurements.

## Workload

The public fixture is synthetic. Only aggregate sizes and query shapes come
from a private workload. The generator creates 305,875,897 bytes of N-Quads,
732,253 records, 16,404 named graphs and six default graph records. Four HTTP
uploads contain 200,000 / 200,000 / 200,000 / 132,253 records. Each binary
builds its own fresh database. Before timing, the runner checks the complete
histogram of graph sizes and the default graph count. The generated terms,
their ordering, compression ratio and physical range counts can differ from
the private fixture. Treat these measurements as relative regression tests.

| SELECT case | Request bytes | Expected rows | Shape |
|---|---:|---:|---|
| short | 323 | 1,898 | Variable graph, graph and subject IRI prefix filters |
| explicit | 6,402,013 | 1,898 | DISTINCT with an explicit dataset and VALUES |
| detail | 6,403,356 | 1 | Fixed subject, mandatory and optional properties |

Both large requests include 14,650 FROM and 14,650 FROM NAMED clauses
and a VALUES list of the same names. The lists have different projections.
An extra matching record outside the requested graphs and lookalike records
inside check scope and filtering. A generated multiset oracle checks every
projected column, bound RDF term and duplicate, ignoring row order.

## Reading a check

Each query runs in seven pairs with alternating server order. Each side starts
a fresh process and issues a first request followed by an immediate repeat.
The OS page cache can stay warm. Timing covers the full request and response,
excluding startup, upload, validation and metrics requests. RSS samples cover
the server at request boundaries and every 10 ms. Short peaks can be missed.
The Actions summary shows medians. The last step logs individual samples.

| Check | Failure condition |
|---|---|
| HTTP, inventory, bindings | Any error, timeout or mismatch |
| Elapsed time | Increase over 20% and over 5 ms |
| Peak RSS | Increase over 15% and over 8 MiB |
| RDF range reads, total storage bytes read | Any pair increases by more than 10%, including a change from zero to positive |
| Allocated database size after load | Increase over 10% |

For time and RSS, both the medians and at least five out of seven paired
observations must exceed the thresholds for the same query and phase.
Each phase is independent. Faster queries cannot offset a regression in
another case. Disk size is measured once per store. These thresholds allow
runner variation. Small regressions can accumulate across multiple changes.

## Reproduce locally

Use two trusted release binaries and a new output file. From the repository root run

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked --manifest-path benches/native/Cargo.toml --bin bench-run
target/release/bench-run jurij --base /path/to/base/s3graph \
  --candidate /path/to/candidate/s3graph --samples samples.jsonl
```

To test the gate itself, compare one executable with itself, then use a
build from before prepared catalog reuse as the candidate. Exit status is
nonzero on failure. The runner removes its temporary stores after each run.

For a local replay only, pass `--private-input /path/to/unpacked-folder`.
It expects `store.nq.gz` and the three corresponding files under `questions/`.
This mode compares both builds against the first base response for each
query and checks the known counts. Keep inputs outside version control.
It is disabled when the CI environment variable is present.

## Default server replay

The default server enables the 64 MiB parsed query budget, IBF directory
reuse, direct SELECT JSON encoding and TCP_NODELAY. The dictionary root
cache stays off. The table compares these defaults against `f221547` on the
original private requests using that commit's two-build runner. The runner
used persistent HTTP connections on local disk in a Linux ARM64 VM on an
Apple M3. Each entry is the median of seven runs, baseline → candidate.

| Request | First ms | Repeat ms | Repeat server RSS MiB |
|---|---:|---:|---:|
| Short list | 163.42 → 126.44 | 67.53 → 21.73 | 67.68 → 67.92 |
| Explicit list | 224.63 → 190.61 | 117.25 → 37.90 | 108.16 → 117.21 |
| Detail | 167.78 → 121.97 | 107.76 → 24.20 | 79.60 → 88.86 |

All 84 responses matched. Both builds read zero RDF ranges and 96 metadata
bytes on each repeat. Allocated database size was 95.16 MiB in both builds.
The host also ran tests during this local replay. Transport effects depend
on connection reuse, the TCP stack and proxies.

## Read reuse matrix

Use `--reuse-matrix` for a separate comparison of four
[HTTP read options](../../HTTP.md#reusing-query-work). Both binaries must
read the baseline store format. Build the runner from the candidate source.

```sh
target/release/bench-run jurij --base /path/to/base/s3graph \
  --candidate /path/to/candidate/s3graph --reuse-matrix --samples reuse.jsonl
```

The optional `--private-input` argument works here too. The default
two-build CI gate is unchanged. The matrix measures the read path only.
It imports and verifies one local store with the baseline, then uses that
same layout for every arm. The candidate explicitly disables TCP_NODELAY
and turns off all matrix options except those listed for that arm. This
preserves the original experiment against the pre-change baseline. The
ordinary two-build gate uses each server's actual defaults, including its
transport settings.

| Arm | Enabled options |
|---|---|
| baseline | Original binary with its defaults |
| query | `--query-cache-mib 64` |
| dictionary | `--dictionary-cache-mib 16` |
| ibf | `--verify-ibf-once` |
| json | `--fast-json` |
| all | All four candidate settings above |

Twelve rounds rotate through all six starting positions and reverse the
second cycle. Each query starts a new process for its first request and
immediate repeat. The runner validates all 432 responses, preserving
multiplicity. The JSONL starts with the allocated store size and settings.
Each subsequent record gives a case, round, arm and two observations with
elapsed milliseconds, sampled server RSS in MiB, RDF reads and storage bytes.
The printed percentage is the ratio of medians minus one. This mode has
no performance pass threshold. Inspect the raw paired observations and
background load before interpreting small differences.

### Private replay against f221547

Historical median repeat latency in ms for the original requests on an
Apple M3, before switching the server defaults.
The Linux column group uses the native runner on a four-vCPU ARM64 VM.
The MinIO group is a separate macOS HTTP replay with the same rotations
and an isolated local MinIO prefix through a TLS proxy with no added delay.
Compare arms within a group. Clients and connection reuse differ between
groups. The native client reuses its connection after reading metrics.
The macOS replay opens a connection per request.

| Arm | Linux short | Linux explicit | Linux detail | MinIO short | MinIO explicit | MinIO detail |
|---|---:|---:|---:|---:|---:|---:|
| baseline | 66.37 | 116.50 | 106.32 | 27.14 | 95.17 | 79.39 |
| query | 65.91 | 79.48 | 68.32 | 26.96 | 50.98 | 36.10 |
| dictionary | 67.54 | 115.94 | 106.51 | 27.42 | 97.34 | 81.59 |
| ibf | 64.99 | 114.08 | 103.39 | 25.92 | 94.32 | 80.62 |
| json | 62.03 | 112.95 | 105.79 | 23.30 | 91.94 | 79.16 |
| all | 61.81 | 78.39 | 66.98 | 22.16 | 48.61 | 34.54 |

All responses matched within each series. For the explicit repeat, the
median sampled peak server RSS rose from 108.1 to 130.6 MiB on Linux and
from 136.5 to 157.0 MiB on macOS with MinIO. The dictionary option alone
retained about 9.2 MiB of charged entries and hit 1,898 times per list
repeat without a consistent latency win. Parsed queries account for most
of the gain on the two large requests.

First-request time changed little on Linux (short 158.45 to 158.13 ms,
explicit 215.63 to 214.47 ms, detail 164.71 to 161.22 ms). On MinIO the
corresponding medians were 353.12 to 375.94, 436.82 to 433.98 and 170.92
to 168.32 ms. Concurrent compilation overlapped part of the MinIO run and
three first requests exceeded two seconds. All arms needed 857, 847 and
47 initial GETs respectively, then one 96-byte HEAD object read per repeat.
No transport tuning was enabled in the matrix.

## GitHub

PRs compare the merge result with their base SHA. Merge groups use their
base SHA. Pushes to main compare with the preceding commit. A push to a
`check/**` branch or a manual run compares with current main, allowing the
exact commit to be checked before a fast-forward. The base checkout supplies
the driver and thresholds. The initial installation uses the new driver
because v0.3.0 predates this benchmark. The candidate's gate tests run too.

The repository ruleset for main must require the GitHub Actions check
`Jurij bench` with no bypass actors. A failing workflow alone cannot
prevent a merge without that repository setting.
