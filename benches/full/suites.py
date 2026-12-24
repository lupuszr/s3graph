"""Whole response timings. No RDF values are included in evidence."""
from hashlib import sha256
from itertools import islice
import json
from time import perf_counter_ns

import pyoxigraph as ox
import overlap_concurrency as oc
from group_race import INCREMENT


def create_fixture(path, connection, post, start_server):
    meta = json.loads((path / "input.json").read_bytes())
    h = sha256()
    count = 0
    elapsed = 0
    with (path / "common.nt").open("rb") as stream:
        while True:
            data = b"".join(islice(stream, 175000))
            if not data:
                break
            count += data.count(b"\n")
            h.update(data)
            start = perf_counter_ns()
            post(connection, data, "n-quads")
            elapsed += (perf_counter_ns() - start) // 1000
    if count != meta["triples"] or h.hexdigest() != meta["sha256"]:
        raise ValueError("unexpected source")
    queries = {}
    for key, expected in sorted(meta["queries"].items()):
        body = (path / "queries" / (key + ".rq")).read_bytes()
        if sha256(body).hexdigest() != expected:
            raise ValueError("unexpected SPARQL")
        queries[key] = body
    if len(queries) != 14:
        raise ValueError("incomplete query set")
    load = dict(triples=count, sha256=h.hexdigest(), us=elapsed)
    probe = b"SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }"
    try:
        raw = post(connection, probe, "sparql-query")
    except RuntimeError as error:
        if not hasattr(start_server, "diagnose") or "HTTP 500" not in str(error):
            raise
        # A failed auxiliary check is a separate observation. Keep all 14 queries.
        load["count_error"] = start_server.diagnose(probe)
        print("auxiliary COUNT failed", load["count_error"], flush=True)
    else:
        value, = ox.parse_query_results(raw, format=ox.QueryResultsFormat.JSON)
        load["observed"] = int(value["n"].value)
        if load["observed"] != count:
            raise ValueError("incorrect fixture size")
    return queries, load


def metrics(c, name):
    return oc.metrics(c) if name == "rustfs" else {}


def measure(name, clients, procs, queries, post, answer, reference, run, label):
    c = clients[0]
    records = []
    with oc.resources(procs) as stats:
        for q, body in queries.items():
            prev = metrics(c, name)
            start = perf_counter_ns()
            try:
                value = post(c, body, "sparql-query")
            except Exception:
                print("failed query", name, run, label, q, flush=True)
                raise
            us = (perf_counter_ns() - start) // 1000
            counters = {k: v-prev[k] for k, v in metrics(c, name).items()}
            result = answer(value, q == "full")
            if q in reference:
                expected = reference[q]
                if any(expected.get(k) != v for k, v in result.items()):
                    raise ValueError(f"answer mismatch {name} {q}: {result}, expected {expected}")
            else:
                reference[q] = result
            records.append(dict(query=q, us=us, bytes=len(value), answer=result, metrics=counters))
            del value
    print(label, name, run, round(sum(v["us"] for v in records) / 1000, 2), "ms", flush=True)
    return dict(backend=name, run=run, suite=label, resources=stats, queries=records)


def reads(args, api):
    paths = [(args.lubm, "lubm1"), (args.lubm / "ten", "lubm10")] if args.suite == "lubm" else [(None, "agents")]
    for path, label in paths:
        reference = (json.loads((path / "answers.json").read_text()) if path else
                     {"full": dict(rows=203882, digest=oc.ANSWER)})
        for name in args.engines:
            f = args.work / f"{name}-{label}.jsonl"
            if f.exists():
                completed = list(map(json.loads, f.read_text().splitlines()))
                if [r["run"] for r in completed] != list(range(args.rounds+1)):
                    raise ValueError(f"incomplete file {f}")
                continue
            print("loading", name, label, flush=True)
            with api.fresh(name, args.work, allow_counts=True) as (start, cleanup):
                with start() as (procs, clients), oc.resources(procs) as stats:
                    if path:
                        queries, load = create_fixture(path, clients[0], api.post, start)
                    else:
                        batches = oc.history(args.work / "inputs")
                        replay = oc.replay if name == "rustfs" else lambda b, c: oc.drive(b, c, api.submit)
                        load = dict(us=replay(batches, clients)["us"], sha256=oc.INPUT)
                        queries = {
                            "full": api.FULL.encode(),
                            "count": f"SELECT (COUNT(*) AS ?n) WHERE {{ GRAPH {api.GRAPH} {{ ?s ?p ?o }} }}".encode(),
                            "by_predicate": f"SELECT ?p (COUNT(*) AS ?n) WHERE {{ GRAPH {api.GRAPH} {{ ?s ?p ?o }} }} GROUP BY ?p".encode(),
                            "type": f"SELECT ?s ?t WHERE {{ GRAPH {api.GRAPH} {{ ?s a ?t }} }}".encode()
                        }
                print("loaded", label, name, load, flush=True)
                # Stop the writer and start a new process on the persisted database.
                # The local storage process and OS caches are not reset.
                with start() as (procs, clients):
                    data = [measure(name, clients, procs, queries, api.post, api.answer, reference, r, label)
                            for r in range(args.rounds+1)]
            for row in data:
                api.save(f, dict(load=dict(**load, resources=stats), **cleanup, **row))


def counters(args, api):
    variants = args.engines + (["oxigraph-serial"] if "oxigraph" in args.engines else [])
    for name in variants:
        f = args.work / f"{name}-counter.jsonl"
        for n in args.clients:
            for r in range(args.rounds):
                if f.exists() and any((x["run"], x["clients"]) == (r+1, n)
                                      for x in map(json.loads, f.read_text().splitlines())):
                    continue
                with api.fresh(name, args.work) as (start, cleanup):
                    with start(n) as (procs, clients):
                        api.post(clients[0], b"INSERT DATA { <urn:counter> <urn:value> 0 }", "sparql-update")
                        before = metrics(clients[0], name)
                        with oc.resources(procs) as stats:
                            jobs = [[(i, INCREMENT) for i in range(1, 137)]]
                            row = oc.drive(jobs, clients, oc.submit if name == "rustfs" else api.submit)
                        delta = {k: v-before[k] for k, v in metrics(clients[0], name).items()}
                        raw = api.post(clients[0], b"SELECT ?n WHERE { <urn:counter> <urn:value> ?n }", "sparql-query")
                        values = sorted(int(v["n"].value) for v in ox.parse_query_results(
                            raw, format=ox.QueryResultsFormat.JSON))
                        value = values[0] if len(values) == 1 else values
                print("counter", name, n, r+1, round(row["tx_s"], 2), "final", value, flush=True)
                api.save(f, dict(backend=name, run=r+1, clients=n, resources=stats,
                                 after=value, metrics=delta, **cleanup, **row))


def scale(args, api):
    """The same five SPARQL Update bodies and three SELECTs as streaming-read.json."""
    from dkg_read import CASES, REFERENCE, integer
    from dkg_insert import digest
    from dkg_scale import fixture, groups

    normal = groups()
    for case in CASES:
        pin = REFERENCE["pins"][case]
        blocks = fixture(case, groups(True) if case == "large" else normal)
        data = b"INSERT DATA {" + b"".join(
            f" GRAPH {g} {{\n".encode() + body + b"}" for g, body in blocks.items()
        ) + b" }"
        if sha256(data).hexdigest() != pin["request"]:
            raise ValueError("unexpected DKG batch")
        for r in range(args.rounds):
            j = (r + CASES.index(case)) % len(args.engines)
            for name in args.engines[j:] + args.engines[:j]:
                file = args.work / (name + "-scale.jsonl")
                if file.exists() and any((x["run"], x["case"]) == (r+1, case)
                                         for x in map(json.loads, file.read_text().splitlines())):
                    continue
                print("starting", name, case, r+1, flush=True)
                with api.fresh(name, args.work) as (start, cleanup):
                    with start() as (procs, clients):
                        c = clients[0]
                        before = metrics(c, name)
                        with oc.resources(procs) as stats:
                            begin = perf_counter_ns()
                            api.post(c, data, "sparql-update", 1)
                            us = (perf_counter_ns() - begin) // 1000
                        delta = {k: v-before[k] for k, v in metrics(c, name).items()}
                    results = []
                    with start() as (procs, clients), oc.resources(procs) as read_stats:
                        c = clients[0]
                        for repeat in range(2):
                            for q in ("full", "name", "group"):
                                query = REFERENCE["queries"][q].encode()
                                before = metrics(c, name)
                                begin = perf_counter_ns()
                                raw = api.post(c, query, "sparql-query")
                                duration = (perf_counter_ns() - begin) // 1000
                                io = {k: v-before[k] for k, v in metrics(c, name).items()}
                                bindings = ox.parse_query_results(raw, format=ox.QueryResultsFormat.JSON)
                                cols = {"full": ("g", "s", "p", "o"), "name": ("g", "s", "name"),
                                        "group": ("g", "n", "chars")}[q]
                                if sorted(v.value for v in bindings.variables) != sorted(cols):
                                    raise ValueError("unexpected columns")
                                rows = [[str(row[k]) for k in cols] for row in bindings]
                                if q == "group":
                                    rows = [[g, integer(n), integer(chars)] for g, n, chars in rows]
                                checksum = digest(rows)
                                if checksum != pin[q]:
                                    raise ValueError(f"{name} {case} {q} mismatch {checksum} rows={len(rows)}")
                                results.append(dict(query=q, repeat=repeat, us=duration, metrics=io,
                                                    bytes=len(raw), rows=len(rows), sha256=checksum))
                                del rows, raw, bindings
                api.save(file, dict(backend=name, case=case, run=r+1, resources=stats, metrics=delta,
                                    request=pin["request"], us=us, read_resources=read_stats,
                                    queries=results, **cleanup))
                print("verified", name, case, r+1, round(us/1000, 2), "ms", flush=True)
