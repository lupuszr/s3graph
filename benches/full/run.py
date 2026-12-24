"""HTTP comparison on disposable databases. See README.md for inputs and versions."""
import argparse
from contextlib import contextmanager
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from time import perf_counter_ns

import psutil
import pyoxigraph as ox

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import overlap_concurrency as oc
from lubm.reference import digest

EXE = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "release/s3graph"
GRAPH = "<did:dkg:context-graph:agents>"
FULL = f"SELECT ?s ?p ?o WHERE {{ GRAPH {GRAPH} {{ ?s ?p ?o }} }}"
ENGINES = ["rustfs", "oxigraph", "blazegraph"]


@contextmanager
def peer(name, root, n, work, allow_counts):
    if name in ("oxigraph", "oxigraph-serial"):
        cmd = [sys.executable, HERE / "oxi_http.py"]
        if name == "oxigraph-serial":
            cmd.append("--serial")
    else:
        cmd = ["java", "-Xms64m", "-Xmx1024m", "-Dsun.net.httpserver.nodelay=true",
               "-Dbench.allowFastCounts=" + str(allow_counts).lower(),
               "-Dlog4j.configuration=file:" + str(HERE.parent / "lubm/log4j.properties"),
               "-cp", str(work) + os.pathsep + os.environ["BLAZE_JAR"], "BlazeHttp"]
    with (work / f"{name}.log").open("ab") as log, subprocess.Popen(
            cmd, cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log) as proc:
        connections = []
        try:
            port = int(proc.stdout.readline())
            for i in range(n):
                c = HTTPConnection("127.0.0.1", port, timeout=300)
                connections.append(c)
                c.request("GET", "/health")
                r = c.getresponse()
                r.read()
                if r.status != 200:
                    raise RuntimeError("health check failed")
            yield psutil.Process(proc.pid), connections
        finally:
            for c in connections:
                c.close()
            proc.stdin.close()
            try:
                proc.wait(45)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise
            if proc.returncode:
                raise RuntimeError(f"server exited with {proc.returncode}")


@contextmanager
def fresh(name, work, allow_counts=False):
    binary = work / "rustfs" if name == "rustfs" else None
    with tempfile.TemporaryDirectory(dir=work) as tmp, oc.storage(Path(tmp), binary) as (db, remote, cleanup):
        @contextmanager
        def start(n=1, read_flags=()):
            server = oc.serve(EXE, db, "tree", n, 8, read_flags) if binary else peer(name, tmp, n, work, allow_counts)
            with server as (proc, conns):
                procs = {"s3graph": proc, "rustfs": remote[0]} if remote else {name: proc}
                yield procs, conns
        def diagnose(query):
            path = Path(tmp) / "diagnostic.rq"
            path.write_bytes(query)
            cli = subprocess.run([EXE, "tx", *db, "query", path], capture_output=True)
            reason = "cross-section deduplication budget exceeded"
            if cli.returncode and reason.encode() in cli.stderr:
                return reason
            raise RuntimeError("unexpected diagnostic result")
        start.root = Path(tmp)
        if binary:
            start.bucket = db[2]
            start.prefix = db[0]
            start.diagnose = diagnose
        yield start, cleanup


def post(c, data, kind, seq=None):
    query = kind == "sparql-query"
    headers = {"Content-Type": "application/" + kind}
    if query:
        headers["Accept"] = "application/sparql-results+json"
    if seq is not None:
        headers["Idempotency-Key"] = f"write-{seq}"
    c.request("POST", "/query" if query else "/update", data, headers)
    reply = c.getresponse()
    body = reply.read()
    if reply.status != (200 if query else 204):
        raise RuntimeError(f"HTTP {reply.status} for {kind} #{seq}")
    return body


def submit(c, seq, body, start):
    begin = perf_counter_ns()
    post(c, body, "sparql-update", seq)
    return dict(seq=seq, start_us=(begin-start)//1000, us=(perf_counter_ns()-begin)//1000)


def answer(body, full=False):
    rows = ox.parse_query_results(body, format=ox.QueryResultsFormat.JSON)
    cols = [v.value for v in rows.variables]
    if not full:
        data = [[str(row[k]) if row[k] is not None else None for k in cols] for row in rows]
        return dict(columns=cols, rows=len(data), sha256=digest(cols, data))
    if sorted(cols) != ["o", "p", "s"]:
        raise ValueError("unexpected agent bindings")
    hashes = []
    for row in rows:
        h = sha256()
        for k in ("s", "p", "o"):
            value = str(row[k]).encode()
            h.update(len(value).to_bytes(8, "little"))
            h.update(value)
        hashes.append(h.digest())
    hashes.sort()
    if any(a == b for a, b in zip(hashes, hashes[1:])):
        raise ValueError("duplicate quad")
    return dict(rows=len(hashes), digest=sha256(b"".join(hashes)).hexdigest())


def writes(name, work, batches, n):
    with fresh(name, work) as (start, cleanup):
        with start(n) as (procs, clients), oc.resources(procs) as stats:
            result = oc.drive(batches, clients, submit)
        print(name, n, round(result["tx_s"], 2), "tx/s, reopening", flush=True)
        with start() as (_, clients):
            view = answer(post(clients[0], FULL.encode(), "sparql-query"), True)
        if view != dict(rows=203882, digest=oc.ANSWER):
            raise ValueError(f"RDF mismatch {view}")
    return dict(backend=name, clients=n, after=view, resources=stats, **cleanup, **result)


def save(file, row):
    with file.open("a") as out:
        out.write(json.dumps(row, separators=(",", ":")) + "\n")


def write_series(args):
    batches = oc.history(args.work / "inputs")
    for r in range(1, args.rounds+1):
        for n in (args.clients if r % 2 else args.clients[::-1]):
            for name in args.engines:
                if name == "rustfs":
                    raise ValueError("use overlap_concurrency.py for the RustFS write suite")
                file = args.work / (name + ".jsonl")
                if file.exists() and any((x["run"], x["clients"]) == (r, n)
                                         for x in map(json.loads, file.read_text().splitlines())):
                    continue
                print("starting", r, n, name, flush=True)
                row = writes(name, args.work, batches, n)
                save(file, dict(run=r, **row))
                print("verified", r, n, name, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("suite", choices=["writes", "reads", "lubm", "counter", "scale"])
    parser.add_argument("--engines", choices=ENGINES, nargs="+")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--clients", type=int, nargs="+", default=[1, 2, 4, 8])
    parser.add_argument("--lubm", type=Path, default=Path("work/lubm"))
    args = parser.parse_args()
    args.work = args.work.resolve()
    if not args.engines:
        args.engines = ENGINES[1:] if args.suite == "writes" else ENGINES
    os.umask(0o077)
    if args.suite == "writes":
        write_series(args)
    else:
        import suites
        if args.suite == "scale":
            suites.scale(args, sys.modules[__name__])
        elif args.suite == "counter":
            suites.counters(args, sys.modules[__name__])
        else:
            suites.reads(args, sys.modules[__name__])
