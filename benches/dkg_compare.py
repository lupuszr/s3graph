"""Local, fresh-process DKG query pairs. Timers live inside each engine runner."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import psutil
from pyoxigraph import RdfFormat, parse

BENCHES = Path(__file__).resolve().parent
INPUT = Path(os.environ["DKG_INPUT"]).resolve()
JAR = Path(os.environ["BLAZE_JAR"]).resolve() if "BLAZE_JAR" in os.environ else None
LIMIT = 256 << 20
CASES = {
    "fixed": (["s", "name"], 101,
              "ec5e2e97dfd57f3a95dbae291ec97b2f07517a324dceaee9df33175edd61269f",
              "15247a2c20e8621ee3ddaa73f87a041671a5165b25a5f6d5ded262dafe5c893d"),
    "variable": (["g", "s", "name"], 1645,
                 "239ede4d3363b5bd8ad6d76070a3e3c2902fd24fdab072b85007933c7bc83b73",
                 "81df32fed42a21f86057bd9cb0e447ffc5f027aea5634a2316d1ec794c1d4600"),
}
MODES = ["loose-text", "packed-text", "oxigraph", "blazegraph",
         "loose-prepared", "packed-prepared", "packed-split"]


def command(engine, case):
    query = str(INPUT / (case + ".rq"))
    if hashlib.sha256(Path(query).read_bytes()).hexdigest() != CASES[case][2]:
        raise ValueError("unexpected SPARQL")
    if engine == "blazegraph":
        return [
            "java", "-Xms12m", "-Xmx96m", "-Xss512k", "-XX:+UseSerialGC",
            "-XX:ActiveProcessorCount=2", "-XX:MaxDirectMemorySize=40m",
            "-Dbenchmark.quads=true",
            "-Dlog4j.configuration=file:" + str(BENCHES / "lubm/log4j.properties"),
            "-cp", os.pathsep.join([".", str(JAR)]), "BlazeLubm", query, query,
        ]
    if engine == "oxigraph":
        return [os.environ["OXI_BIN"], query, query]
    store, mode = engine.split("-")
    return [os.environ["DKG_BIN"], "pair-" + case, mode, str(INPUT), store]


def canonical(term):
    # Decode Java's N-Triples escaping outside the measurement. These two
    # projections contain no blank nodes and no unbound values.
    triple = next(parse(("<urn:a> <urn:b> " + term + " .").encode(),
                        format=RdfFormat.N_TRIPLES))
    return str(triple.object)


class WorkerBudgetExceeded(RuntimeError):
    def __init__(self, peak):
        super().__init__(f"worker exceeded its RSS budget ({peak} bytes)")
        self.peak = peak


class WorkerFailed(RuntimeError):
    def __init__(self, command, peak, code):
        super().__init__((command, peak, code))
        self.peak = peak


def measure(args, cwd=None, *, budget=LIMIT, cleanup=False, errors=None):
    with tempfile.TemporaryFile() as out:
        p = subprocess.Popen(args, cwd=cwd, stdout=out, stderr=errors, stdin=subprocess.DEVNULL)
        proc = psutil.Process(p.pid)
        start = time.monotonic()
        high = 0
        while True:
            pid, status, usage = os.wait4(p.pid, os.WNOHANG)
            if pid:
                p.returncode = os.waitstatus_to_exitcode(status)
                break
            try:
                high = max(high, proc.memory_info().rss)
            except psutil.NoSuchProcess:
                continue
            # Remote workers must finish deleting their private S3 prefixes.
            # Reject the measurement afterwards if the worker exceeded its budget.
            if high > budget and not cleanup:
                p.kill()
                p.wait()
                raise WorkerBudgetExceeded(high)
            if time.monotonic() - start > 120 and not cleanup:
                p.kill()
                p.wait()
                raise RuntimeError((args[0], "worker budget exceeded"))
            time.sleep(.002)
        high = max(high, usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024))
        if high > budget:
            raise WorkerBudgetExceeded(high)
        if p.returncode:
            raise WorkerFailed(args[0], high, p.returncode)
        out.seek(0)
        return high, out.read().splitlines()


def worker(engine, case, trial):
    high, (opening, first, repeat) = measure(command(engine, case))
    expected, count, _, digest = CASES[case]
    results = []
    for line in (first, repeat):
        ns, columns, rows, io = json.loads(line)
        if engine == "blazegraph":
            rows = [[canonical(v) for v in row] for row in rows]
        sha = hashlib.sha256(json.dumps(sorted(rows)).encode()).hexdigest()
        if columns != expected or len(rows) != count or sha != digest:
            raise ValueError((engine, case, columns, len(rows), sha))
        results.append(dict(ns=ns, rows=len(rows), sha256=sha, io=io))
    return dict(engine=engine, case=case, trial=trial, peak_bytes=high,
                open_ns=int(opening), runs=results)


if __name__ == "__main__":
    if JAR is None or hashlib.sha256(JAR.read_bytes()).hexdigest() != (
            "930c38b5bce7c0ae99701c1f6ef3057c52f3f385d938e1397a3e05561c7df5de"):
        raise ValueError("unexpected Blazegraph jar")
    for trial in range(len(MODES)):
        for case in list(CASES)[::(-1 if trial % 2 else 1)]:
            for engine in MODES[trial:] + MODES[:trial]:
                row = worker(engine, case, trial + 1)
                print(json.dumps(row, separators=(",", ":")), flush=True)
