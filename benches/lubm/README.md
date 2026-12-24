# Reproduce the local LUBM experiment

For the new paired planner controls see [HYPERGRAPH.md](../../HYPERGRAPH.md).
An unqualified `sg-lubm` run now uses the same planner as the CLI.
In `planner_matrix.py`, use `--engines default hypergraph` to compare
that choice with explicit Hypergraph. The historical `s3graph` arm
explicitly requests the legacy Adaptive policy to preserve the controls
and open accounting of the earlier planner studies.
The [cycle comparison](../../evidence/hypergraph/cycles/README.md) includes
all 14 queries on two local S3 stores and disk. Its [audit](cycle_report.py)
checks paired runs against the independent reference. Use `--oxigraph`
and `--blazegraph` in `planner_matrix.py` for local embedded controls.
The diagnostic `sg-lubm --planner hypergraph --s3-cost --stream` uses
local files with the remote cost model. Only `--s3` uses a real server.
The [five-arm study](../../evidence/hypergraph/feedback/README.md) includes
the reproduction commands and [audit](feedback_report.py) for the base,
value estimates, runtime switching, both and Adaptive. Rebuild snapshots
to collect the optional bound-value hints.
The [earlier default planner comparison](../../evidence/hypergraph/defaults/README.md)
includes verification and replay commands for [default_report.py](default_report.py).
Use [sections.py](sections.py) with a generated LUBM workspace to reproduce
the [multi-dictionary study](../../evidence/hypergraph/translation/README.md).

This is a separate Cargo workspace. It uses the s3graph
library and the native Oxigraph API in separate release binaries.
Building each binary separately prevents Cargo feature unification
from enabling lateral joins in the hash control via Oxigraph.
The Java driver embeds Blazegraph. Python generates the shared input,
computes reference answers and controls processes outside the query timers.
The main crate has no dependency on this harness.

## Prerequisites

Use the [UBA generator](https://github.com/nandana/LUBM-UBA/tree/05c3f3a30b8d1872faad8a40e29b8e81daa15894)
and [SPARQL files](https://github.com/sparq-org/sparq/tree/672aa2790faf36c210160c90de8afb63de3f1b5b/bench/lubm)
at the revisions below. Have Rust 1.93, OpenJDK 21, clang with libclang,
pkg-config and RocksDB 10.9.1 available. Set LIBCLANG_PATH if needed.
Run from the repository root on a quiet host. Use a fresh directory.
The sample commands use a Python 3.9 environment. Keep Python assertions
enabled because they check the inputs and outcomes.

```sh
set -eu
export HARNESS="$PWD/benches/lubm"
export CARGO_TARGET_DIR="$PWD/target"
mkdir -p work
mkdir work/lubm-replay
cd work/lubm-replay
export UBA="$PWD/uba" SPARQ_SUITE="$PWD/sparq" BLAZE_JAR="$PWD/blazegraph.jar"
git clone https://github.com/nandana/LUBM-UBA.git "$UBA"
git -C "$UBA" checkout --detach 05c3f3a30b8d1872faad8a40e29b8e81daa15894
git clone --filter=blob:none --sparse https://github.com/sparq-org/sparq.git "$SPARQ_SUITE"
git -C "$SPARQ_SUITE" sparse-checkout set bench/lubm
git -C "$SPARQ_SUITE" checkout --detach 672aa2790faf36c210160c90de8afb63de3f1b5b
curl -fL https://github.com/blazegraph/database/releases/download/BLAZEGRAPH_2_1_6_RC/blazegraph.jar -o "$BLAZE_JAR"
python3 -m venv env
export PYTHON="$PWD/env/bin/python"
"$PYTHON" -m pip install -r "$HARNESS/requirements.txt"
sh "$HARNESS/generate.sh"
"$PYTHON" -B "$HARNESS/reference.py"
cmp input.json "$HARNESS/../../evidence/lubm/input.json"
cmp answers.json "$HARNESS/../../evidence/lubm/answers.json"
sh "$HARNESS/build.sh"
sh "$HARNESS/plans.sh" --all
"$PYTHON" -B "$HARNESS/choices.py"
```

### Ten universities

To reproduce LUBM(10) in a separate empty workspace, use the same
prerequisites and exports above, then run the following commands after
installing the requirements. Use a fresh process for each tool.

```sh
UNIVERSITIES=10 sh "$HARNESS/generate.sh"
"$PYTHON" -B "$HARNESS/reference.py"
sh "$HARNESS/build.sh"
sh "$HARNESS/plans.sh" --all
"$PYTHON" -B "$HARNESS/choices.py"
```

Ten universities share one globally materialized default graph, with
index and seed zero. The pinned source supplies published counts only
for one university. At scale ten, SQLite recomputes every reference from
the generated graph. Q6 and Q14 now run with the default reader settings.
The harness applies no SELECT row override. The comparison still collects
the result in each worker before JSON serialization and retains the 256 MiB
worker RSS check. The [streaming CLI checks](../../evidence/streaming-read.json)
independently verify both answers.

### Inputs and validation

By default the generator creates one university, index and seed zero. OWL RL
materialization runs once outside the tests. The reader uses a single
default graph. Each query is passed through as a file without rewriting.
The reference checker supports this fixed set of basic graph patterns
only. It generates SQL joins over a table with unique RDF triples and
compares the projected column names and sorted binding rows, including
duplicates, using SHA-256. Results stay in the local workspace. The
[recorded evidence](../../evidence/lubm/) contains counts and digests.

Each individual worker has a 256 MiB RSS budget and a 120 second deadline.
If a worker fails, its record remains in the JSONL file, its output is
saved for diagnosis and the matrix continues. The report rejects incomplete
or incorrect matrices. Generation, loading, the supervisor and the
independent SQLite check are outside these limits.

## Compare join plans

`plans.sh --all` rotates five configurations across five trials. The
s3graph Adaptive control and the static lateral control use the same binary.
The benchmark-only `--static` argument sends eligible queries to spareval.
A separate build without default features supplies the static hash control.
All three share one snapshot. The other two configurations use Oxigraph
and Blazegraph. Each trial includes isolated pairs and two full passes on
a shared reader. `report.py --plans` checks the matrix and writes
`summary.json` from `runs.jsonl`. The original three-engine and two-control
procedures remain available via `run.py`, `plans.sh` and `report.py`
without arguments. The normal reader now uses adaptive joins.

The optional `choices.py` diagnostic uses a release test binary with a
test-only join override. It checks all operator combinations for the
reachable decisions in the same pattern order. The measured run uses
one open reader per query, a warm-up for each combination, then five
seeded shuffles. All rows must match the independent reference. The
checker verifies the default plan against the main matrix and requires
zero extra reads after warm-up at scale one. A large join can see
multiple input batches. Each forced plan uses one fixed choice per
step across those batches. The automatic planner can decide differently
per batch, recorded as M for that step. The 256 MiB watchdog covers
the test process with a deadline of 600 seconds per university for the
entire enumeration. Compilation
is outside both limits. It creates `choices.jsonl` and
`choices-summary.json` in a fresh workspace.

## Call tracing

Run separately, after timing. The tracing adapter wraps the reader at the
spareval dataset boundary and counts complete bound keys on the default
graph. It checks that the resulting multiset matches the normal reader.
The timers inside the wrapper include instrumentation overhead.

```sh
sh "$HARNESS/trace.sh"
```

Compare the `explain.plan` trees in `trace-default.jsonl` and
`trace-hash.jsonl`. A pattern count is a call to the reader, even
when that call yields no rows. A plan node can receive thousands
of calls or never execute if an earlier branch is empty.
