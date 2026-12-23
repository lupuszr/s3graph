"""Run each engine separately with identical SPARQL bytes and policy."""
from pathlib import Path
import hashlib
import json
import os
import subprocess
import sys
import time

import psutil
from reference import digest

BIN = Path(os.environ["CARGO_TARGET_DIR"]) / "release"
ENGINES = ["s3graph", "oxigraph", "blazegraph"]
COMMANDS = {
    "s3graph": [str(BIN / "sg-lubm")],
    "oxigraph": [str(BIN / "oxi-lubm")],
    "blazegraph": [
        "java", "-Xms12m", "-Xmx96m", "-Xss512k", "-XX:+UseSerialGC",
        "-XX:ActiveProcessorCount=2", "-XX:MaxDirectMemorySize=40m",
        "-Dlog4j.configuration=file:" + os.environ["HARNESS"] + "/log4j.properties",
        "-cp", ".:" + os.environ["BLAZE_JAR"], "BlazeLubm",
    ],
}
LIMIT = 256 << 20
TIMEOUT = 120
ANSWERS = json.loads(Path("answers.json").read_bytes())
IDS = sorted(ANSWERS)
SOURCE = json.loads(Path("input.json").read_bytes())
SCALE = SOURCE.get("universities", 1)
assert SCALE in (1, 10)
assert all(("published" in ref) == (SCALE == 1) for ref in ANSWERS.values())


def check_input():
    source = SOURCE
    checksum = hashlib.sha256()
    with open("common.nt", "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            checksum.update(chunk)
    assert checksum.hexdigest() == source["sha256"]
    assert len(IDS) == 14 and IDS == sorted(source["queries"])
    for q in IDS:
        assert hashlib.sha256(Path(f"queries/{q}.rq").read_bytes()).hexdigest() == source["queries"][q]
    sizes = json.loads(Path("sizes.json").read_bytes())
    assert sizes["triples"] == source["triples"] == int(Path("oxi-count.txt").read_text())
    assert int(Path("blaze-count.txt").read_text()) == source["triples"]
    files = {
        "s3graph": [f for f in Path("snapshot").iterdir() if f.name != "sizes.json"],
        "oxigraph": [f for f in Path("rocks").rglob("*") if f.is_file()],
        "blazegraph": [Path("blaze.jnl")],
    }
    sizes = {k: {"logical": sum(p.stat().st_size for p in files[k]),
                 "allocated": sum(p.stat().st_blocks * 512 for p in files[k])}
             for k in files}
    Path("storage.json").write_text(json.dumps(sizes, indent=2) + "\n")


def worker(engine, queries, trial, series):
    extra = ["--large-results"] if SCALE == 10 and engine in ("s3graph", "lateral", "hash") else []
    args = COMMANDS[engine] + extra + [f"queries/{q}.rq" for q in queries]
    record = dict(engine=engine, series=series, trial=trial, order=queries, runs=[])
    high = 0
    error = None
    with open("last.out", "wb") as out, open("last.err", "wb") as err:
        start = time.monotonic()
        p = subprocess.Popen(args, stdout=out, stderr=err, stdin=subprocess.DEVNULL)
        proc = psutil.Process(p.pid)
        while True:
            pid, status, usage = os.wait4(p.pid, os.WNOHANG)
            if pid:
                p.returncode = os.waitstatus_to_exitcode(status)
                break
            try:
                high = max(high, proc.memory_info().rss)
            except psutil.NoSuchProcess:
                continue
            if error is None:
                if high > LIMIT:
                    error = "memory"
                elif time.monotonic() - start > TIMEOUT:
                    error = "timeout"
                if error:
                    p.kill()
            time.sleep(.002)
    # macOS reports ru_maxrss in bytes, Linux in KiB.
    high = max(high, int(usage.ru_maxrss) * (1 if sys.platform == "darwin" else 1024))
    record["peak_bytes"] = high
    record["status"] = p.returncode
    if high > LIMIT:
        error = "memory"
    if p.returncode and not error:
        error = "worker"
    lines = Path("last.out").read_bytes().splitlines()
    if lines:
        record["open_ms"] = int(lines[0]) / 1e6
    for i, (name, line) in enumerate(zip(queries, lines[1:])):
        try:
            ns, names, rows, io = json.loads(line)
        except json.JSONDecodeError:
            error = error or "protocol"
            break
        ref = ANSWERS[name]
        sha = digest(names, rows)
        good = (names == ref["columns"] and len(rows) == ref["rows"] == ref.get("published", len(rows))
                and sha == ref["sha256"])
        result = dict(query=name, query_ms=ns / 1e6, rows=len(rows), sha256=sha, verified=good)
        if io is not None:
            result["io"] = io
        record["runs"].append(result)
        if not good:
            error = error or "answer"
    if len(lines) != 1 + len(queries):
        error = error or "incomplete"
    if error:
        record["error"] = error
        path = f"{series}-{engine}-{trial}-{queries[0]}"
        for ext in ["out", "err"]:
            Path(f"last.{ext}").rename(path + "." + ext)
    print(json.dumps(record, separators=(",", ":")), flush=True)


def rotate(items, n):
    cut = n % len(items)
    return items[cut:] + items[:cut]


if __name__ == "__main__":
    if sys.argv[1:] == ["--plans"]:
        ENGINES = ["s3graph", "lateral", "hash", "oxigraph", "blazegraph"]
        COMMANDS.update(s3graph=["./default-lubm"], lateral=["./default-lubm", "--static"],
                        hash=["./hash-lubm"])
    elif sys.argv[1:]:
        raise SystemExit("usage: run.py [--plans]")
    check_input()
    for trial in range(1, 6):
        order = rotate(IDS, 3 * (trial - 1))
        for i, name in enumerate(order):
            for engine in rotate(ENGINES, trial - 1 + i):
                worker(engine, [name, name], trial, "pair")
        for engine in rotate(ENGINES, trial - 1):
            worker(engine, order + order, trial, "session")
        print(f"Completed trial {trial}", file=sys.stderr, flush=True)
