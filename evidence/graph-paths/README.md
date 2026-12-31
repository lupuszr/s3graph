# Fixed-length path execution on Linux ARM64

[Reproduce](../../benches/native/property/PATHS.md) · [Raw HTTP trials](trials.jsonl) · [Summary](summary.json) · [CLI plans](plans.jsonl) · [Implementation](../../HYPERGRAPH.md#fixed-length-paths)

The synthetic graph branches at one root into disjoint chains of length
20. Every endpoint at the chosen depth is a distinct IRI. Every edge
has the same predicate. The client verifies the full sorted multiset of
returned identifiers on every request, including the first at each depth.
The command-line diagnostics use independent stores.

```sparql
SELECT ?id WHERE {
  GRAPH <urn:edges> {
    <urn:v:1> <urn:follows>/<urn:follows>/<urn:follows>/<urn:follows>/<urn:follows> ?id
  }
}
```

55 fresh HTTP trials, 1,320 checked responses, 4,079,616 returned IDs. The CLI controls verified another 44,096 IDs.

The unmodified reference was built from commit
`88f24c19c9a5dae68e176e9dc269468546c69a9c`. The ablation binary includes
only the path changes on that base. Each trial uses a fresh database, a
single load, a server restart and six consecutive HTTP reads per depth in
order 1, 5, 10, 20. The 90 s deadline applies to each query. The first
request at a depth can reuse cache entries from earlier depths. Only
depth one starts immediately after restart.

Linux ARM64, 4 vCPUs, 3 GiB RAM, RustFS 1.1.0 over local HTTPS or an
isolated disk directory. Both clients and servers ran inside one VM.
The host was shared. In particular, the first reference runs overlapped
host compilation, with visible variability on disk. Small percentage
differences and single-run rankings are inconclusive. The comparison
does not cover arbitrary graph topology or wide-area object storage.

A normalizes anonymous nodes. B records one-page statistics and packs
small counts. C estimates missing statistics. D processes all active
nodes together at each step. A+C+D uses the original writer format.
D runs before ordinary join planning, so the effects are not additive.

## 200,000 edges on RustFS

Median times in milliseconds. Load includes the whole insert sequence. Each repeated read is the median of the five calls after the first, then the median across trials. Speedup is for depth 20.

| Variant | Trials | Load | 1 hop | 5 hops | 10 hops | 20 hops | First at 20 | Speedup |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 1 | 3,898.14 | 22.39 | 4,453.40 | 9,726.70 | 17,863.15 | 21,347.25 | 1.00× |
| A | 1 | 2,194.81 | 15.76 | 3,491.48 | 7,950.58 | 18,428.29 | 18,745.78 | 0.97× |
| B | 1 | 1,935.03 | 27.91 | 622.24 | 3,256.37 | 20,574.83 | 20,871.42 | 0.87× |
| C | 1 | 2,637.44 | 20.39 | 3,529.54 | 9,182.90 | 22,060.34 | 21,597.66 | 0.81× |
| D | 3 | 2,162.30 | 16.84 | 66.50 | 75.03 | 81.39 | 77.89 | 219.46× |
| ABCD | 3 | 5,066.64 | 19.81 | 77.01 | 76.85 | 77.12 | 76.40 | 231.62× |
| ACD | 3 | 1,683.73 | 16.99 | 64.95 | 67.21 | 65.73 | 70.14 | 271.77× |

RSS is sampled during the 20-hop phase. Total RSS counts the database and RustFS together at the same instant. CPU covers all six 20-hop calls. I/O is the counter difference across all 24 queries, excluding loading and startup. Disk allocation includes filesystem rounding after shutdown.

| Variant | DB MiB | Total MiB | DB CPU ms | GET | RDF reads | RDF bytes | Storage bytes | Disk MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 34.65 | 231.68 | 111,070 | 673 | 400 | 2,327,523 | 3,316,563 | 11.38 |
| A | 34.38 | 233.56 | 112,080 | 673 | 400 | 2,327,523 | 3,316,563 | 11.38 |
| B | 240.53 | 437.79 | 123,050 | 673 | 400 | 2,327,523 | 3,316,563 | 11.38 |
| C | 34.62 | 231.21 | 131,790 | 673 | 400 | 2,327,523 | 3,316,563 | 11.51 |
| D | 63.44 | 256.44 | 550 | 673 | 400 | 2,327,523 | 3,316,563 | 11.51 |
| ABCD | 59.79 | 256.15 | 540 | 673 | 400 | 2,327,523 | 3,316,563 | 11.52 |
| ACD | 53.62 | 247.25 | 440 | 673 | 400 | 2,327,523 | 3,316,563 | 11.39 |

## 5,120 edges on RustFS

Median times in milliseconds. Load includes the whole insert sequence. Each repeated read is the median of the five calls after the first, then the median across trials. Speedup is for depth 20.

| Variant | Trials | Load | 1 hop | 5 hops | 10 hops | 20 hops | First at 20 | Speedup |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 3 | 126.26 | 2.90 | 12.39 | 23.09 | 52.94 | 45.52 | 1.00× |
| A | 3 | 65.94 | 1.54 | 9.24 | 19.70 | 41.88 | 41.77 | 1.26× |
| B | 3 | 74.88 | 1.65 | 14.02 | 28.93 | 61.08 | 59.72 | 0.87× |
| C | 3 | 403.29 | 2.07 | 18.76 | 24.29 | 44.12 | 46.51 | 1.20× |
| D | 3 | 68.47 | 2.21 | 2.40 | 2.94 | 2.64 | 3.17 | 20.04× |
| ABCD | 3 | 68.28 | 1.77 | 2.82 | 3.89 | 2.89 | 3.46 | 18.32× |
| ACD | 3 | 62.49 | 2.01 | 3.08 | 3.15 | 2.66 | 2.70 | 19.87× |

RSS is sampled during the 20-hop phase. Total RSS counts the database and RustFS together at the same instant. CPU covers all six 20-hop calls. I/O is the counter difference across all 24 queries, excluding loading and startup. Disk allocation includes filesystem rounding after shutdown.

| Variant | DB MiB | Total MiB | DB CPU ms | GET | RDF reads | RDF bytes | Storage bytes | Disk MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 20.25 | 206.62 | 330 | 83 | 5 | 55,385 | 84,830 | 8.31 |
| A | 20.12 | 207.00 | 250 | 83 | 5 | 55,385 | 84,830 | 8.31 |
| B | 21.72 | 209.13 | 380 | 83 | 5 | 55,385 | 84,830 | 8.31 |
| C | 20.25 | 206.62 | 280 | 83 | 5 | 55,385 | 84,830 | 8.31 |
| D | 19.39 | 204.48 | 20 | 83 | 5 | 55,385 | 84,830 | 8.31 |
| ABCD | 19.45 | 206.65 | 20 | 83 | 5 | 55,385 | 84,830 | 8.31 |
| ACD | 19.42 | 204.13 | 20 | 83 | 5 | 55,385 | 84,830 | 8.31 |

## 200,000 edges on disk

Median times in milliseconds. Load includes the whole insert sequence. Each repeated read is the median of the five calls after the first, then the median across trials. Speedup is for depth 20.

| Variant | Trials | Load | 1 hop | 5 hops | 10 hops | 20 hops | First at 20 | Speedup |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 1 | 3,241.79 | 16.15 | 3,664.20 | 10,108.00 | 33,470.68 | 24,080.60 | 1.00× |
| D | 1 | 4,364.63 | 15.80 | 63.13 | 62.01 | 64.66 | 71.96 | 517.67× |
| ABCD | 1 | 3,418.60 | 15.42 | 69.11 | 63.65 | 63.38 | 63.59 | 528.12× |

RSS is sampled during the 20-hop phase. Total RSS counts the database and RustFS together at the same instant. CPU covers all six 20-hop calls. I/O is the counter difference across all 24 queries, excluding loading and startup. Disk allocation includes filesystem rounding after shutdown.

| Variant | DB MiB | Total MiB | DB CPU ms | GET | RDF reads | RDF bytes | Storage bytes | Disk MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 26.15 | 26.15 | 205,280 | 0 | 400 | 2,327,523 | 3,161,807 | 4.86 |
| D | 39.36 | 39.36 | 440 | 0 | 400 | 2,327,523 | 3,161,807 | 4.86 |
| ABCD | 38.27 | 38.27 | 420 | 0 | 400 | 2,327,523 | 3,161,807 | 4.87 |

## 5,120 edges on disk

Median times in milliseconds. Load includes the whole insert sequence. Each repeated read is the median of the five calls after the first, then the median across trials. Speedup is for depth 20.

| Variant | Trials | Load | 1 hop | 5 hops | 10 hops | 20 hops | First at 20 | Speedup |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 3 | 127.86 | 1.38 | 9.71 | 20.66 | 43.00 | 42.66 | 1.00× |
| A | 3 | 57.72 | 1.37 | 8.40 | 17.92 | 40.19 | 40.90 | 1.07× |
| B | 3 | 64.67 | 1.95 | 14.98 | 32.52 | 72.99 | 69.54 | 0.59× |
| C | 3 | 92.15 | 1.15 | 8.55 | 20.09 | 42.16 | 48.18 | 1.02× |
| D | 3 | 171.75 | 1.34 | 2.64 | 2.28 | 2.18 | 2.38 | 19.73× |
| ABCD | 3 | 47.17 | 0.96 | 2.08 | 2.04 | 2.11 | 2.45 | 20.36× |

RSS is sampled during the 20-hop phase. Total RSS counts the database and RustFS together at the same instant. CPU covers all six 20-hop calls. I/O is the counter difference across all 24 queries, excluding loading and startup. Disk allocation includes filesystem rounding after shutdown.

| Variant | DB MiB | Total MiB | DB CPU ms | GET | RDF reads | RDF bytes | Storage bytes | Disk MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ORIGINAL | 16.12 | 16.12 | 270 | 0 | 5 | 55,385 | 78,274 | 0.11 |
| A | 15.88 | 15.88 | 270 | 0 | 5 | 55,385 | 78,274 | 0.11 |
| B | 17.44 | 17.44 | 460 | 0 | 5 | 55,385 | 78,274 | 0.11 |
| C | 15.88 | 15.88 | 290 | 0 | 5 | 55,385 | 78,274 | 0.11 |
| D | 15.20 | 15.20 | 30 | 0 | 5 | 55,385 | 78,274 | 0.11 |
| ABCD | 15.38 | 15.38 | 20 | 0 | 5 | 55,385 | 78,274 | 0.11 |

## What changed

The RustFS reference took 17,863.15 ms at 20 hops. With all four changes it took 77.12 ms. D alone took 81.39 ms. This is primarily a reduction in CPU work, with 673 GETs across 24 requests in both the reference and combined configurations. The additional memory holds translated terms, edge pairs and counts. Database RSS at depth 20 changed from 34.65 to 59.79 MiB.

B alone changes which adaptive joins become eligible. It improves
five-hop time on the large graph, but increases memory and loses time on
the longer chain. Emitting the compact catalog records remains opt-in.
The figure for one hop is a control. That query never enters D.
The graph exceeds the one-page threshold in aggregate, although
each individual insert fits in one page.

The following table is a separate disk diagnostic with 256 endpoints
and five steps. Each cell shows the actual executor, the reason for
delegation if any, and the number of internal pattern calls. Calls
are distinct from storage requests.

| Variant | Slash syntax | Explicit variables | Data bytes |
|---|---|---|---:|
| ORIGINAL | stock / spareval (blank) · 1,025 | stock / spareval (stats) · 1,025 | 60,245 |
| A | stock / spareval (stats) · 1,025 | stock / spareval (stats) · 1,025 | 60,245 |
| B | adaptive / adaptive (blank) · 5 | hypergraph / spareval · 5 | 60,510 |
| C | stock / spareval (blank) · 1,025 | hypergraph / spareval · 5 | 60,245 |
| AB | hypergraph / spareval · 5 | hypergraph / spareval · 5 | 60,510 |
| AC | hypergraph / spareval · 5 | hypergraph / spareval · 5 | 60,245 |
| D | hypergraph / batch-path · 2 | hypergraph / batch-path · 2 | 60,245 |
| ABCD | hypergraph / batch-path · 2 | hypergraph / batch-path · 2 | 60,510 |

At width 10,000 the same five-hop query made 40,001 calls in the original
engine and two with ABCD, with both spellings. The first call probes
fan-out and the second scans one distinct predicate. Both read 400 RDF
ranges and 2,327,523 RDF bytes. Data files occupied 3,539,743 bytes before
and 3,550,343 after, a 10,600-byte increase across 200 batches. This
diagnostic measures file lengths. The HTTP tables report allocated space.

A alone moves the rejection from anonymous nodes to missing statistics.
C alone cannot get past the anonymous nodes. For this input, the time
differences among the original, A and C on slash syntax do not establish
a causal effect. A+B and A+C both let the general planner handle the
query. D avoids the generic join plan altogether.

At depth 20 on RustFS, the per-store repeated medians for D were 96.42,
64.29 and 81.40 ms. ABCD took 77.12, 77.57 and 66.36 ms. The original
format with A+C+D took 88.36, 64.69 and 65.73 ms. The ranges overlap.
The data support batching on this workload, without evidence that a
format change makes it faster. The first reference trial on disk ranged
from 23.78 to 46.03 s at depth 20 and is particularly noisy. Treat its
speedup as an observed ratio only.

## Earlier property graph results

The [previous comparison](../graph-property/README.md) used the same
layered input. The three other engines were not rerun here. Their
20-hop medians were 32.15 ms for Kùzu, 38.31 ms for Memgraph and
46.35 ms for Neo4j. Protocols, process boundaries and storage differ.
These measurements say nothing about the relative speed of updates or
other graph queries.
