"""Interleave two s3graph executables on the same DKG fixture and server."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time

import psutil

from dkg_compare import LIMIT
from dkg_scale import fixture, groups, run


def cpu_ns(process):
    if process is None:
        return 0
    times = process.cpu_times()
    return round((times.user + times.system) * 1e9)


def measured_run(engine, trial, case, blocks, server):
    clocks = {}

    def measure(args, cwd, *, cleanup):
        # The scale worker prints open time before db.update and the internal
        # timer and I/O counters immediately afterwards. Sample CPU at those
        # boundaries. Keep the Rust timer as the authoritative elapsed time.
        with subprocess.Popen(args, cwd=cwd, stdout=subprocess.PIPE,
                              stdin=subprocess.DEVNULL) as child:
            client = psutil.Process(child.pid)
            opened = child.stdout.readline()
            start = time.monotonic_ns(), cpu_ns(client), cpu_ns(server)
            commit = child.stdout.readline()
            end = time.monotonic_ns(), cpu_ns(client), cpu_ns(server)
            # Read all verification rows and let S3 cleanup finish before
            # checking the worker's high-water mark.
            data = child.stdout.read()
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode or not opened or not commit:
                raise RuntimeError(f"failed scale worker, exit {child.returncode}")
            peak = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
            if peak > LIMIT:
                raise ValueError(f"worker exceeded RSS budget ({peak} bytes)")
        fields = ("observed_ns", "client_cpu_ns", "server_cpu_ns")
        clocks.update(zip(fields, (b - a for a, b in zip(start, end))))
        return peak, [opened, commit, *data.splitlines()]

    row = run(engine, trial, case, blocks, s3graph_worker=measure)
    return dict(row, **clocks)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", choices=["disk", "minio", "rustfs"])
    parser.add_argument("old", type=Path)
    parser.add_argument("new", type=Path)
    parser.add_argument("--server-pid", type=int)
    parser.add_argument("--pairs", type=int, default=8)
    cases = ["split", "base", "replicas", "single"]
    parser.add_argument("--cases", nargs="+", choices=cases, default=cases)
    args = parser.parse_args()
    if args.pairs < 2 or args.pairs % 2:
        parser.error("use a positive even number of pairs for balanced order")
    if (args.engine == "disk") != (args.server_pid is None):
        parser.error("provide --server-pid only for S3 runs")
    server = psutil.Process(args.server_pid) if args.server_pid is not None else None
    if server and server.name().lower() != args.engine:
        parser.error("unexpected server process")
    binaries = {"old": args.old.resolve(strict=True), "new": args.new.resolve(strict=True)}
    cases = args.cases
    if len(set(cases)) != len(cases):
        parser.error("specify each case at most once")
    warmup = "base" if "base" in cases else cases[0]
    sample = groups()
    expected = {}
    for trial in range(args.pairs + 1):
        offset = (trial - 1) % len(cases)
        sequence = [warmup] if trial == 0 else cases[offset:] + cases[:offset]
        for case in sequence:
            blocks = fixture(case, sample)
            order = ["old", "new"] if (trial + cases.index(case)) % 2 else ["new", "old"]
            for position, variant in enumerate(order, 1):
                os.environ["DKG_BIN"] = str(binaries[variant])
                row = measured_run(args.engine, trial, case, blocks, server)
                if server and not server.is_running():
                    raise RuntimeError("server process changed during the comparison")
                signature = tuple(row[k] for k in ("request", "answer", "triples", "graphs", "rows"))
                if expected.setdefault(case, signature) != signature:
                    raise ValueError(f"input or result changed for {case}")
                row.update(variant=variant, order=position, warmup=trial == 0)
                print(json.dumps(row, separators=(",", ":")), flush=True)


if __name__ == "__main__":
    main()
