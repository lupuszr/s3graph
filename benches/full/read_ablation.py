"""Replay unchanged HTTP queries with four independent server switches on loopback RustFS."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
from pathlib import Path
import re
import threading
from time import perf_counter_ns

import run as api
import resource_run as resource
from run import oc

FLAGS = {"base": [], "cache": ["--rdf-cache-mib", "16"], "flight": ["--singleflight"],
         "pool": ["--shared-prefetch-pool"], "lean": ["--no-read-diagnostics"]}
FLAGS["all"] = sum(FLAGS.values(), [])


# Replay the original transport comparison independently of reader defaults.
LEGACY_MEMORY = ["--indexed-counts=false", "--compact-seen=false", "--decoded-cache-mib", "0"]


def read_metrics(conn):
    conn.request("GET", "/metrics")
    response = conn.getresponse()
    if response.status != 200:
        raise RuntimeError("metrics unavailable")
    return {k: int(v) for k, v in re.findall(r"^s3graph_(\w+) (\d+)$", response.read().decode(), re.M)}


def delta(before, after):
    return {k[:-6]: v - before[k] for k, v in after.items() if k.endswith("_total")}


def timed(conn, body):
    start = perf_counter_ns()
    data = api.post(conn, body, "sparql-query")
    return (perf_counter_ns()-start)//1000, data


def check(q, data, reference, verified):
    # Only skip a re-parse for byte-identical responses already verified on this fixture.
    key = (q, sha256(data).digest())
    if key not in verified:
        answer = api.answer(data, q == "full")
        if answer != reference[q]:
            raise ValueError(f"wrong bindings for {q}: {answer}")
        verified.add(key)
    return dict(query=q, bytes=len(data), answer=reference[q])


def run_once(procs, clients, queries, reference, verified, concurrent):
    c = clients[0]
    before = read_metrics(c)
    if concurrent:
        q = next(iter(queries)) if len(queries) == 1 else ("count" if "count" in queries else "q08")
        barrier = threading.Barrier(len(clients) + 1, timeout=30)

        def task(conn):
            barrier.wait()
            return timed(conn, queries[q])

        with ThreadPoolExecutor(len(clients)) as workers:
            futures = [workers.submit(task, conn) for conn in clients]
            with resource.measure(procs) as meter:
                start = perf_counter_ns()
                barrier.wait()
                replies = [f.result() for f in futures]
                elapsed = (perf_counter_ns() - start)//1000
        after = read_metrics(c)
        records = [dict(us=us, **check(q, body, reference, verified)) for us, body in replies]
    else:
        records = []
        prev = before
        with resource.measure(procs) as meter:
            for q, query in queries.items():
                us, body = timed(c, query)
                after = read_metrics(c)
                records.append(dict(us=us, metrics=delta(prev, after), **check(q, body, reference, verified)))
                del body
                prev = after
        elapsed = sum(r["us"] for r in records)
    metrics = delta(before, after)
    if metrics["queries"] != len(records) or metrics["errors"] or metrics["result_rows"] != sum(
            r["answer"]["rows"] for r in records):
        raise ValueError(f"request or row mismatch: {metrics}")
    return dict(us=elapsed, metrics=metrics, cache=after["rdf_cache_bytes"],
                pool_ready=after["shared_prefetch_ready"], resources=meter["resources"], queries=records)


def fanout(clients, procs):
    # A positive control for the Rayon path. Each commit creates a separate
    # small object. One multi-graph projection reads two batches of 16.
    rows = [[f"<urn:g{i}>", f"<urn:s{i}>"] for i in range(32)]
    with resource.measure(procs) as meter:
        for g, subject in rows:
            api.post(clients[0], f"INSERT DATA {{ GRAPH {g} {{ {subject} <urn:p> 1 }} }}".encode(),
                     "sparql-update")
    columns = ["g", "s"]
    reference = {"projection": dict(columns=columns, rows=len(rows), sha256=api.digest(columns, rows))}
    queries = {"projection": b"SELECT ?g ?s WHERE { GRAPH ?g { ?s <urn:p> ?o } }"}
    return queries, meter, reference


def bench(args, suite):
    path = args.work / (suite+".jsonl")
    if path.exists():
        raise ValueError(f"refusing to overwrite {path}")
    if suite != "fanout":
        reference = resource.expected("rustfs", suite)
        if reference != resource.expected("oxigraph", suite) or reference != resource.expected("blazegraph", suite):
            raise ValueError("reference mismatch")
    verified = set()
    data = oc.history(args.work / "inputs") if suite == "agents" else None
    print("load", suite, flush=True)
    with api.fresh("rustfs", args.work) as (start, cleanup):
        with start() as (procs, clients):
            if suite == "fanout":
                queries, ingest, reference = fanout(clients, procs)
            else:
                queries, ingest = resource.load(args, suite, "rustfs", procs, clients, data)
        inventory = resource.snapshot(start, "rustfs")
        for run in range(args.rounds):
            order = list(FLAGS)
            shift = (2*run) % len(order)
            order = order[shift:] + order[:shift]
            if run % 2:
                order.reverse()
            for name in order:
                for n in (1, args.clients):
                    with start(n, LEGACY_MEMORY + FLAGS[name]) as (procs, clients):
                        for stage in ["first", "repeat"]:
                            row = run_once(procs, clients, queries, reference, verified, n > 1)
                            print(suite, run+1, name, n, stage, round(row["us"]/1000, 1),
                                  "ms", row["metrics"]["s3_gets"], "GET", row["metrics"]["rdf_coalesced"],
                                  "joined", row["pool_ready"], "pool", flush=True)
                            api.save(path, dict(suite=suite, run=run+1, mode=name, clients=n, stage=stage, **row))
        final = resource.snapshot(start, "rustfs")
        if (inventory["objects"], inventory["payload"]) != (final["objects"], final["payload"]):
            raise RuntimeError("object inventory changed")
    api.save(args.work / "inventory.jsonl", dict(suite=suite, before=inventory, after=final,
                                              load=ingest, flags=FLAGS, **cleanup))
    print(suite, cleanup, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("--lubm", type=Path, default=Path("work/lubm"))
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--clients", type=int, default=8)
    parser.add_argument("--suites", nargs="+", default=["lubm1", "agents", "lubm10", "fanout"])
    args = parser.parse_args()
    args.work = args.work.resolve()
    api.EXE = args.work / "s3graph"
    resource.initialize(args.work)
    for suite in args.suites:
        bench(args, suite)
