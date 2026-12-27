# HTTP SELECT on the current s3graph reader

Measured on December 27, 2026 on the same Apple M3, 16 GiB, macOS 15.5.
Only s3graph with an isolated loopback HTTPS RustFS 1.1.0 was run again.
The [original measurements](../http-full/README.md) used s3graph
`bc7599d` with RustFS, PyOxigraph 0.5.14 and Blazegraph 2.1.6-SNAPSHOT.
Both peer databases used local files. These are end-to-end deployments
with different storage costs. The host was shared with other work
and the engines were measured at different times.

## Repeated reads

Each series used one client, a fresh load, a restart of s3graph, one first
pass and three repeated passes in the original order. Each pass sums HTTP
time through the final byte across the whole query suite. Checking the
result body and polling metrics fall outside the timer. The first pass
keeps the RustFS process and OS cache. We take the median of the three
repeated passes per series, then the median across three fresh series.
Historical columns use the original single series. Lower is better. The
percentage compares the new and historical s3graph deployments.

| Suite | Current ms | Old ms | Change | Oxigraph ms | Blazegraph ms | Current vs Oxigraph | Current vs Blazegraph |
|---|---:|---:|---:|---:|---:|---:|---:|
| DKG agents | 1,269.03 | 1,966.31 | -35.5% | 725.77 | 282.10 | 1.75× | 4.50× |
| LUBM 1 | 659.88 | 915.37 | -27.9% | 149.02 | 247.24 | 4.43× | 2.67× |
| LUBM 10 | 2,435.56 | 2,109.39 | +15.5% | 1,239.66 | 494.59 | 1.96× | 4.92× |

### Variation across fresh loads

All three series used the archived HTTP driver. The current native Rust
driver ran once separately with the same server binary and input digests.
It also supplied the new disk measurement. Neither its timings nor any
first-pass timings enter the repeated-read comparison above. No samples
were discarded. Other processes on this host included compilation and
CPU-intensive Node workloads during the measurements. Differences across
runs cannot be attributed solely to the driver or the database.

| Suite | Series 1 ms | Series 2 ms | Series 3 ms | Native control ms | First pass, median ms |
|---|---:|---:|---:|---:|---:|
| DKG agents | 1,269.03 | 2,050.14 | 1,226.14 | 1,227.27 | 1,862.26 |
| LUBM 1 | 649.87 | 859.12 | 659.88 | 696.63 | 703.76 |
| LUBM 10 | 2,435.56 | 4,070.50 | 1,856.54 | 1,896.23 | 2,325.38 |

## Resource use

RSS adds the individual process peaks sampled every 50 ms. They can occur
at different times. CPU adds server user and system time. Both include the
object store and exclude the client. Disk is allocated space after reopening
and closing the reader, including the complete temporary storage directory.
The [old resource measurements](../http-full/RESOURCES.md) likewise used
a separate disk run. GETs count actual S3 requests during query execution.

| Suite | Metric | Current | Old | Change | Oxigraph | Blazegraph |
|---|---|---:|---:|---:|---:|---:|
| DKG agents | Peak RSS MiB | 212.67 | 360.91 | -41.1% | 245.34 | 389.30 |
| DKG agents | CPU s | 1.213 | 1.939 | -37.4% | 0.723 | 1.394 |
| DKG agents | Disk MiB | 17.41 | 16.99 | +2.5% | 83.75 | 82.64 |
| DKG agents | S3 GETs | 400 | 567 | -29.5% | — | — |
| LUBM 1 | Peak RSS MiB | 174.05 | 168.22 | +3.5% | 48.06 | 270.84 |
| LUBM 1 | CPU s | 0.221 | 0.269 | -17.8% | 0.147 | 0.858 |
| LUBM 1 | Disk MiB | 10.65 | 10.58 | +0.7% | 22.65 | 27.36 |
| LUBM 1 | S3 GETs | 162 | 162 | +0.0% | — | — |
| LUBM 10 | Peak RSS MiB | 235.98 | 289.94 | -18.6% | 181.70 | 508.97 |
| LUBM 10 | CPU s | 1.873 | 1.529 | +22.5% | 1.239 | 2.219 |
| LUBM 10 | Disk MiB | 39.52 | 38.61 | +2.4% | 274.05 | 391.34 |
| LUBM 10 | S3 GETs | 1,525 | 1,499 | +1.7% | — | — |

The median process peaks below are calculated separately. Their sum
may differ from the median combined RSS above.

| Suite | s3graph now, MiB | s3graph before, MiB | RustFS now, MiB | RustFS before, MiB |
|---|---:|---:|---:|---:|
| DKG agents | 68.58 | 216.23 | 139.13 | 146.83 |
| LUBM 1 | 19.38 | 17.92 | 154.33 | 150.30 |
| LUBM 10 | 88.72 | 147.77 | 134.02 | 142.17 |

The DKG count now records an indexed count and one GET instead of 168.
The other three queries have unchanged request counts. LUBM 1 has the same
GET total. On LUBM 10, Q6 (99,566 students) and Q14 (75,547 undergraduates)
account for all 26 additional GETs, 13 apiece. This compares whole builds
and does not isolate Bloom routing or any one optimization.

## Verification

The DKG load replays 133 inserts and three deletes. The full query returns
203,882 distinct triples in the selected named graph. LUBM 1 and 10 load
173,606 and 2,160,529 triples respectively. All 32 queries in each of four
passes across three series and the separate native control matched all
three archives. This covers 512 new responses. Verification compares row
counts and SHA-256 digests of sorted RDF bindings, preserving multiplicity.
The separate full-store count also returned 2,160,529 for LUBM 10. This
previously failed on old s3graph and is excluded from every timed pass.
All 12 temporary stores reported zero remaining objects after cleanup.

[Summary and per-query medians](summary.json) use milliseconds, MiB and
CPU seconds. `arms.current` is the new measurement and `arms.rustfs` is
the archived build. The compressed JSONL files contain times in microseconds
and sizes in bytes. They contain no source RDF or request bodies.

| Suite | Series 1 | Series 2 | Series 3 | Native |
|---|---|---|---|---|
| DKG agents | [trial1](trial1-agents.jsonl.gz) | [trial2](trial2-agents.jsonl.gz) | [trial3](trial3-agents.jsonl.gz) | [native](native-agents.jsonl.gz) |
| LUBM 1 | [trial1](trial1-lubm1.jsonl.gz) | [trial2](trial2-lubm1.jsonl.gz) | [trial3](trial3-lubm1.jsonl.gz) | [native](native-lubm1.jsonl.gz) |
| LUBM 10 | [trial1](trial1-lubm10.jsonl.gz) | [trial2](trial2-lubm10.jsonl.gz) | [trial3](trial3-lubm10.jsonl.gz) | [native](native-lubm10.jsonl.gz) |

## Reproduction

The measured release binary was built from the local working tree based on
`26e8d03e413886adb98df894f5d94f706897f0d5`, including uncommitted reader and
writer changes. Checking out that commit alone does not reproduce the binary.

| Component | SHA-256 |
|---|---|
| s3graph | `004301c61178278359ff54f9389f1177da0c93e394888fe6c7c03d4c471ca573` |
| bench-run | `c9cc9acd83cdc91b9d24f92124a11ac356f972c901dae729dfc0da5946d2b6a8` |
| RustFS 1.1.0 macOS arm64 | `279aaef07730a454d127480e1718ba1bd358a92a3e561c9f28aa2066925eba7b` |

Use the [archived driver and dependency versions](https://github.com/lupuszr/s3graph/tree/a2afee0c694e697ceb9a9a7bcfc60bcef9291028/benches/full)
for a like-for-like comparison. Its Python client uses PyOxigraph to parse
responses after timing. No peer database is started. The DKG requests are
local inputs and are not included. Set `INPUTS` to their absolute directory,
`LUBM` to the pinned fixture root with the `ten` subdirectory, and `RUSTFS`
to the absolute path of the pinned executable. Input digests are in the
summary. Run from the project root.

```sh
set -eu
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --release --bin s3graph
cargo build --locked --release --manifest-path benches/native/Cargo.toml --bin bench-run
scratch=$(mktemp -d)
git archive a2afee0c694e697ceb9a9a7bcfc60bcef9291028 benches | tar -x -C "$scratch"
for i in 1 2 3; do
  dir="$scratch/series$i"
  mkdir "$dir"
  cp "$RUSTFS" "$dir/rustfs"
  ln -s "$INPUTS" "$dir/inputs"
  for suite in reads lubm; do
    python3 "$scratch/benches/full/run.py" "$dir" "$suite" --engines rustfs --rounds 3 --lubm "$LUBM"
  done
  rm "$dir/rustfs"
done
```

For the [native control](../../benches/native/README.md) run the commands
below with the same inputs. The driver records disk size and HTTP samples
in the same file. Its HTTP figures use the request timer only.

```sh
set -- --engines rustfs --rustfs "$RUSTFS" --s3graph "$CARGO_TARGET_DIR/release/s3graph" \
  --clients 1 --groups 8 --rounds 1 --profiles default --warm 3
runner="$CARGO_TARGET_DIR/release/bench-run"
"$runner" run agents "$scratch/agents.jsonl" "$@" --inputs "$INPUTS"
"$runner" run lubm "$scratch/lubm1.jsonl" "$@" --lubm "$LUBM"
"$runner" run lubm "$scratch/lubm10.jsonl" "$@" --lubm "$LUBM/ten"
```
