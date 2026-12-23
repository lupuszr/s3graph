"""Read the five pinned INSERT DATA batches with fresh query workers."""
import argparse
import functools
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from dkg_compare import BENCHES, JAR, canonical, measure
from dkg_insert import digest
from dkg_scale import fixture, groups

REFERENCE = json.loads((BENCHES.parent / "evidence/streaming-read.json").read_text())
CASES = ["base", "single", "split", "replicas", "large"]
QUERIES = ["group", "full", "name"]


def embedded(engine):
    if engine == "oxigraph":
        return [os.environ["OXI_BIN"]]
    if JAR is None or hashlib.sha256(JAR.read_bytes()).hexdigest() != (
            "930c38b5bce7c0ae99701c1f6ef3057c52f3f385d938e1397a3e05561c7df5de"):
        raise ValueError("expected the pinned Blazegraph jar")
    return ["java", "-Xms12m", "-Xmx704m", "-Xss512k", "-XX:+UseSerialGC",
            "-XX:ActiveProcessorCount=2", "-XX:MaxDirectMemorySize=96m",
            "-Dbenchmark.quads=true",
            "-Dlog4j.configuration=file:" + str(BENCHES / "lubm/log4j.properties"),
            "-cp", os.pathsep.join([os.environ["BLAZE_CLASSES"], str(JAR)]), "BlazeLubm"]


def prepare(root):
    root.mkdir()
    for name, query in REFERENCE["queries"].items():
        (root / (name + ".rq")).write_text(query + "\n")
    normal = groups()
    for case in CASES:
        dest = root / case
        dest.mkdir()
        blocks = fixture(case, groups(True) if case == "large" else normal)
        data = b"INSERT DATA {" + b"".join(
            f" GRAPH {g} {{\n".encode() + body + b"}" for g, body in blocks.items()
        ) + b" }"
        if hashlib.sha256(data).hexdigest() != REFERENCE["pins"][case]["request"]:
            raise ValueError("input mismatch")
        (dest / "update.ru").write_bytes(data)
        writers = {"new": os.environ["S3GRAPH_BIN"]}
        if len(blocks) > 1 and "LOOSE_CLI" in os.environ:
            writers["old"] = os.environ["LOOSE_CLI"]
        for layout, binary in writers.items():
            output = subprocess.check_output(
                [binary, "tx", layout, "update", "--id", "seed", "update.ru"], cwd=dest)
            expected = 1 if layout == "new" else len(blocks)
            if json.loads(output)["version"] != 1 or len(list((dest / layout).glob("tx-data-*"))) != expected:
                raise ValueError("unexpected snapshot layout")
        for engine, filename in (("oxigraph", "common.nt"), ("blazegraph", "graphs.nq")):
            cmd = embedded(engine)
            (dest / filename).touch()
            if subprocess.check_output(cmd + ["load"], cwd=dest).strip() != b"0":
                raise ValueError("expected an empty store")
            update = cmd + ["--insert"] if engine == "oxigraph" else [
                cmd[0], "-Dbenchmark.insert=true", *cmd[1:]]
            subprocess.check_call(update + ["update.ru"], cwd=dest, stdout=subprocess.DEVNULL)


@functools.lru_cache(20_000)
def term(value):
    return value if value.startswith("<") and "\\" not in value else canonical(value)


def integer(value):
    m = re.fullmatch(r'"([0-9]+)"\^\^<http://www.w3.org/2001/XMLSchema#integer>', value)
    if not m:
        raise ValueError("expected xsd:integer")
    return int(m[1])


def verify(line, engine, query, pin):
    if engine in ("minio", "rustfs"):
        cols, rows, ns, io = json.loads(line)
        if not 0 < io["first_ns"] <= ns:
            raise ValueError("invalid first-row timer")
    else:
        ns, cols, rows, io = json.loads(line)
    columns, count = {
        "name": (["g", "s", "name"], pin["bindings"]),
        "full": (["g", "s", "p", "o"], pin["rows"]),
        "group": (["g", "n", "chars"], pin["graphs"]),
    }[query]
    if cols != columns or len(rows) != count:
        raise ValueError((engine, query, cols, len(rows)))
    if query == "group":
        rows = [[graph, integer(n), integer(chars)] for graph, n, chars in rows]
    elif engine == "blazegraph":
        rows = [[term(v) for v in row] for row in rows]
    if digest(rows) != pin[query]:
        raise ValueError((engine, query, "bindings mismatch"))
    return dict(ns=ns, rows=count, sha256=pin[query], io=io)


def pair(root, engine, case, query, layout, trial):
    dest = root / case
    text = str(root / (query + ".rq"))
    pin = REFERENCE["pins"][case]
    remote = engine in ("minio", "rustfs")
    cmd = ([os.environ["DKG_BIN"], "read-stage", engine, str(dest / layout), text]
           if remote else embedded(engine) + [text, text])
    with tempfile.TemporaryFile() as log:
        peak, (opening, first, repeat) = measure(
            cmd, cwd=dest, budget=1 << 30, cleanup=remote, errors=log)
        if remote:
            log.seek(0)
            err = log.read()
            match = re.search(rb"worker maxrss (\d+)", err)
            if err.count(b"verified empty") != 1 or not match:
                raise ValueError("missing cleanup or worker RSS")
            peak = int(match[1])
    runs = [verify(line, engine, query, pin) for line in (first, repeat)]
    return dict(engine=engine, case=case, query=query, layout=layout, trial=trial,
                request=pin["request"], open_ns=int(opening), peak_bytes=peak,
                runs=runs, cleaned=remote)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "minio", "rustfs", "embedded"])
    parser.add_argument("root", type=Path)
    parser.add_argument("--compare-reuse", action="store_true",
                        help="rotate graph deduplication and parsed term sharing on S3")
    args = parser.parse_args()
    root = args.root.resolve()
    if args.action == "prepare":
        prepare(root)
    else:
        engines = ["oxigraph", "blazegraph"] if args.action == "embedded" else [args.action]
        for trial in range(1, 6):
            for case in CASES[trial - 1:] + CASES[:trial - 1]:
                step = 1 if (trial + CASES.index(case)) % 2 else -1
                for query in QUERIES[::step]:
                    for engine in engines[::1 if trial % 2 else -1]:
                        layouts = ["new"]
                        if args.action != "embedded" and (root / case / "old").exists():
                            layouts.append("old")
                        for layout in layouts[::step]:
                            variants = ["both"]
                            compare = args.compare_reuse and args.action != "embedded"
                            if compare:
                                variants = (["baseline", "dedup", "terms", "both"]
                                            if case in ("split", "replicas") else ["baseline", "both"])
                                offset = (trial - 1 + CASES.index(case)) % len(variants)
                                variants = variants[offset:] + variants[:offset]
                            for variant in variants:
                                os.environ["DKG_READ_VARIANT"] = variant
                                item = pair(root, engine, case, query, layout, trial)
                                if compare:
                                    item["variant"] = variant
                                print(json.dumps(item, separators=(",", ":")), flush=True)
