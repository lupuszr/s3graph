"""Run isolated Rust overlap trials on a *copy* of an append/mask history.

Only the orchestration and rusage sampling are Python. All storage, parsing,
membership, timing and result hashing run in release-mode Rust processes.
"""
import argparse
import gzip
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def run(*args):
    with tempfile.TemporaryFile() as output:
        proc = subprocess.Popen([EXE, *args], stdout=output)
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
        if proc.returncode:
            raise RuntimeError(f"{args[0]} failed")
        output.seek(0)
        rows = [json.loads(line) for line in output]
    return dict(samples=rows, rss=usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024),
                cpu_us=round((usage.ru_utime + usage.ru_stime) * 1e6))


def view(path, expected=None, version=None):
    result = run("verify", path, *([] if version is None else [str(version)]))["samples"][0]
    if expected and (result["rows"], result["digest"]) != (expected["rows"], expected["digest"]):
        raise ValueError("RDF answer changed")
    return result


def emit(**fields):
    out.write(json.dumps(fields, separators=(",", ":")) + "\n")
    out.flush()
    print(fields["run"], fields["phase"], fields["method"], flush=True)


def compact(path, source, trial, method, verify_history=False):
    cost = run("compact", path)
    after = view(path, source)
    if after["physical"] != source["rows"]:
        raise ValueError("physical duplicates left after compaction")
    if verify_history:
        view(path, source, source["version"])
    # Only the trial directory can be collected. Never touch the input tree.
    if path.parent != root:
        raise ValueError("expected a private trial directory")
    subprocess.run([CLI, "tx", path, "gc", "--keep", "1"], stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL, check=True)
    collected = run("status", path)["samples"][0]
    if verify_history:
        view(path, source)
    emit(run=trial, phase="compact", method=method, before=source,
         after=after, retained_one=collected, **cost)


def exercise():
    original = root / "orig"
    if not (original / "HEAD").is_file():
        raise ValueError("missing isolated history")
    expected = view(original)
    inputs = root / "inputs"
    if not inputs.is_dir():
        raise ValueError("run extract on the local copy first")
    strategies = ["segment", "exact"] + (["indexed"] if args.indexed else [])

    def order(trial):
        n = trial % len(strategies)
        return strategies[n:] + strategies[:n]

    if args.paired:
        for trial in range(args.rounds):
            methods = order(trial)
            paths = [root / f"{m}-{trial}" for m in methods]
            paired = run("replay", paths[0], inputs, ",".join(methods), *paths[1:])
            views = [view(p, expected) for p in paths]
            emit(run=trial, phase="paired", method=methods[0], order=methods, after=views, **paired)
        return
    cases = root / "cases"
    for trial in range(args.rounds):
        # Alternate order. Each timed phase uses a fresh process.
        methods = order(trial)
        base = root / f"base-{trial}"
        shutil.copytree(original, base)
        compact(base, expected, trial, "original", trial == 0)
        if args.indexed:
            # The retained v251 fixture predates coverage. All three probes
            # start from the same indexed, collected copy. Keep setup separate.
            setup = run("index", base)
            view(base, expected)
            emit(run=trial, phase="setup", method="index", **setup)
        if trial == 0:
            run("probes", base, cases)
        probe_ref = None
        for method in methods:
            path = root / f"{trial}-{method}"
            result = run("replay", path, inputs, method)
            final = view(path, expected)
            emit(run=trial, phase="history", method=method, after=final, **result)
            compact(path, final, trial, method, trial == 0)
            probe = root / f"cases-{trial}-{method}"
            shutil.copytree(base, probe)
            result = run("replay", probe, cases, method)
            probe_ref = view(probe, probe_ref)
            if probe_ref["rows"] != expected["rows"] + 10001:
                raise ValueError("probe IRIs already in use")
            emit(run=trial, phase="cases", method=method, after=probe_ref, **result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("copy", type=Path, help="private directory containing orig/ and inputs/")
    parser.add_argument("output", type=Path)
    parser.add_argument("--rounds", type=int, default=4)
    parser.add_argument("--indexed", action="store_true",
                        help="also measure the persistent membership tree on indexed probes")
    parser.add_argument("--paired", action="store_true",
                        help="alternate writers per update inside a shared process")
    args = parser.parse_args()
    if args.rounds < 1 or not os.environ.get("GRAPH_IRI"):
        parser.error("set GRAPH_IRI and pass at least one round")
    os.umask(0o077)
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "release"
    EXE = target / "examples" / "overlap"
    CLI = target / "s3graph"
    with tempfile.TemporaryDirectory(dir=args.copy) as tmp, gzip.open(args.output, "xt") as out:
        root = Path(tmp)
        shutil.copytree(args.copy / "orig", root / "orig")
        (root / "inputs").symlink_to((args.copy / "inputs").resolve(), target_is_directory=True)
        exercise()
