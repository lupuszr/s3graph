# Separating SPARQL execution from object storage

On December 27, 2026 we rebuilt the [archived HTTP baseline](../../http-full/README.md)
at bc7599d and tested it alongside the [current build](../README.md)
on the same M3 Mac. Only s3graph was run. Local disk retains the HTTP
server, SPARQL, transaction logic and result serialization. The storage path
and reader protection mechanism change. Times include the full response.
No production settings changed.

| Warm HTTP suite, ms | Old disk | New disk | Old RustFS | New RustFS | New RustFS + 16 MiB raw cache | New GETs, default / cache |
|---|---:|---:|---:|---:|---:|---:|
| DKG SWM, two queries | 22.13 | 16.49 | 167.86 | 131.13 | 89.27 | 159 / 2 |
| DKG agents, four queries | 1695.06 | 1011.82 | 1922.83 | 1260.90 | 1130.26 | 400 / 4 |
| LUBM 1, 14 queries | 73.15 | 72.08 | 675.53 | 678.23 | 608.46 | 162 / 14 |
| LUBM 10, 14 queries | 1313.34 | 1257.34 | 2006.13 | 1912.56 | 1446.65 | 1525 / 14 |

The original DKG SWM benchmark and the agents fixture are different.
SWM reuses the [retained packed snapshot](../../../DKG_PACK.md) with four
RDF objects, 544 graphs and 2,523,009 quads. Both binaries read the same
bytes locally and over a private loopback HTTPS RustFS 1.1.0 prefix.
The two name queries have 101 and 1,645 rows. The agents suite, by
contrast, includes a 203,882-row scan returning 51.86 MB of SPARQL JSON.
The predicate grouping query alone takes 221.33 ms on local disk for
23 rows, compared with 39.22 and 41.43 ms in the old peer measurements.
The disk control cannot isolate individual evaluator or serialization costs.

## Control measurements

A constant SELECT (1 AS ?x) WHERE {} on SWM with the new server took a
median 35.52 ms on RustFS and 1.99 ms on local disk. Each remote request
still wrote a reader pin, fetched the 96-byte HEAD and deleted the pin.
Separate direct API probes on SWM timed prepare_query for that constant
at 12.25 ms and dropping the prepared reader at 23.26 ms, including one
DELETE. These are separate medians and include local work. They do not
attribute the entire interval to network latency.

The SWM variable-graph query on RustFS took 93.49 ms with fresh HTTP
requests and 53.84 ms with --rdf-cache-mib 16. Like the original embedded
test, running the query twice on one open snapshot took only 6.74 ms on
the repeat (6.94 ms on the old build), with zero extra GETs. That timer
excludes opening, closing and HTTP transport.

## Method and evidence

The archived client timed complete HTTP responses, checking bindings
after timing. Servers stayed up during the passes. The client rotated
between five configurations by reversing their order on alternate passes.
Each build loaded identical inputs independently on each storage backend
for agents and LUBM. The new raw-cache process shared the new RustFS
objects. The extra LUBM load-time count was omitted on both builds.
Each suite had one initial pass and three repeats, five repeats for SWM.
Values are medians of pass sums. Resource figures in the summary are
s3graph process peaks only. These short trials are sensitive to machine
load. The comparison does not isolate any one code change.

All 640 agents/LUBM answers matched the three archives. All 60 SWM
HTTP answers and 80 snapshot answers matched the pinned RDF digests.
The SWM snapshot control ran five fresh processes per query, build and
backend with two materializations and a reader replay between them.
All four disposable stores reported zero objects left in their prefixes.

[Summary](summary.json) · [SWM HTTP](swm.jsonl.gz) · [SWM snapshots](snapshot.jsonl.gz)
· [Agents](agents.jsonl.gz) · [LUBM 1](lubm1.jsonl.gz) · [LUBM 10](lubm10.jsonl.gz)

Raw HTTP durations use microseconds. Snapshot timings use nanoseconds.
Each snapshot guard lists prepare time, release time, PUTs, GETs and DELETEs.
The historical s3graph binary rebuilt here has SHA-256
`77dfb8c23aade7736f7ac82bb37eefb0a5c1259626134a1265b7a5a8c971077d`.
