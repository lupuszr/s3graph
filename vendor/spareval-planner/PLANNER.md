# Local SELECT planner extension

Source and README come from spareval 0.2.10,
Oxigraph revision `7b54ff749c51baa729f7a733a2f02917823ff4a9`, archive SHA-256
`642c4f8b24f2a043fd304758a471556de482c5f29a508aac846d1c6128c3df48`.
Licenses match the spargebra snapshot from that revision.

The evaluator ships as `s3graph::spareval`. It uses the registry versions
of spargebra and sparopt shared with the caller. The s3graph `lateral`
feature enables SEP-0006 in both the evaluator and optimizer. The evaluator
uses SHA-2 0.11 for its Digest trait, separately from storage's SHA-2 0.10.
The SELECT hook lives in src/lib.rs.
PreparedQuery exposes execute_with_planner and explain_with_planner. The
callback borrows the converted SELECT root once. None delegates to sparopt.
Some must supply an equivalent complete physical algebra tree. Other query
forms, disabled optimization and updates bypass the hook. The callback
receives no dataset or credentials.

The binding changes are confined to src/dataset.rs, src/eval.rs and
src/eval/packed.rs. QueryableDataset::PACKED_HASH_JOIN defaults to false.
The s3graph adapter opts into a contiguous inner hash table with streaming
probes for both local and translated IDs. Cartesian products, OPTIONAL and MINUS keep
their original operators. Short tuples and ordinary hash buckets start
with smaller allocations. Both join implementations share the same key
hashing and binding compatibility checks.

Run `cargo test --locked --test planner_hook --test hypergraph` in the
repository root. The tests include intentionally colliding hash keys.

Packed datasets can optionally provide a `join_probe_limit` and record
the chosen operator through `record_join_choice`. The evaluator asks for
limits in child-first, left-to-right order at inner joins with one quad on
the right. Only s3graph's connected, single-scope BGP adapter supplies
limits. Its variables are always bound by successful matches. These
assumptions are essential to replacing a lateral lookup with a hash join.
The adapter owns the queue per execution and disables subsequent switches
if the planned operator does not match. The evaluator derives intersection
keys from both algebra subtrees when admitting a new hash build. Other
datasets keep the original execution path.

The local property path evaluator follows [SPARQL 1.1 §18.4](https://www.w3.org/TR/sparql11-query/#defn_evalPP_alternative).
Alternatives concatenate solution mappings, even when both endpoints are
bound. A sequence preserves every matching intermediate binding. The
`?`, `*` and `+` operators retain reachability semantics per graph.
Run `cargo test --locked --test regression alternative_paths` offline or
use the WDBench sample to check the Wikidata cases.
