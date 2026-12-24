"""Verify concurrent replay evidence and aggregate per-trial statistics."""
from collections import defaultdict
import gzip
import json
from math import ceil
from pathlib import Path
from statistics import median
import sys


def summarize(row):
    view, metrics, requests = row["after"], row["metrics"], row["requests"]
    if row["backend"] == "rustfs" and (row["remaining"] or not row["cleaned"]):
        raise ValueError("unverified RustFS cleanup")
    if (view["version"], view["rows"], view["digest"]) != (
            136, 203882, "71573070f36f40e72502109ac127f4e4a799bb6424b6b8c26bb6919bd9bb4a8c"):
        raise ValueError("answer changed")
    expected = list(range(1, 137))
    if ([r["seq"] for r in requests] != expected
            or sorted(r["version"] for r in requests) != expected):
        raise ValueError("missing request or receipt")
    for i in (21, 32, 89):
        if (requests[i-1]["version"] != i
                or any(r["version"] >= i for r in requests[:i-1])):
            raise ValueError("delete barrier crossed")
    conflicts = sum(r["http_409"] for r in requests)
    retries = sum(r["retries"] for r in requests)
    if (metrics["updates"] != len(requests) + conflicts
            or metrics["conflict_responses"] != conflicts
            or any(metrics[k] for k in ("update_replays", "errors", "rejected"))
            or metrics["update_retries"] < retries
            or (not conflicts and metrics["update_retries"] != retries)
            or max(1, row.get("group", 0)) * metrics["cas_conflicts"] < metrics["update_retries"]):
        raise ValueError("inconsistent metrics")
    us = sorted(r["us"] for r in requests)
    elapsed = row["us"] / 1e6
    endpoints = sorted((r["start_us"] + dt, change) for r in requests
                       for dt, change in [(0, 1), (r["us"], -1)])
    active = peak = 0
    for _, change in endpoints:
        active += change
        peak = max(peak, active)
    if peak != row["clients"]:
        raise ValueError("client concurrency not reached")
    result = dict(tx_s=len(requests) / elapsed, seconds=elapsed,
                  mean_busy_clients=sum(us) / row["us"], peak_busy_clients=peak,
                  max_ms=max(us) / 1000, with_retry=sum(bool(r["retries"] or r["http_409"])
                                                       for r in requests),
                  **{k: metrics[k] for k in ("update_retries", "conflict_responses",
                                              "cas_conflicts", "s3_gets", "s3_puts", "s3_deletes",
                                              "deduplicated_triples")},
                  **{k: view[k] for k in ("active", "physical", "stored", "segments")})
    if "head_puts" in metrics:
        published = metrics["head_puts"] - metrics["cas_conflicts"]
        width = min(row["clients"], max(1, row.get("group", 0)))
        lower = 3 + sum(ceil(n / width) for n in (20, 10, 56, 47))
        if not lower <= published <= len(requests):
            raise ValueError("inconsistent HEAD publication count")
        result.update(head_puts=metrics["head_puts"], publications=published,
                      tx_per_publication=len(requests) / published)
    for p in (50, 95, 99):
        t = us[ceil(len(us) * p / 100) - 1]
        if t != row[f"p{p}_us"]:
            raise ValueError("inconsistent latency")
        result[f"p{p}_ms"] = t / 1000
    for name, proc in row["resources"].items():
        result[name + "_rss_mib"] = proc["rss"] / (1 << 20)
        result[name + "_cpu_s"] = proc["cpu_us"] / 1e6
    return result


def report(rows):
    groups = defaultdict(dict)
    for r in rows:
        group = groups[r["backend"], r["mode"], r["clients"], r.get("group", 0)]
        if r["run"] in group:
            raise ValueError("duplicate run")
        group[r["run"]] = summarize(r)
    cases = []
    for (backend, mode, clients, limit), runs in sorted(groups.items()):
        case = dict(backend=backend, mode=mode, clients=clients, runs=len(runs))
        if limit:
            case["group"] = limit
        for name, fn in (("median", median), ("min", min), ("max", max)):
            case[name] = {k: round(fn(x[k] for x in runs.values()), 5)
                          for k in next(iter(runs.values()))}
        cases.append(case)
    totals = {k: sum(r["metrics"][k] for r in rows) for k in (
        "updates", "errors", "rejected", "update_replays", "conflict_responses",
        "cas_conflicts", "update_retries")}
    return dict(trials=len(rows), verified=sum(len(r["requests"]) for r in rows),
                objects_cleaned=sum(r.get("cleaned", 0) for r in rows), totals=totals, cases=cases)


if __name__ == "__main__":
    data = []
    for file in map(Path, sys.argv[1:]):
        with (gzip.open if file.suffix == ".gz" else open)(file, "rt") as stream:
            data.extend(map(json.loads, stream))
    print(json.dumps(report(data), indent=2))
