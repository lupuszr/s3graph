"""Compare a single commit over one graph and 100 graphs on the same DKG base."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from pyoxigraph import RdfFormat, parse
from dkg_compare import INPUT, JAR, LIMIT, WorkerBudgetExceeded, WorkerFailed, canonical, measure
from dkg_insert import BASE, GRAPH, VERIFY, digest, embedded


def groups(unrestricted=False):
    """First 804 distinct triples in each qualifying document, starting at 0294."""
    result = []
    seen = set()
    for j in range(544):
        path = INPUT / f"nt/{(294 + j) % 544:04d}.nt"
        rows = {}
        with path.open("rb") as f:
            for line in f:
                if line not in seen:
                    rows[line] = None
                if len(rows) == 804:
                    break
        if len(rows) == 804 and (unrestricted or sum(map(len, rows)) <= 105_916):
            result.append(b"".join(rows))
            seen.update(rows)
            if len(result) == 100:
                break
    if len(seen) != 80_400 or hashlib.sha256(result[0]).hexdigest() != (
            "cb6107181ddfc8e0dc50e898c7e0e6ca70340081b9c95393ae71ac51f5b0bfc6"):
        raise ValueError("unexpected DKG sample")
    pin = ("9a7339a0e1e3dde71eac70d5037761b5b3f3cbbfb88b433394f9f8d67e33f6a4" if unrestricted
           else "962ada3cb3799f08d44324ba6ed41723d5cde1c6c28c804d22308201154b657c")
    if hashlib.sha256(b"".join(result)).hexdigest() != pin:
        raise ValueError("unexpected sample digest")
    return result


def fixture(name, sample):
    if name == "base":
        return {GRAPH: sample[0]}
    if name in ("single", "large"):
        return {GRAPH: b"".join(sample)}
    parts = sample if name == "split" else [sample[0]] * 100
    # Keep every graph IRI the same length as the original benchmark IRI.
    return {f"<urn:s3graph:benchmark:part{i:02d}>": data for i, data in enumerate(parts)}


def run(engine, trial, name, blocks, budget=LIMIT, heap=144, *, s3graph_worker=measure):
    with tempfile.TemporaryDirectory(dir=BASE) as tmp:
        dest = Path(tmp)
        path = dest / "update.ru"
        with path.open("wb") as f:
            f.write(b"INSERT DATA {")
            for graph, data in blocks.items():
                f.write(f" GRAPH {graph} {{\n".encode())
                f.write(data)
                f.write(b"}")
            f.write(b" }")
        queries = [VERIFY.replace(GRAPH, graph) for graph in blocks]
        info = dict(engine=engine, trial=trial, case=name, graphs=len(blocks),
                    request_bytes=path.stat().st_size, request=hashlib.sha256(path.read_bytes()).hexdigest(),
                    budget=budget, heap_mib=heap if engine == "blazegraph" else None)
        if engine in ("blazegraph", "oxigraph"):
            cmd, update = embedded(engine, dest, heap, direct=96 if name == "large" else 40)
            with tempfile.TemporaryFile() as errors:
                try:
                    high, (opening, elapsed) = measure(update + [str(path)], dest,
                                                       budget=budget, errors=errors)
                except WorkerBudgetExceeded as e:
                    return dict(**info, failed="write_rss", worker_peak=e.peak)
                except WorkerFailed as e:
                    errors.seek(0)
                    if engine != "blazegraph" or b"OutOfMemoryError: Java heap space" not in errors.read():
                        raise
                    return dict(**info, failed="write_heap", worker_peak=e.peak)
            io = None
            files = []
            for i, text in enumerate(queries):
                query = dest / f"q{i}.rq"
                query.write_text(text)
                files.append(str(query))
            verify_peak, (_, *results) = measure(cmd + files, dest, budget=budget)
        else:
            verify = dest / "read.rq"
            verify.write_text("\n".join(queries))
            cmd = [str(Path(os.environ["DKG_BIN"]).resolve()), "scale-" + engine,
                   str(BASE / "gc-proof"), str(verify), str(path)]
            high, (opening, result, *results) = s3graph_worker(cmd, dest, cleanup=True)
            elapsed, io = json.loads(result)
            verify_peak = None
            # Verify each physical RDF object once. The original executable
            # stores graphs separately, the current one groups them on write.
            objects = io["data_reads"]
            if (io["conflicts"] or objects not in {1, len(blocks)}
                    or io["data_read_bytes"] != io["data_written_bytes"]
                    or (engine != "disk" and (io["puts"] != objects + 3 or io["deletes"] != 1))):
                raise ValueError("unexpected commit I/O")
        if len(results) != len(blocks):
            raise ValueError("missing graph")
        answer, triples = [], []
        for (graph, data), output in zip(blocks.items(), results):
            _, columns, rows, _ = json.loads(output)
            if engine == "blazegraph":
                rows = [[canonical(v) for v in row] for row in rows]
            expected = [[str(t.subject), str(t.predicate), str(t.object)]
                        for t in parse(data, format=RdfFormat.N_TRIPLES)]
            if columns != ["s", "p", "o"] or sorted(rows) != sorted(expected):
                raise ValueError((engine, name, graph, len(rows), digest(rows), digest(expected)))
            answer.append((graph, digest(rows)))
            triples.extend(rows)
        return dict(**info, open_ns=int(opening),
                    commit_ns=int(elapsed), io=io, worker_peak=high, verify_peak=verify_peak,
                    rows=len(triples),
                    answer=digest(answer), triples=digest(triples))


if __name__ == "__main__":
    cli = argparse.ArgumentParser()
    cli.add_argument("engine", choices=["minio", "rustfs", "oxigraph", "blazegraph", "disk"])
    cli.add_argument("--trials", type=int, default=5)
    cli.add_argument("--cases", nargs="+", choices=["base", "single", "split", "replicas"],
                     default=["base", "single", "split", "replicas"])
    cli.add_argument("--server-pid", type=int, help="macOS loopback server PID for paired sampling")
    cli.add_argument("--preloaded", action="store_true", help="Time one 50 MB update with preloaded text")
    cli.add_argument("--chunks", action="store_true", help="Run the original 50 MB fixture in one transaction")
    cli.add_argument("--gib", action="store_true",
                     help="Supplementary 1 GiB RSS run for embedded engines")
    args = cli.parse_args()
    if args.server_pid is not None and (not args.preloaded or args.engine not in ("minio", "rustfs")):
        cli.error("--server-pid requires --preloaded and an S3 backend")
    if args.gib and args.engine not in ("blazegraph", "oxigraph"):
        cli.error("--gib is for embedded comparison engines only")
    settings = dict(budget=1 << 30, heap=704) if args.gib else {}
    if args.engine == "blazegraph" and hashlib.sha256(JAR.read_bytes()).hexdigest() != (
            "930c38b5bce7c0ae99701c1f6ef3057c52f3f385d938e1397a3e05561c7df5de"):
        raise ValueError("unexpected Blazegraph jar")
    if args.preloaded and args.chunks:
        cli.error("choose --chunks or --preloaded")
    if args.chunks or args.preloaded:
        if args.preloaded and args.engine in ("oxigraph", "blazegraph"):
            if not args.gib:
                cli.error("use --gib for the 50 MB embedded controls")
            blocks = fixture("large", groups(unrestricted=True))
            for i in range(3):
                item = run(args.engine, i + 1, "large", blocks, **settings)
                print(json.dumps(item, separators=(",", ":")), flush=True)
            sys.exit(0)
        if args.engine not in ("minio", "rustfs"):
            cli.error("choose minio or rustfs for input batching")
        with tempfile.TemporaryDirectory(dir=BASE) as tmp:
            path = Path(tmp) / "large.nt"
            path.write_bytes(b"".join(groups(unrestricted=True)))
            for i in range(3):
                if args.preloaded:
                    command = [os.environ["DKG_BIN"], "preloaded", args.engine, str(path),
                               str(BASE / "gc-proof")]
                    if args.server_pid is None:
                        subprocess.run(command, check=True)
                    else:
                        from dkg_memory import profile
                        profile(command, args.engine, args.server_pid, i + 1)
                    continue
                for size in (0, 2, 8, 24)[i:] + (0, 2, 8, 24)[:i]:
                    subprocess.run([os.environ["DKG_BIN"], "chunks", args.engine, str(path),
                                    str(BASE / "gc-proof"), str(size)], check=True)
        sys.exit(0)
    sample = groups()
    for i in range(args.trials):
        n = i % len(args.cases)
        for case in args.cases[n:] + args.cases[:n]:
            item = run(args.engine, i + 1, case, fixture(case, sample), **settings)
            print(json.dumps(item, separators=(",", ":")), flush=True)
