"""Independent read-memory ablations on a single immutable fixture per suite."""
import argparse
from pathlib import Path

import read_ablation as ab
from read_ablation import api, oc, resource

CONTROL = ab.FLAGS["all"] + ["--query-timeout-ms", "150000"]
FLAGS = {"base": [], "count": ["--indexed-counts"], "compact": ["--compact-seen"],
         "decoded": ["--decoded-cache-mib", "32"], "budget": ["--workspace-mib", "128"]}
FLAGS["all"] = sum(FLAGS.values(), [])


def explicit(flags):
    # Pin both sides of each experiment, including options that now default on.
    return flags + [f"{flag}=false" for flag in ("--indexed-counts", "--compact-seen") if flag not in flags] + (
        [] if "--decoded-cache-mib" in flags else ["--decoded-cache-mib", "0"])


def bench(args, suite):
    path = args.work / (suite + ".jsonl")
    if path.exists():
        raise ValueError(f"refusing to overwrite {path}")
    ref = resource.expected("rustfs", suite)
    if any(ref != resource.expected(name, suite) for name in ("oxigraph", "blazegraph")):
        raise ValueError("reference mismatch")
    verified = set()
    data = oc.history(args.work / "inputs") if suite == "agents" else None
    print("load", suite, flush=True)
    with api.fresh("rustfs", args.work) as (start, cleanup):
        with start(1, ab.LEGACY_MEMORY) as (procs, clients):
            queries, ingest = resource.load(args, suite, "rustfs", procs, clients, data)
        inventory = resource.snapshot(start, "rustfs")
        cases = [("suite", 1)] + [("parallel", n) for n in args.clients]
        if suite == "agents":
            cases.extend([("scan", 1), ("scan", 8)])
        for i, (test, n) in enumerate(cases):
            batch = queries
            if test == "scan":
                batch = {"count": queries["count"].replace(b"COUNT(*)", b"COUNT(?s)")}
            order = list(FLAGS)
            shift = (i * 5) % len(order)
            for mode in order[shift:] + order[:shift]:
                with start(n, CONTROL + explicit(FLAGS[mode])) as (procs, clients):
                    for run in range(args.repeat + 1):
                        row = ab.run_once(procs, clients, batch, ref, verified, test != "suite")
                        totals = ab.read_metrics(clients[0])
                        row["managed"] = totals["workspace_bytes"]
                        row["peak_managed"] = totals["workspace_peak_bytes"]
                        m = row["metrics"]
                        if row["peak_managed"] > 128 << 20:
                            raise ValueError("reservation overflow")
                        rss = row["resources"]["s3graph"]["rss"]
                        print(suite, test, n, mode, run, round(row["us"]/1000, 1), "ms",
                              round(rss / 2**20, 1), "MiB", m["indexed_counts"], "indexed",
                              m["workspace_spill_rows"], "spilled", m["s3_gets"], "GET", flush=True)
                        api.save(path, dict(suite=suite, test=test, clients=n, mode=mode, run=run,
                                            stage="repeat" if run else "first", **row))
        final = resource.snapshot(start, "rustfs")
        if (inventory["objects"], inventory["payload"]) != (final["objects"], final["payload"]):
            raise RuntimeError("object inventory changed")
    api.save(args.work / "inventory.jsonl", dict(suite=suite, before=inventory, after=final,
                                               load=ingest, control=CONTROL, flags={name: explicit(f) for name, f in FLAGS.items()}, **cleanup))
    print(suite, cleanup, flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("work", type=Path)
    p.add_argument("--lubm", type=Path, default=Path("work/lubm"))
    p.add_argument("--repeat", type=int, default=2)
    p.add_argument("--clients", nargs="+", type=int, default=[1, 2, 4, 8, 16])
    p.add_argument("--suites", nargs="+", default=["agents", "lubm10", "lubm1"])
    args = p.parse_args()
    args.work = args.work.resolve()
    api.EXE = args.work / "s3graph"
    resource.initialize(args.work)
    for suite in args.suites:
        bench(args, suite)
