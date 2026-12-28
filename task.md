# s3graph optimization backlog

## P0 — enabled by default

[Initial comparison](benches/native/P0.md) · [Four read strategies enabled by default](benches/native/READ_DEFAULTS.md)

- [x] **Partitioned IBF reads.** Make the size of external routing partitions tunable, group repeated endpoint probes by partition and avoid routing when the exact path is cheaper. Preserve page authentication and exact RDF verification.
- [x] **Aggregations over indexes.** Extend the exact snapshot count to always-bound variables, optimize safe predicate grouping, MIN/MAX and ASK, and retain the general evaluator for unsupported cases. Check masks, duplicate triples, graph scope and SPARQL ordering.
- [x] **Cost-based joins.** Extend the existing hypergraph planner to price endpoint routing, selectivity, cache residency and build memory. Use observed cardinalities to revise the remaining work when estimates miss.

## P1 — queued

- [ ] **Late materialization.** Keep identifiers through grouping, joins and filtering. Decode the RDF terms needed for output, respecting dictionary scope and blank node identity.
- [ ] **Streaming vector top-K.** Bound ranking scratch space, then page vector data and materialize evidence for winners. Verify ordering and ties.
- [ ] **Vectorized execution.** Batch scans and filters on packed columns and measure CPU, memory and serialization independently.

## Benchmark contract

Compare the original reader, each P0 alone and all three together on the same data and queries. Include direct QALD-9 SPARQL on English DBpedia, DKG aggregates and join controls. Keep query budgets fixed. Record completion, SELECT multisets or ASK equality, first and repeated timings, GETs, transfer, CPU and peak RSS. Report different snapshots, limits and failures separately. No semantic QA ranking in this comparison.

## Follow-ups from the replay

- [x] **Scan cost and remaining I/O for anchored joins.** [Physical join planner and replay](benches/native/IO_JOINS.md). Price cold routing ranges and RDF access against the remaining requests and bytes. One additional completion, with 15.1% fewer first-pass GETs on the 124 common completions.
- [x] **RDF verification and prefix width.** [Probe cost replay](benches/native/PROBE_COST.md). Include dictionary and index I/O after routing, then reconsider a wide prefix before fetching leaves. Recheck the 14 prior GET regressions. `069-83` used 423 GETs, down from 574.
- [ ] **Remaining I/O failures.** Profile the 17 queries still over budget, especially joins that produce another variable, ordered slices and wide UNIONs.
- [ ] **Memory.** Attribute the additional reader RSS on the full snapshot to retained pages, operator buffers and result collection. Keep RustFS memory separate.
- [ ] **Ordered limits.** Test prefix reduction under LIMIT or OFFSET only when it preserves the winning rows. Keep the tied elevation regression.
- [ ] **SPARQL coverage.** Investigate the eight unsupported `xsd:date` queries separately from performance. Validate the cast and error semantics before including them in timing comparisons.
