"""Compare live HTTP process memory across 50 workloads on isolated stores."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import ctypes
from hashlib import sha256
from itertools import islice
import json
from pathlib import Path
import threading
from time import perf_counter_ns, sleep

from read_ablation import api, oc, resource, delta, read_metrics
from dkg_read import REFERENCE
from dkg_insert import digest as scale_digest
from dkg_scale import groups, fixture

MIB = 1 << 20
NQ = "n-quads"
UPDATE = "sparql-update"
QUERY = "sparql-query"
SELECT_ALL = REFERENCE["queries"]["full"].encode()
COUNT = f"SELECT (COUNT(*) AS ?n) WHERE {{ GRAPH {api.GRAPH} {{ ?s ?p ?o }} }}".encode()
ENGINES = ("rustfs", "oxigraph")


class Sampling:
    def __init__(self, procs):
        self.procs = procs
        self.samples = []
        self.stop = threading.Event()

    def snap(self):
        values = {}
        for name, proc in self.procs.items():
            v = (ctypes.c_uint64 * 5)()
            if sample(proc.pid, v):
                raise RuntimeError("process sample failed")
            values[name] = list(v)
        values["combined"] = list(map(sum, zip(*values.values())))
        return values

    def watch(self):
        while not self.stop.wait(.01):
            self.samples.append(self.snap())

    def run(self, action):
        self.samples.append(self.snap())
        with ThreadPoolExecutor(1) as pool:
            task = pool.submit(self.watch)
            try:
                start = perf_counter_ns()
                response = action()
                elapsed = (perf_counter_ns() - start) // 1000
            finally:
                self.stop.set()
                task.result()
        self.samples.append(self.snap())
        sleep(.25)
        settled = self.snap()
        result = {}
        for name, at_rest in settled.items():
            before, end = self.samples[0][name], self.samples[-1][name]
            result[name] = dict(before=before[0], rss=max(x[name][0] for x in self.samples),
                                end=end[0], idle=at_rest[0], footprint=max(x[name][1] for x in self.samples),
                                idle_footprint=at_rest[1], read=end[2]-before[2], written=end[3]-before[3],
                                cpu_kticks=(end[4]-before[4])//1000)
        return response, dict(us=elapsed, samples=len(self.samples), resources=result)


def request_group(conns, requests):
    if len(requests) == 1:
        return [api.post(conns[0], *requests[0])]
    barrier = threading.Barrier(len(requests), timeout=30)
    def send(pair):
        c, job = pair
        barrier.wait()
        return api.post(c, *job)
    with ThreadPoolExecutor(len(requests)) as pool:
        return list(pool.map(send, zip(conns, requests)))


class Trial:
    def __init__(self, name, procs, clients, path):
        self.name, self.procs, self.clients, self.path = name, procs, clients, path

    def case(self, number, label, kind, action, check=None, expected=None, triples=False, operations=1):
        before = read_metrics(self.clients[0]) if self.name == "rustfs" else {}
        data, row = Sampling(self.procs).run(action)
        after = read_metrics(self.clients[0]) if self.name == "rustfs" else {}
        io = delta(before, after)
        if io.get("errors", 0) or io.get("rejected", 0):
            raise RuntimeError(f"server error in case {number}")
        answers = [api.answer(body, triples) for body in data if body]
        if 26 <= number <= 35 and kind == "read":
            from pyoxigraph import parse_query_results, QueryResultsFormat
            rows = parse_query_results(data[0], format=QueryResultsFormat.JSON)
            checksum = scale_digest([[str(row[k]) for k in ("g","s","p","o")] for row in rows])
            if checksum != expected:
                raise ValueError(f"export mismatch in {number}")
            expected = None
        if check:
            answers.append(api.answer(api.post(self.clients[0], check, QUERY)))
        if not answers or (expected and any(answer != expected for answer in answers)):
            raise ValueError(f"reference mismatch in {number}")
        app = row["resources"]["s3graph" if self.name == "rustfs" else "oxigraph"]
        print(self.name, number, label, round(row["us"]/1000), "ms", round(app["rss"]/MIB,1),
              "MiB", round(app["idle"]/MIB,1), "idle", flush=True)
        api.save(self.path, dict(engine=self.name, id=number, label=label, kind=kind, requests=operations,
                                 answers=answers, response_bytes=sum(map(len,data)), io=io, **row))

    def read(self, i, label, query, n=1, **kwargs):
        self.case(i, label, "read", lambda: request_group(self.clients, [(query,QUERY)]*n),
                  operations=n, **kwargs)

    def write(self, i, label, requests, check, kind="write"):
        self.case(i, label, kind, lambda: request_group(self.clients, requests), check, operations=len(requests))


def agents(t, inp, replay_only=False):
    ref = resource.expected("rustfs", "agents")
    def replay():
        if t.name == "rustfs":
            oc.replay(inp, t.clients)
        else:
            oc.drive(inp, t.clients, api.submit)
        return []
    t.case(1, "DKG replay, 8 writers", "write", replay, COUNT, ref["count"], operations=136)
    if replay_only:
        t.read(6, "Export 203,882 triples", api.FULL.encode(), expected=ref["full"], triples=True)
        return
    t.read(2, "Graph count, 8 readers", COUNT, 8, expected=ref["count"])
    t.read(3, "Scan count, 8 readers", COUNT.replace(b"COUNT(*)", b"COUNT(?s)"), 8, expected=ref["count"])
    def read(i, label, select, pattern, suffix="", expected=None):
        q = f"SELECT {select} WHERE {{ GRAPH {api.GRAPH} {{ {pattern} }} }} {suffix}".encode()
        t.read(i, label, q, expected=expected)
    read(4, "Count by predicate", "?p (COUNT(*) AS ?n)", "?s ?p ?o", "GROUP BY ?p", ref["by_predicate"])
    read(5, "RDF types", "?s ?t", "?s a ?t", expected=ref["type"])
    t.read(6, "Export 203,882 triples", api.FULL.encode(), expected=ref["full"], triples=True)
    read(7, "Distinct subjects", "(COUNT(DISTINCT ?s) AS ?n)", "?s ?p ?o")
    read(8, "Highest fan-out", "?s (COUNT(*) AS ?n)", "?s ?p ?o", "GROUP BY ?s ORDER BY DESC(?n) ?s LIMIT 100")
    read(9, "Literal filter", "(COUNT(*) AS ?n)", "?s ?p ?o FILTER(isLiteral(?o))")
    read(10, "IRI object projection", "DISTINCT ?p", "?s ?p ?o FILTER(isIRI(?o))")


def lubm(t, path):
    meta = json.loads((path / "input.json").read_bytes())
    def load():
        h = sha256()
        with (path / "common.nt").open("rb") as f:
            while True:
                data = b"".join(islice(f, 175000))
                if not data:
                    break
                h.update(data)
                api.post(t.clients[0], data, NQ)
        assert h.hexdigest() == meta["sha256"]
        return []
    expected = dict(columns=["n"], rows=1, sha256=api.digest(["n"], [[
        '"%d"^^<http://www.w3.org/2001/XMLSchema#integer>' % meta["triples"]]]))
    t.case(11, "LUBM 10 import", "write", load, b"SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }",
           expected, operations=(meta["triples"]+174999)//175000)
    ref = resource.expected("rustfs", "lubm10")
    for i,q in enumerate(sorted(meta["queries"]),12):
        text = (path / "queries" / (q+".rq")).read_bytes()
        assert sha256(text).hexdigest() == meta["queries"][q]
        t.read(i, "LUBM 10 " + q.upper(), text, expected=ref[q])


def restart(t, suite):
    if suite == "agents":
        ref = resource.expected("rustfs", "agents")
        t.read(102, "After restart, graph count", COUNT, 8, expected=ref["count"])
        t.read(106, "After restart, export", api.FULL.encode(), expected=ref["full"], triples=True)
    else:
        q = (args.lubm / "queries/q08.rq").read_bytes()
        t.read(119, "After restart, LUBM Q8", q, expected=resource.expected("rustfs","lubm10")["q08"])


def run(name, suite, path):
    if path.exists():
        raise RuntimeError(f"refusing to overwrite {path}")
    inp = oc.history(args.work / "inputs") if suite in ("agents", "replay") else None
    with api.fresh(name, args.work) as (start, cleanup):
        with start(8) as (procs, clients):
            trial = Trial(name, procs, clients, path)
            if suite in ("agents", "replay"):
                agents(trial, inp, replay_only=suite == "replay")
            elif suite == "lubm":
                lubm(trial, args.lubm)
            elif suite == "updates":
                updates(trial)
            elif suite == "uploads":
                uploads(trial)
            else:
                scale(trial, suite)
            if suite == "agents" and args.idle:
                # Sample inactivity separately. Do not issue a query or poll /metrics.
                start_wait = perf_counter_ns()
                for sec in (1, 5, 15, 30):
                    sleep(max(0, sec - (perf_counter_ns()-start_wait)/1e9))
                    snap = Sampling(procs).snap()
                    api.save(args.work/f"idle-{args.round}-{name}.jsonl",
                             dict(seconds=sec, memory={k:v[:2] for k,v in snap.items()}))
        if suite in ("agents","lubm"):
            with start(8) as (procs, clients):
                restart(Trial(name, procs, clients, path), suite)
        disk = resource.snapshot(start, name)
    if name == "rustfs":
        assert cleanup["remaining"] == 0
    api.save(path, dict(disk=disk, **cleanup))


def scale(t, case):
    labels = {"base":"804 triples", "single":"80,400 in one graph", "split":"100 distinct graphs",
              "replicas":"100 replica graphs", "large":"Long literals, 50.58 MB"}
    i = 26 + 2*list(labels).index(case)
    blocks = fixture(case, groups(case == "large"))
    request = b"INSERT DATA {" + b"".join(
        f" GRAPH {g} {{\n".encode() + body + b"}" for g, body in blocks.items()) + b" }"
    pin = REFERENCE["pins"][case]
    if sha256(request).hexdigest() != pin["request"]:
        raise ValueError("input changed")
    check = b"SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }"
    t.write(i, "Insert / " + labels[case], [(request, UPDATE)], check)
    t.read(i+1, "Export / " + labels[case], SELECT_ALL, expected=pin["full"])


def uploads(t):
    """Eight simultaneous copies of the pinned long input in distinct graphs."""
    (graph, data), = fixture("large", groups(True)).items()
    request = f"INSERT DATA {{ GRAPH {graph} {{\n".encode() + data + b"} }"
    assert sha256(request).hexdigest() == REFERENCE["pins"]["large"]["request"]
    graphs = [graph.replace("insert", f"bulk{i:02d}") for i in range(8)]
    jobs = [(request.replace(graph.encode(), g.encode(), 1), UPDATE) for g in graphs]
    check = b"SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g"
    # Bound client sends on macOS. Keep a fixed Content-Length for both builds.
    barrier = threading.Barrier(8, timeout=30)
    def send(job):
        client, (body, _) = job
        headers = {"Content-Type": "application/sparql-update", "Content-Length": str(len(body))}
        chunks = (memoryview(body)[i:i+32768] for i in range(0, len(body), 32768))
        barrier.wait()
        client.request("POST", "/update", chunks, headers)
        response = client.getresponse()
        result = response.read()
        assert response.status == 204, response.status
        return result
    def wave():
        with ThreadPoolExecutor(8) as pool:
            return list(pool.map(send, zip(t.clients, jobs)))
    t.case(201, "Eight concurrent 50.58 MB inserts", "write", wave, check, operations=8)
    del jobs
    exports = []
    for g in graphs:
        q = f"SELECT ?s ?p ?o WHERE {{ GRAPH {g} {{ ?s ?p ?o }} }}".encode()
        value = api.answer(api.post(t.clients[0], q, QUERY), True)
        assert value["rows"] == 80400 and (not exports or value == exports[0])
        exports.append(value)
    api.save(t.path, dict(exports=exports, input_bytes=8*len(request)))


def updates(t):
    # Deterministic, disjoint writers. The four concurrent reads see the
    # same fixed graph under every valid ordering of the writes.
    def graph(g):
        return f"SELECT ?s ?p ?o WHERE {{ GRAPH <urn:{g}> {{ ?s ?p ?o }} }}".encode()

    def set_data(items, g):
        return ("INSERT DATA {GRAPH <urn:" + g + "> {" + "".join(items) + "}}").encode()

    main = graph("main")
    side = graph("side")
    def quads():
        for x in range(6000):
            for p, obj in [("next", f"<urn:s{(x+1)%6000}>"), ("team",f"<urn:t{x%60}>"),
                           ("value", f'"{x}"^^<http://www.w3.org/2001/XMLSchema#integer>')]:
                yield f"<urn:s{x}> <urn:{p}> {obj} <urn:main> .\n"
            if x % 3 == 0:
                yield f'<urn:s{x}> <urn:label> "item {x}"@en <urn:main> .\n'
    t.write(36, "N-Quads import", [("".join(quads()).encode(),NQ)], main)
    def edges(offset, end):
        return [f"<urn:s{x}> <urn:next> <urn:s{(x+1)%6000}> ." for x in range(offset,end)]
    t.write(37, "8 duplicate inserts", [(set_data(edges(500*i,500*i+500),"main"),UPDATE)
                                       for i in range(8)], main)
    def overlap(i):
        return edges(i*500,i*500+500) + [f"<urn:s{x}> <urn:rank> {x} ." for x in range(i*500,i*500+500)]
    t.write(38, "8 half-overlapping inserts", [(set_data(overlap(i),"main"),UPDATE) for i in range(8)], main)
    joined = b"SELECT ?s ?v WHERE { GRAPH <urn:main> { ?s <urn:value> ?v FILTER(?v < 50) } }"
    jobs = [(joined, QUERY)]*4 + [(set_data([f"<urn:s{x}> <urn:flag> true ."
                      for x in range(i*250,i*250+250)], "side"),UPDATE) for i in range(4)]
    t.write(39, "4 readers with 4 writers", jobs, side, "mixed")
    delete = ("DELETE DATA {GRAPH <urn:main> {" + "".join(
        f"<urn:s{x}> <urn:rank> {x} ." for x in range(500))+"}}").encode()
    t.write(40, "Delete 500 triples", [(delete,UPDATE)], main)
    change = b"""DELETE { GRAPH <urn:main> { ?s <urn:value> ?v } }
                  INSERT { GRAPH <urn:main> { ?s <urn:value> ?n } }
                  WHERE { GRAPH <urn:main> { ?s <urn:value> ?v FILTER(?v < 500) }
                          BIND(?v + 10000 AS ?n) }"""
    t.write(41, "Replace 500 values", [(change,UPDATE)], main)
    t.read(42, "Two-hop path", b"SELECT ?s ?z WHERE {GRAPH <urn:main> {?s <urn:next>/<urn:next> ?z}}")
    t.read(43, "Optional labels", b"SELECT ?s ?label WHERE {GRAPH <urn:main> {VALUES ?team {<urn:t2> <urn:t3>} ?s <urn:team> ?team OPTIONAL {?s <urn:label> ?label}}}")
    t.read(44, "Union of teams", b"SELECT ?s WHERE {GRAPH <urn:main> {{?s <urn:team> <urn:t6>} UNION {?s <urn:team> <urn:t7>}}}")
    t.read(45, "Missing ranks", b"SELECT ?s WHERE {GRAPH <urn:main> {?s <urn:value> ?v MINUS {?s <urn:rank> ?r}}}")
    t.read(46, "Join across graphs", b"SELECT ?s ?v WHERE {GRAPH <urn:main> {?s <urn:value> ?v} GRAPH <urn:side> {?s <urn:flag> true}}")
    t.read(47, "Team totals and minimum", b"SELECT ?t (SUM(?v) AS ?total) (MIN(?v) AS ?min) WHERE {GRAPH <urn:main> {?s <urn:team> ?t . ?s <urn:value> ?v}} GROUP BY ?t")
    t.write(48, "Clear side graph", [(b"CLEAR GRAPH <urn:side>",UPDATE)],side)
    t.write(49, "Delete labels by pattern", [(b"DELETE WHERE {GRAPH <urn:main> {?s <urn:label> ?label}}",UPDATE)],main)
    t.read(50, "Export after mutations", SELECT_ALL)


def main():
    global args, sample
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("work", type=Path)
    p.add_argument("--lubm", type=Path, default=Path("work/lubm/ten"))
    p.add_argument("--suites", nargs="+", default=["agents","lubm","base","single","split","replicas","large","updates"])
    p.add_argument("--idle", action="store_true")
    p.add_argument("--round", type=int, default=1)
    p.add_argument("--engines", nargs="+", default=list(ENGINES))
    args = p.parse_args()
    args.work = args.work.resolve()
    api.EXE = args.work/"s3graph"
    sample = ctypes.CDLL(str(args.work/"lifecycle.dylib")).lifecycle_sample
    tick = (ctypes.c_uint32*2)()
    if ctypes.CDLL(None).mach_timebase_info(tick):
        raise RuntimeError("missing Mach timebase")
    (args.work / "timebase.json").write_text(json.dumps(list(tick)))
    sample.argtypes = [ctypes.c_int,ctypes.POINTER(ctypes.c_uint64)]
    for i,suite in enumerate(args.suites):
        for name in (args.engines if (i+args.round)%2 else args.engines[::-1]):
            print("load", args.round, name, suite, flush=True)
            run(name, suite, args.work/f"{args.round}-{suite}-{name}.jsonl")


if __name__ == "__main__":
    main()
