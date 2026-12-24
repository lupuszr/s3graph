"""Check the workspace trade-off when eight simultaneous counts require RDF scans."""
import argparse
from pathlib import Path
from read_ablation import api, oc, resource, run_once, read_metrics
from memory_reads import CONTROL, FLAGS


def sweep(args):
    work = args.work.resolve()
    api.EXE = work / "s3graph"
    resource.initialize(work)
    path = work / "sweep.jsonl"
    if path.exists():
        raise ValueError(f"refusing to overwrite {path}")
    ref = resource.expected("rustfs", "agents")
    if any(ref != resource.expected(x, "agents") for x in ("oxigraph", "blazegraph")):
        raise ValueError("reference mismatch")
    body = oc.history(work / "inputs")
    with api.fresh("rustfs", work) as (start, cleanup):
        with start() as (procs, clients):
            queries, _ = resource.load(args, "agents", "rustfs", procs, clients, body)
        before = resource.snapshot(start, "rustfs")
        query = {"count": queries["count"].replace(b"COUNT(*)", b"COUNT(?s)")}
        for mib in (256, 0, 128, 448, 192, 512, 320, 384):
            flags = CONTROL + FLAGS["count"] + FLAGS["compact"] + FLAGS["decoded"] + ["--workspace-mib", str(mib)]
            with start(8, flags) as (procs, clients):
                for run in range(3):
                    row = run_once(procs, clients, query, ref, set(), True)
                    m = row["metrics"]
                    assert m["indexed_counts"] == 0
                    peak = read_metrics(clients[0])["workspace_peak_bytes"]
                    assert peak <= mib << 20
                    api.save(path, dict(mib=mib, run=run, peak_managed=peak, **row))
                    print(mib, run, row["us"], row["resources"]["s3graph"], m["workspace_spill_rows"], flush=True)
        after = resource.snapshot(start, "rustfs")
        assert all(before[k] == after[k] for k in ("payload", "objects"))
    assert cleanup["remaining"] == 0
    api.save(path, dict(before=before,after=after, **cleanup))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("work", type=Path)
    sweep(p.parse_args())
