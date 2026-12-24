"""Exercise the general COUNT(*) path above 250,000 unique matches."""
import argparse
from pathlib import Path
from read_ablation import api, resource, run_once, read_metrics
from memory_reads import CONTROL, explicit


def test(work):
    api.EXE = work / "s3graph"
    resource.initialize(work)
    path = work / "spill.jsonl"
    if path.exists():
        raise ValueError(f"refusing to overwrite {path}")
    queries = {"count": b"SELECT (COUNT(*) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}}"}
    result = '"250001"^^<http://www.w3.org/2001/XMLSchema#integer>'
    ref = {"count": dict(columns=["n"], rows=1, sha256=api.digest(["n"], [[result]]))}
    with api.fresh("rustfs", work) as (start, cleanup):
        # Retain the 10,001 duplicate triples across the two immutable sections.
        with start(1, ["--insert-filter-mib", "0"]) as (_, clients):
            for i, offset in enumerate((0, 120000)):
                payload = b"".join(f"<urn:s{x:06}> <urn:p> <urn:o> <urn:g> .\n".encode()
                                   for x in range(offset, offset+130001))
                api.post(clients[0], payload, "n-quads", i+1)
        before = resource.snapshot(start, "rustfs")
        for name, flags in [("compact", ["--compact-seen"]), ("budget", ["--workspace-mib", "32"]),
                            ("both", ["--compact-seen", "--workspace-mib", "32"])]:
            with start(1, CONTROL + explicit(flags)) as (procs, clients):
                for run in range(2):
                    row = run_once(procs, clients, queries, ref, set(), True)
                    m = row["metrics"]
                    assert m["indexed_counts"] == 0
                    assert (m["workspace_spill_rows"] > 0) == (name != "compact")
                    peak = read_metrics(clients[0])["workspace_peak_bytes"]
                    assert peak <= 32 << 20
                    api.save(path, dict(mode=name, run=run, peak_managed=peak, **row))
                    print(name, run, row["us"], row["resources"]["s3graph"], m["workspace_spill_rows"], flush=True)
        after = resource.snapshot(start, "rustfs")
        assert all(before[k] == after[k] for k in ("payload", "objects"))
    assert cleanup["remaining"] == 0
    api.save(path,dict(before=before,after=after, **cleanup))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("work", type=Path)
    test(p.parse_args().work.resolve())
