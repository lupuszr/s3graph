"""Prepare one deterministic default graph for all 14 queries, outside timing."""
import hashlib
import json
import os
from pathlib import Path

from owlrl import DeductiveClosure, OWLRL_Semantics
from rdflib import Graph, URIRef, Literal
from rdflib.plugins.serializers.nt import _nt_row

files = sorted(Path("generated").glob("University*.owl"))
universities = int(os.environ.get("UNIVERSITIES", "1"))
assert {int(f.stem[10:].split("_")[0]) for f in files} == set(range(universities))
if universities == 1:
    assert len(files) == 15
graph = Graph()
for file in files:
    graph.parse(file, format="xml", publicID="http://www.lehigh.edu/")
counts = {"departments": len(files), "raw": len(graph)}
if universities == 1:
    assert counts["raw"] == 100545, counts
else:
    counts["universities"] = universities
source = (Path(os.environ["UBA"]) / "univ-bench.owl").read_bytes()
xml = source[source.index(b"<?xml"):source.index(b"</rdf:RDF>") + len(b"</rdf:RDF>")]
graph.parse(data=xml, format="xml", publicID="http://swat.cse.lehigh.edu/onto/univ-bench.owl")
counts["with_ontology"] = len(graph)
print(counts, flush=True)
DeductiveClosure(OWLRL_Semantics, axiomatic_triples=False, datatype_axioms=False).expand(graph)
counts["closure"] = len(graph)
# Use all ground RDF statements. OWL RL can also derive generalized triples
# with literal subjects. No query depends on anonymous schema expressions.
rows = sorted(_nt_row((s, p, o)) for s, p, o in graph
              if isinstance(s, URIRef) and isinstance(p, URIRef) and isinstance(o, (URIRef, Literal)))
counts["triples"] = len(rows)
target = Path("common.nt")
with target.open("wb") as f:
    hasher = hashlib.sha256()
    for row in rows:
        data = row.encode()
        hasher.update(data)
        f.write(data)
counts["bytes"] = target.stat().st_size
counts["sha256"] = hasher.hexdigest()
counts["queries"] = {q.stem: hashlib.sha256(q.read_bytes()).hexdigest()
                     for q in sorted(Path("queries").glob("*.rq"))}
assert len(counts["queries"]) == 14
Path("input.json").write_text(json.dumps(counts, indent=2) + "\n")
print(counts["closure"], counts["triples"], counts["sha256"], flush=True)
