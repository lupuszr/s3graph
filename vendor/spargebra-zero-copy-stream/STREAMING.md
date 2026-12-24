# Local spargebra patch for s3graph

This directory contains the source, README and normalized Cargo manifest
from the [spargebra 0.4.9 crate](https://crates.io/crates/spargebra/0.4.9),
upstream Oxigraph revision `7b54ff749c51baa729f7a733a2f02917823ff4a9`.
The published crate archive has SHA-256
`b33c4c9b6b90e291cf689f16f2a84a8208017eb5456d74a78cb554d201b1ecb7`.
The upstream MIT and Apache 2.0 licenses are included.

The s3graph workspace root applies a relative Cargo patch. Run Cargo from
that workspace. A normal checkout contains this source and the root lockfile.
There is no registry modification, network fork or Git submodule. Cargo
patches are scoped to the root workspace. Embedding s3graph as a dependency
of another workspace is outside this configuration.

## Changes from upstream

- [src/lib.rs](src/lib.rs) exports InsertTerm and InsertStream.
- [src/parser/stream.rs](src/parser/stream.rs) adds
  SparqlParser::fold_insert_data. The upstream parse_update API is unchanged.
- [src/parser.rs](src/parser.rs) adds a single-operation entry to the same
  PEG grammar. It shares Prologue, iri, RDFLiteral, NumericLiteral,
  BooleanLiteral, TriplesTemplate_inner and other rules with upstream.
  StreamSubject emits simple rows directly. A complex property list,
  collection or blank node can materialize patterns for one syntactic
  subject before emission.

The sink receives a graph reference and three terms. A verbatim token points
into the caller's UTF-8 input and already has its canonical RDF spelling.
Prefixed names, escaping and other normalization can produce owned terms.
All candidate rows remain private until the grammar consumes the entire
request. The outer alternative handles a miss without PEG's diagnostic
reparse. A sink error stops delivery. On a miss the caller discards the
tentative state and uses the upstream parser on the original request.
Multi-operation blank-node validation therefore stays with upstream.

## Incremental INSERT DATA

`InsertStream::consume` takes valid UTF-8 and returns the byte length of
the completed prefix. Keep the suffix and append the next input chunk.
The cursor retains the prologue and the current graph across calls. The
grammar requires lookahead after a dot to avoid splitting a decimal or
a prefixed name. Simple rows can borrow from the current window. Compound
subjects use the normal TriplesTemplate expansion. A zero-length prefix
can mean an incomplete token. Call `finish` on the final suffix at EOF.
On a miss discard the speculative rows and use the original parser on
the entire source. The caller owns input size policy and retry storage.

## Updating

Compare these three files to the pinned crate when upgrading. Reapply the
streaming rules against any upstream grammar changes. Keep the workspace
version requirements of spargebra, spareval and sparopt consistent. Check
`cargo tree --locked -i spargebra` for a single path source. Run the
transaction tests, parser differential tests and W3C suite before updating
the measurements in [the benchmark report](../../benches/STREAMING_INSERT.md).
