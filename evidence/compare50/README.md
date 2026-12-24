# Live process memory on 50 HTTP workloads

[All cases](results.md) · [Metrics and store inventories](summary.json) ·
[Reproduction](../../benches/full/README.md#live-process-comparison-with-oxigraph)

The main question was how much memory survives an update when the same
application immediately serves reads. With 136 DKG updates and eight clients,
s3graph plus RustFS peaked at 292 MiB on average and took 5.96 seconds.
Oxigraph peaked at 1,627 MiB and took 24.04 seconds. The order changed for
small workloads and after reopening the databases.

## Workload mix

A win means a strictly lower mean across the two trials. Each trial
individually also gave 33 lower RSS peaks and 12 faster cases for the
combined s3graph deployment. A difference of a few milliseconds can be
noise, especially with small requests.

| Subset | Cases | Lower RSS including RustFS | Lower macOS footprint | Faster HTTP |
|---|---:|---:|---:|---:|
| DKG replay and reads | 10 | 10 | 10 | 7 |
| LUBM import and queries | 15 | 15 | 15 | 2 |
| DKG payload sizes | 10 | 8 | 7 | 3 |
| Small synthetic graph | 15 | 0 | 0 | 0 |
| Total | 50 | 33 | 32 | 12 |

The s3graph process alone had lower peak RSS in 50 cases. It uses a
separate storage process. Comparing the whole deployment includes
117–125 MiB of RustFS RSS already present before the first request.
This fixed cost is most visible on small graphs. Do not extrapolate
savings for shared remote storage without measuring that deployment.

At eight simultaneous graph counts after the DKG replay, additional
peak RSS above the start of the request wave averaged about 5 MiB for
s3graph plus RustFS and under 1 MiB for Oxigraph. The high absolute
RSS mainly reflects the state left by earlier operations. The same
applies to LUBM Q8, with roughly 2 MiB of incremental RSS on either side.

The largest application-only peaks for s3graph were the LUBM import
(269 MiB) and the 50.58 MB INSERT and export (239 and 238 MiB).
The [HTTP request parser](../../src/server/protocol.rs) currently gathers
the request body. The [membership writer](../../src/tx/membership.rs)
also constructs a serialized triple key and stages changes with a 32 MiB
logical target. Profile both allocations during ingestion before changing
the format. A streaming upload with disk-backed replay for retries is a
candidate for future testing. Its savings are unmeasured.

## Why a fresh reader looks different

| Request | s3graph + RustFS after writes, MiB | Oxigraph after writes, MiB | s3graph + RustFS reopened, MiB | Oxigraph reopened, MiB |
|---|---:|---:|---:|---:|
| Eight concurrent DKG graph counts | 296.9 | 1,390.7 | 188.4 | 37.0 |
| Full DKG export | 353.9 | 1,428.2 | 218.6 | 152.8 |
| LUBM 10 Q8 | 391.0 | 964.8 | 201.5 | 89.2 |

The same count returned 203,882 on every request. The previous
[read-only experiment](../memory-read/README.md) restarted the application
after loading. Both this sequence and the fresh-reader sequence are useful.
For a node that serves traffic after ingestion, the peak across the whole
process lifetime and the amount remaining between requests matter.

In the second round the DKG application waited 30 seconds after the last
query, without further HTTP calls. Oxigraph RSS dropped from 1,236 MiB at
one second to 921 MiB at 30 seconds. Combined s3graph and RustFS RSS changed
from 387 to 389 MiB. The corresponding 30-second macOS physical footprints
were about 1,383 and 140 MiB. These metrics account for memory differently.
This is evidence of memory remaining in the process after writes. It does
not distinguish live data, allocator retention, page residency and internal
storage caches. It cannot establish a leak.

## Experimental design

* s3graph commit `e7e9137`, release build, server defaults, RustFS 1.1.0
  over isolated loopback HTTPS. No raw RDF range cache override. The new
  defaults enable indexed counts, compact keys and 32 MiB of shared decoded
  data. The global workspace is disabled. Oxigraph uses the same local
  persistent PyOxigraph 0.5.14 HTTP adapter as the [HTTP suite](../http-full/README.md).
  It serializes a complete JSON result in the adapter. s3graph streams.
  This measures these deployments, including serialization.
* Two runs per engine and case on one Mac, reversing engine order on the
  second run. Mean of two measurements per case. The raw files retain both.
  No enforced RSS limit. Requests use persistent HTTP connections and read
  the full body. The HTTP client, reference validation and input generation
  run outside the measured server processes. Validation reads following
  writes are outside the timed section but can affect later cache state.
* Each round uses eight isolated stores per engine. Tests 1–10 share a
  DKG history. Tests 11–25 share an LUBM 10 import followed by all 14
  pinned queries. Tests 26–35 use five separate DKG insert/export pairs.
  Tests 36–50 share a deterministic synthetic graph with duplicate writes,
  partial overlap, independent simultaneous reads and writes, atomic
  replacements, joins and graph changes. The 50 cases are correlated within
  fixtures. A low RSS on 14 LUBM queries can reflect one smaller import.
  Counts of wins depend on workload mix.
* Only controls 102, 106 and 119 restart the application over the same data.
  RustFS stays running. The two DKG controls run in the same reopened
  process. The order of earlier requests and storage caches can affect costs.
  The second trial adds the 30-second pause before the DKG restart.
* Peak RSS and physical footprint are sampled at boundaries and approximately
  every 10 ms with macOS libproc. Combined values maximize the sum at
  each sampling point. Very short peaks can be missed. The idle sample is
  taken 250 ms after the response. CPU uses process user and system Mach
  ticks converted with the host timebase. Disk read and write counters can
  reflect delayed or background I/O. Storage inventory is allocated space
  after closing the HTTP application, including the full RustFS data tree.
* Binding digests retain multiplicity and ignore order. DKG export checks
  the pinned unique set. Each mutation has a readback, and results agree
  across engines and trials. Checking the selected results does not prove
  all possible concurrent orderings. Timing covers the whole operation,
  including the last HTTP response in each wave. One load case includes
  reading and hashing the pinned LUBM input. Database startup is excluded.

## Storage and verification

The full RustFS directory occupied 16.9 MiB after the DKG sequence versus
83.7 MiB for RocksDB, and 38.6 versus 276.7 MiB after LUBM. The small 804
triple store occupied 8.1 versus 1.1 MiB. Allocated bytes after closure and
bytes written during requests measure different things. None of these figures
measure replicated storage.

The main run and restart controls checked 312 individual answer digests
including mutation readbacks across 32 isolated databases. All matched.
Each RustFS fixture used a separate temporary loopback process and verified
its test prefix was empty after cleanup. Sample archives contain timings,
sizes, counters and answer hashes. The private DKG inputs remain local.

## Should the default decoded cache be smaller?

A separate LUBM 10 control reopened a fresh application for each cache size
and workload, keeping the same RustFS instance. Two trials used reverse
orders. All 264 requests matched the reference answers. On the serial repeat,
8 MiB saved 5.6 MiB of application RSS relative to 32 MiB. With eight Q8
readers the two caches were effectively tied at 229.4 and 228.4 MiB.
Disabling sharing increased RSS to 322.5 MiB. The shared cache reuses
decoded pages but the default raw cache is off, so all three repeats needed
2,536 GETs per wave. Keep the 32 MiB default for now. The stronger targets
for improving peak memory are large imports and the number of whole request
bodies buffered at once. The full results are in the final table of
[results.md](results.md).
