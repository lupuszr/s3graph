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
