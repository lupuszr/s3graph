"""Record anonymous RDF ranges and replay an exact-range byte-bounded LRU offline."""
import argparse
from collections import OrderedDict
import json
import os
from pathlib import Path
import sys

import resource_run as meters
import run


def simulate(events, mib):
    capacity = mib * (1 << 20)
    buf = OrderedDict()
    used = peak = 0
    results = []
    for phase in ("first", "second"):
        total = misses = size = untraced = 0
        for event in events:
            if event["pass"] != phase:
                continue
            untraced += event["gets"] - len(event["ranges"])
            for obj, offset, length in event["ranges"]:
                key = (obj, offset, length)
                total += 1
                if key in buf:
                    buf.move_to_end(key)
                    continue
                misses += 1
                size += length
                charge = length + 128
                if charge > capacity:
                    continue
                while used + charge > capacity:
                    used -= buf.popitem(last=False)[1]
                buf[key] = charge
                used += charge
                peak = max(peak, used)
        results.append(dict(phase=phase, mib=mib, total=total+untraced, other=untraced,
                            missed=misses+untraced, bytes=size, peak=peak))
    return results


def analyze(path):
    groups = {}
    objects = {}
    active = None
    for line in path.read_text().splitlines():
        if line.startswith("BEGIN "):
            _, name, phase, key = line.split()
            active = dict(query=key, ranges=[], **{"pass":phase})
        elif active is not None and line.startswith("RANGE "):
            _, identity, start, size = line.split()
            obj = objects.setdefault(identity, len(objects))
            active["ranges"].append([obj, int(start), int(size)])
        elif line.startswith("END "):
            active["gets"] = int(line.split()[1])
            if active["gets"] < len(active["ranges"]):
                raise ValueError("RDF reads exceed HTTP counters")
            groups.setdefault(name, []).append(active)
            active = None
        elif line.startswith("CLEAN "):
            _, name = line.split()
            values = groups.pop(name)
            counts = 8 if name == "agents" else 28
            if len(values) != counts or not any(e["ranges"] for e in values):
                raise ValueError("expected complete instrumented read passes")
            yield dict(suite=name, events=values, remaining=0)


def instrument(args):
    if args.binary:
        run.EXE = args.binary.resolve()
    meters.initialize(args.work)
    for suite in ("agents", "lubm1", "lubm10"):
        body = run.oc.history(args.work / "inputs") if suite == "agents" else None
        print("starting", suite, flush=True)
        with run.fresh("rustfs", args.work, allow_counts=True) as (start, cleanup):
            with start() as (procs, clients):
                queries, _ = meters.load(args, suite, "rustfs", procs, clients, body)
            ref = meters.expected("rustfs", suite)
            with start() as (_, conns):
                c = conns[0]
                for phase in ("first", "second"):
                    for key, query in queries.items():
                        before = run.oc.metrics(c)
                        print("BEGIN", suite, phase, key, file=sys.stderr, flush=True)
                        value = run.post(c, query, "sparql-query")
                        gets = run.oc.metrics(c)["s3_gets"]-before["s3_gets"]
                        print("END", gets, file=sys.stderr, flush=True)
                        if run.answer(value, key=="full") != ref[key]:
                            raise ValueError("trace changed answer")
        if cleanup["remaining"]:
            raise ValueError("unclean trace")
        print("CLEAN", suite, file=sys.stderr, flush=True)
        print("verified", suite, flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("--lubm", type=Path, default=Path("work/lubm"))
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--binary", type=Path)
    mode.add_argument("--analyze", type=Path)
    args = parser.parse_args()
    args.work = args.work.resolve()
    if args.binary:
        instrument(args)
    else:
        rows = list(analyze(args.analyze))
        if [r["suite"] for r in rows] != ["agents", "lubm1", "lubm10"]:
            raise ValueError("missing traces")
        with (args.work/"ranges.jsonl").open("w") as f:
            for row in rows:
                print(json.dumps(row, separators=(",", ":")), file=f)
                print(row["suite"], [(b,simulate(row["events"], b)[1]["missed"])
                                      for b in (0,1,2,4,8,16,32,64)])
