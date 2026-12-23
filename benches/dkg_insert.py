"""Same INSERT DATA bytes and fresh database copies for each API commit series."""
from pathlib import Path
import hashlib
import json
import os
import subprocess
import sys
import tempfile

from pyoxigraph import RdfFormat, parse
from dkg_compare import INPUT, JAR, BENCHES, canonical, measure

GRAPH = "<urn:s3graph:benchmark:insert>"
VERIFY = f"SELECT ?s ?p ?o WHERE {{ GRAPH {GRAPH} {{ ?s ?p ?o }} }}"
BASE = Path.cwd()


def digest(rows):
    return hashlib.sha256(json.dumps(sorted(rows)).encode()).hexdigest()


def clone(name, dest):
    # A disposable copy is required even for journals opened in read-only mode.
    flags = "-cR" if sys.platform == "darwin" else "-R"
    subprocess.run(["cp", flags, str(BASE / name), str(dest / name)], check=True)


def embedded(engine, dest, heap=96, direct=40):
    if engine == "oxigraph":
        clone("rocks", dest)
        cmd = [str(Path(os.environ["OXI_BIN"]).resolve())]
        return cmd, cmd + ["--insert"]
    if engine != "blazegraph":
        raise ValueError(engine)
    clone("blaze.jnl", dest)
    cmd = ["java", "-Xms12m", f"-Xmx{heap}m", "-Xss512k", "-XX:+UseSerialGC",
           "-XX:ActiveProcessorCount=2", f"-XX:MaxDirectMemorySize={direct}m",
           "-Dbenchmark.quads=true",
           "-Dlog4j.configuration=file:" + str(BENCHES / "lubm/log4j.properties"),
           "-cp", os.pathsep.join([str(BASE), str(JAR)]), "BlazeLubm"]
    return cmd, [cmd[0], "-Dbenchmark.insert=true"] + cmd[1:]


def run(engine, trial, case, data, batches):
    with tempfile.TemporaryDirectory(dir=BASE) as tmp:
        dest = Path(tmp)
        query = dest / "read.rq"
        query.write_text(VERIFY)
        paths = []
        pins = []
        for i in range(batches):
            lines = data[len(data)*i//batches:len(data)*(i+1)//batches]
            body = f"INSERT DATA {{ GRAPH {GRAPH} {{\n" + "".join(lines) + "} }"
            path = dest / f"{i}.ru"
            path.write_text(body)
            paths.append(str(path))
            pins.append(hashlib.sha256(path.read_bytes()).hexdigest())
        if engine in ("oxigraph", "blazegraph"):
            cmd, update = embedded(engine, dest)
        else:
            update = [str(Path(os.environ["DKG_BIN"]).resolve()), "insert-" + engine,
                      str(BASE / "packed"), str(query)]
        high, output = measure(update + paths, dest)
        opening = int(output[0])
        if engine in ("blazegraph", "oxigraph"):
            elapsed = list(map(int, output[1:]))
            ops = [None] * batches
            _, (_, result) = measure(cmd + [str(query)], dest)
        else:
            elapsed, ops = zip(*(json.loads(line) for line in output[1:-1]))
            result = output[-1]
        _, columns, rows, _ = json.loads(result)
        if engine == "blazegraph":
            rows = [[canonical(v) for v in row] for row in rows]
        expected = [[str(t.subject), str(t.predicate), str(t.object)]
                    for t in parse("".join(data).encode(), format=RdfFormat.N_TRIPLES)]
        if (columns != ["s", "p", "o"] or sorted(rows) != sorted(expected)
                or len(elapsed) != batches or len(rows) != len(data)):
            raise ValueError((case, engine, columns, len(rows), digest(rows), digest(expected)))
        return dict(engine=engine, trial=trial, case=case, open_ns=opening,
                    commit_ns=elapsed, operations=ops, worker_peak=high, rows=len(rows),
                    answer=digest(rows), requests=pins)


if __name__ == "__main__":
    if sys.argv[1:] not in (["disk"], ["minio"], ["rustfs"]):
        sys.exit("choose disk, minio or rustfs")
    src = (INPUT / "nt/0294.nt").read_bytes()
    if hashlib.sha256(src).hexdigest() != "cb6107181ddfc8e0dc50e898c7e0e6ca70340081b9c95393ae71ac51f5b0bfc6":
        raise ValueError("fixture changed")
    rows = src.decode().splitlines(keepends=True)
    engines = ["disk", "oxigraph", "blazegraph"] if sys.argv[1] == "disk" else [sys.argv[1]]
    cases = [("one", rows[:1], 1), ("batch", rows, 1), ("many", rows, 16)]
    for i in range(5):
        j = i % len(engines)
        for name, subset, count in cases[i % 3:] + cases[:i % 3]:
            for e in engines[j:] + engines[:j]:
                item = run(e, i + 1, name, subset, count)
                print(json.dumps(item, separators=(",", ":")), flush=True)
