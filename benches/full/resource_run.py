"""Follow-up storage accounting for the HTTP workloads, in isolated local stores."""
import argparse
from contextlib import contextmanager
import ctypes
from hashlib import sha256
from itertools import islice
import json
import os
from pathlib import Path
from time import perf_counter_ns

import run as api
import suites
from run import oc


def files(path):
    paths = [path] if path.is_file() else path.rglob("*")
    seen = set()
    size = allocated = 0
    for f in paths:
        if f.is_file() and not f.is_symlink():
            st = f.stat()
            key = st.st_dev, st.st_ino
            if key not in seen:
                size += st.st_size
                allocated += st.st_blocks * 512
                seen.add(key)
    return dict(logical=size, allocated=allocated, files=len(seen))


def snapshot(start, name):
    if name != "rustfs":
        path = start.root / ("db.jnl" if name == "blazegraph" else "rocks")
        return files(path)
    # The parent fixture creates this unique bucket and temporary credentials.
    import boto3
    from botocore.config import Config
    import re
    endpoint = os.environ["AWS_ENDPOINT_URL_S3"]
    if not re.fullmatch(r"https://127\.0\.0\.1:\d+", endpoint):
        raise ValueError("expected the temporary local server")
    client = boto3.Session().client("s3", endpoint_url=endpoint,
        verify=os.environ["AWS_CA_BUNDLE"],
        config=Config(proxies={}, s3={"addressing_style": "path"}))
    pages = client.get_paginator("list_objects_v2").paginate(Bucket=start.bucket, Prefix=start.prefix)
    objects = [entry for page in pages for entry in page.get("Contents", [])]
    path = start.root / "data" / start.bucket
    result = files(path)
    if not result["files"] or not objects:
        raise ValueError("empty RustFS inventory")
    return dict(**result, objects=len(objects), payload=sum(e["Size"] for e in objects),
                store=files(start.root / "data"))


def initialize(work):
    global sample
    sample = ctypes.CDLL(str(work / "disk_io.dylib")).process_disk_io
    sample.argtypes = [ctypes.c_int, ctypes.POINTER(ctypes.c_uint64)]


def counters(procs):
    result = {}
    for name, proc in procs.items():
        out = (ctypes.c_uint64 * 2)()
        if sample(proc.pid, out):
            raise OSError("proc_pid_rusage failed")
        result[name] = dict(read=out[0], written=out[1])
    return result


@contextmanager
def measure(procs):
    stats = {}
    before = counters(procs)
    with oc.resources(procs) as observed:
        start = perf_counter_ns()
        yield stats
        end = perf_counter_ns()
    after = counters(procs)
    for name, meter in observed.items():
        for key in ("read", "written"):
            meter[key] = after[name][key] - before[name][key]
            if meter[key] < 0:
                raise RuntimeError("invalid disk counters")
    stats.update(us=(end-start)//1000, resources=observed)


def expected(name, suite):
    import gzip
    file = api.HERE.parents[1] / "evidence/http-full" / (name + "-" + suite + ".jsonl.gz")
    with gzip.open(file, "rt") as f:
        return {q["query"]: q["answer"] for q in json.loads(next(f))["queries"]}


def load(args, suite, name, procs, clients, body):
    c = clients[0]
    if suite.startswith("lubm"):
        path = args.lubm if suite == "lubm1" else args.lubm / "ten"
        meta = json.loads((path / "input.json").read_bytes())
        queries = {q: (path / "queries" / (q+".rq")).read_bytes() for q in sorted(meta["queries"])}
        if any(sha256(text).hexdigest() != meta["queries"][q] for q, text in queries.items()):
            raise ValueError("query pin changed")
        h = sha256()
        with (path / "common.nt").open("rb") as f, measure(procs) as stats:
            while True:
                part = b"".join(islice(f, 175000))
                if not part:
                    break
                h.update(part)
                api.post(c, part, "n-quads")
        if h.hexdigest() != meta["sha256"]:
            raise ValueError("data pin changed")
    elif suite.startswith("agents"):
        with measure(procs) as stats:
            if name == "rustfs":
                oc.replay(body, clients)
            else:
                oc.drive(body, clients, api.submit)
        queries = dict(full=api.FULL.encode())
        if suite == "agents":
            queries.update(count=f"SELECT (COUNT(*) AS ?n) WHERE {{ GRAPH {api.GRAPH} {{ ?s ?p ?o }} }}".encode(),
                by_predicate=f"SELECT ?p (COUNT(*) AS ?n) WHERE {{ GRAPH {api.GRAPH} {{ ?s ?p ?o }} }} GROUP BY ?p".encode(),
                type=f"SELECT ?s ?t WHERE {{ GRAPH {api.GRAPH} {{ ?s a ?t }} }}".encode())
    elif suite == "counter":
        from group_race import INCREMENT
        api.post(c, b"INSERT DATA { <urn:counter> <urn:value> 0 }", "sparql-update")
        with measure(procs) as stats:
            oc.drive([[(i, INCREMENT) for i in range(1,137)]], clients,
                     oc.submit if name == "rustfs" else api.submit)
        queries = {}
    else:
        from dkg_read import REFERENCE
        pin = REFERENCE["pins"][suite]
        if sha256(body).hexdigest() != pin["request"]:
            raise ValueError("bad request")
        with measure(procs) as stats:
            api.post(c, body, "sparql-update", 1)
        queries = {k: REFERENCE["queries"][k].encode() for k in ("full", "name", "group")}
    return queries, stats


def trial(args, suite, name, body):
    variant = "oxigraph-serial" if suite == "counter" and name == "oxigraph" else name
    n = 8 if suite in ("counter", "agents8") else 1
    regular = suite in ("agents", "lubm1", "lubm10")
    with api.fresh(variant, args.work, allow_counts=regular) as (start, cleanup):
        with start(n) as (procs, clients):
            queries, ingestion = load(args, suite, name, procs, clients, body)
        disk = snapshot(start, name)
        print("closed", name, suite, disk, flush=True)
        reference = expected(name, suite) if regular else {}
        reads = []
        with start() as (procs, clients):
            c = clients[0]
            for r in range(4 if regular else 1):
                with measure(procs) as obs:
                    if suite == "counter":
                        from group_race import read_counter
                        if read_counter(c) != 136:
                            raise ValueError("incorrect final counter")
                    elif suite == "agents8":
                        answer = api.answer(api.post(c, queries["full"], "sparql-query"), True)
                        if answer != dict(rows=203882, digest=oc.ANSWER):
                            raise ValueError("incorrect graph")
                    elif regular:
                        for key, text in queries.items():
                            answer = api.answer(api.post(c, text, "sparql-query"), key == "full")
                            if answer != reference[key]:
                                raise ValueError(f"wrong result for {key}")
                    else:
                        from dkg_read import REFERENCE, integer
                        from dkg_insert import digest
                        for key, text in queries.items():
                            raw = api.post(c, text, "sparql-query")
                            result = api.ox.parse_query_results(raw, format=api.ox.QueryResultsFormat.JSON)
                            cols = dict(full=("g","s","p","o"), name=("g","s","name"), group=("g","n","chars"))[key]
                            rows = [[str(row[k]) for k in cols] for row in result]
                            if key == "group":
                                rows = [[g,integer(n),integer(m)] for g,n,m in rows]
                            if digest(rows) != REFERENCE["pins"][suite][key]:
                                raise ValueError("wrong batch answer")
                            del rows, raw, result
                reads.append(obs)
    return dict(backend=name, suite=suite, clients=n, disk=disk, write=ingestion,
                validation=reads, matched=True, **cleanup)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("--lubm", type=Path, default=Path("work/lubm"))
    parser.add_argument("--suites", nargs="+", default=["agents","lubm1","lubm10","agents8",
                        "counter","base","single","split","replicas","large"])
    parser.add_argument("--engines", nargs="+", choices=api.ENGINES, default=api.ENGINES)
    args = parser.parse_args()
    args.work = args.work.resolve()
    initialize(args.work)
    dest = args.work / "disk.jsonl"
    for suite in args.suites:
        body = None
        if suite.startswith("agents"):
            body = oc.history(args.work / "inputs")
        elif suite not in ("lubm1","lubm10","counter"):
            from dkg_scale import groups, fixture
            blocks = fixture(suite, groups(suite == "large"))
            body = b"INSERT DATA {" + b"".join(
                f" GRAPH {g} {{\n".encode() + batch + b"}" for g,batch in blocks.items()) + b" }"
        for name in args.engines:
            if dest.exists() and any((row["backend"],row["suite"])==(name,suite)
                                     for row in map(json.loads, dest.read_text().splitlines())):
                continue
            print("starting", suite, name, flush=True)
            row = trial(args, suite, name, body)
            api.save(dest, row)
            print("verified", suite, name, flush=True)
        del body
