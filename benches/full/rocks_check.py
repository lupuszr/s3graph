"""Measure new disposable stores before and after reopening, plus an Oxigraph optimization control."""
import argparse
import gc
import json
import os
from pathlib import Path
from time import perf_counter_ns

import run
import resource_run as meters


def breakdown(path):
    result = meters.files(path)
    for key, pattern in [("sst", "*.sst"), ("wal", "*.log")]:
        result[key] = sum(f.stat().st_blocks * 512 for f in path.glob(pattern))
    result["other"] = result["allocated"] - result["sst"] - result["wal"]
    return result


def trial(args, suite, body, name):
    n = 8 if suite == "agents8" else 1
    rocks = name == "oxigraph"
    with run.fresh(name, args.work, allow_counts=True) as (start, cleanup):
        path = start.root / "rocks"
        with start(n) as (procs, clients):
            queries, _ = meters.load(args, suite, name, procs, clients, body)
        def size():
            return breakdown(path) if rocks else meters.snapshot(start, name)
        result = dict(suite=suite, closed=size())
        for stage in (("reopened", "optimized") if rocks else ("reopened",)):
            if stage == "optimized":
                db = run.ox.Store(path)
                begin = perf_counter_ns()
                db.optimize()
                db.flush()
                result["optimize_ms"] = (perf_counter_ns()-begin)/1e6
                del db
                gc.collect()
            with start() as (_, clients):
                reference = meters.expected(name, "agents" if suite == "agents8" else suite)
                for key, query in queries.items():
                    view = run.answer(run.post(clients[0], query, "sparql-query"), key == "full")
                    if view != reference[key]:
                        raise ValueError("answer mismatch after " + stage)
            result[stage] = size()
    return dict(**result, **cleanup)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("--lubm", type=Path, default=Path("work/lubm"))
    parser.add_argument("--engine", choices=run.ENGINES, default="oxigraph")
    parser.add_argument("--suites", nargs="+", default=["agents", "agents8", "lubm1", "lubm10"])
    args = parser.parse_args()
    args.work = args.work.resolve()
    meters.initialize(args.work)
    dest = args.work / ("rocks-check.jsonl" if args.engine == "oxigraph" else args.engine+"-check.jsonl")
    for suite in args.suites:
        if dest.exists() and any(x["suite"] == suite for x in map(json.loads, dest.read_text().splitlines())):
            continue
        print("starting", suite, flush=True)
        body = run.oc.history(args.work / "inputs") if suite.startswith("agents") else None
        row = trial(args, suite, body, args.engine)
        run.save(dest, row)
        print("finished", row, flush=True)
        del body
