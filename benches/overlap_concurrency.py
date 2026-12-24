"""Closed-loop HTTP writer benchmark for the captured overlap history."""
import argparse
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from hashlib import sha256
from http.client import HTTPConnection
import json
import math
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
from time import perf_counter_ns, sleep

import psutil

import run_overlap

INPUT = "53a2fd77dff219730fcb5556825cce2d39221c72c66e49dd13b34ef4a8244bbc"
ANSWER = "71573070f36f40e72502109ac127f4e4a799bb6424b6b8c26bb6919bd9bb4a8c"
MODES = {"tree": [], "segment": ["--insert-filter-mib", "0"],
         "ram": ["--insert-filter-mib", "64"]}


def history(path):
    batches, digest = [[]], sha256()
    for i, file in enumerate(sorted(path.glob("*.ru")), 1):
        body = file.read_bytes()
        digest.update(sha256(body).digest())
        delete = file.name.endswith("-DELETE.ru")
        if delete:
            batches.append([(i, body)])
            batches.append([])
        else:
            batches[-1].append((i, body))
    if digest.hexdigest() != INPUT or list(map(len, batches)) != [20, 1, 10, 1, 56, 1, 47]:
        raise ValueError("unexpected overlap history")
    return batches


@contextmanager
def storage(root, binary):
    if not binary:
        yield [root / "db"], None, {}
        return
    from overlap_rustfs import server, trial_prefix
    with server(binary, root) as (client, bucket):
        process, = (p for p in psutil.Process().children() if Path(p.exe()).resolve() == binary)
        with trial_prefix(client, bucket) as (nonce, prefix, cleanup):
            yield [prefix, "--bucket", bucket], (process, nonce), cleanup


@contextmanager
def serve(exe, db, mode, clients, group, read_flags=()):
    # Always pin the control too. Omitting the flag enables group commit.
    cmd = [exe, "serve", *db, "--bind", "127.0.0.1:0", *MODES[mode],
           "--group-commit", str(group), *read_flags]
    with subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True) as p:
        connections = []
        try:
            addr = re.fullmatch(r"Listening on http://127\.0\.0\.1:(\d+)", p.stdout.readline().strip())
            if not addr:
                raise RuntimeError("server failed to start on loopback")
            for _ in range(clients):
                c = HTTPConnection("127.0.0.1", int(addr[1]), timeout=180)
                connections.append(c)
                c.request("GET", "/health")
                if c.getresponse().read() != b"ok\n":
                    raise RuntimeError("failed health check")
            yield psutil.Process(p.pid), connections
        finally:
            for c in connections:
                c.close()
            p.terminate()
            try:
                p.wait(timeout=20)
            except subprocess.TimeoutExpired:
                p.kill()
                raise
    if p.returncode:
        raise RuntimeError("unclean server exit")


def metrics(c):
    c.request("GET", "/metrics")
    response = c.getresponse()
    if response.status != 200:
        raise RuntimeError("metrics unavailable")
    return {k: int(v) for k, v in re.findall(
        r"^s3graph_(\w+)_total (\d+)$", response.read().decode(), re.M)}


@contextmanager
def resources(processes):
    stop = threading.Event()
    stats = {k: {"rss": 0} for k in processes}

    def sample():
        for k, p in processes.items():
            stats[k]["rss"] = max(stats[k]["rss"], p.memory_info().rss)

    def watch():
        while not stop.wait(.05):
            sample()

    def cpu(p):
        t = p.cpu_times()
        return t.user + t.system

    initial = {k: cpu(p) for k, p in processes.items()}
    sample()
    thread = threading.Thread(target=watch)
    thread.start()
    try:
        yield stats
    finally:
        stop.set()
        thread.join()
        sample()
        for k, p in processes.items():
            stats[k]["cpu_us"] = round(1e6 * (cpu(p) - initial[k]))


def submit(c, seq, body, start):
    key = f"write-{seq}"
    begin = perf_counter_ns()
    for retry in range(9):
        c.request("POST", "/update", body, {"Content-Type": "application/sparql-update",
                                             "Idempotency-Key": key})
        r = c.getresponse()
        r.read()
        if r.status == 409 and retry < 8:
            sleep(.005 * 2 ** min(retry, 4))
            continue
        if (r.status != 204 or r.getheader("Idempotency-Key") != key
                or r.getheader("X-S3graph-Replayed") != "false"):
            raise RuntimeError(f"unexpected response {r.status} at operation {seq}")
        return dict(seq=seq, version=int(r.getheader("X-S3graph-Version")),
                    start_us=(begin - start) // 1000, us=(perf_counter_ns() - begin) // 1000,
                    retries=int(r.getheader("X-S3graph-Retries")), http_409=retry)


def drive(batches, connections, send):
    def drain(c, jobs):
        rows = []
        while True:
            try:
                seq, body = jobs.popleft()
            except IndexError:
                return rows
            rows.append(send(c, seq, body, start))

    rows = []
    with ThreadPoolExecutor(len(connections)) as pool:
        ready = threading.Barrier(len(connections) + 1)
        for _ in connections:
            pool.submit(ready.wait)
        ready.wait()
        start = perf_counter_ns()
        for i, batch in enumerate(batches):
            # All inserts since the previous delete commute. Finish them before deleting.
            if i % 2:
                rows.append(send(connections[0], *batch[0], start))
            else:
                jobs = deque(batch)
                futures = [pool.submit(drain, c, jobs) for c in connections]
                for f in futures:
                    rows.extend(f.result())
        elapsed = (perf_counter_ns() - start) // 1000
    rows.sort(key=lambda r: r["seq"])
    if [r["seq"] for r in rows] != list(range(1, 137)):
        raise ValueError("missing or duplicate sequence")
    times = sorted(r["us"] for r in rows)
    return dict(us=elapsed, tx_s=len(rows) * 1e6 / elapsed, requests=rows,
                **{f"p{p}_us": times[math.ceil(len(rows)*p/100)-1] for p in (50, 95, 99)})


def replay(batches, connections):
    result = drive(batches, connections, submit)
    if sorted(r["version"] for r in result["requests"]) != list(range(1, 137)):
        raise ValueError("missing or duplicate version")
    return result


def trial(exe, batches, binary, mode, clients, group=0):
    with tempfile.TemporaryDirectory() as tmp, storage(Path(tmp), binary) as (db, remote, cleanup):
        with serve(exe, db, mode, clients, group) as (graph, connections):
            procs = {"s3graph": graph}
            if remote:
                procs["rustfs"] = remote[0]
            before = metrics(connections[0])
            with resources(procs) as stats:
                result = replay(batches, connections)
            delta = {k: v - before[k] for k, v in metrics(connections[0]).items()}
            conflicts = sum(r["http_409"] for r in result["requests"])
            if (delta["updates"] != 136 + conflicts or delta["conflict_responses"] != conflicts
                    or any(delta[k] for k in ("update_replays", "errors", "rejected"))):
                raise ValueError(f"unexpected server counters {delta}")
        args = ("rustfs-verify", remote[1]) if remote else ("verify", db[0])
        view, = run_overlap.run(*args)["samples"]
        if (view["version"], view["rows"], view["digest"]) != (136, 203882, ANSWER):
            raise ValueError("unexpected RDF after concurrent updates")
    return dict(backend="rustfs" if binary else "disk", mode=mode, clients=clients, group=group,
                metrics=delta, resources=stats, after=view, **cleanup, **result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--rustfs", type=Path, help="launch isolated HTTPS RustFS instead of disk")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--clients", nargs="+", type=int, default=[1, 2, 4, 8])
    parser.add_argument("--modes", nargs="+", choices=MODES, default=list(MODES))
    parser.add_argument("--groups", nargs="+", type=int, default=[0],
                        help="0 independent, 1 serialized, N group limit. Rotate order each round.")
    args = parser.parse_args()
    if any(n < 0 for n in args.groups) or len(set(args.groups)) != len(args.groups):
        parser.error("use distinct, nonnegative group sizes")
    if args.rounds < 1 or any(not 1 <= n <= 16 for n in args.clients):
        parser.error("use positive rounds and 1 to 16 clients")
    if len(set(args.clients)) != len(args.clients) or len(set(args.modes)) != len(args.modes):
        parser.error("duplicate client count or mode")
    os.umask(0o077)
    os.environ["GRAPH_IRI"] = "did:dkg:context-graph:agents"
    release = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "release"
    run_overlap.EXE = release / "examples/overlap"
    batches = history(args.inputs)
    binary = args.rustfs.resolve() if args.rustfs else None
    with args.output.open("x") as out:
        for r in range(args.rounds):
            for n in (reversed(args.clients) if r % 2 else args.clients):
                j = (r + args.clients.index(n)) % len(args.modes)
                for m in args.modes[j:] + args.modes[:j]:
                    for group in (reversed(args.groups) if r % 2 else args.groups):
                        print("starting", r+1, n, m, group, flush=True)
                        row = trial(release / "s3graph", batches, binary, m, n, group)
                        out.write(json.dumps(dict(run=r+1, **row), separators=(",", ":")) + "\n")
                        out.flush()
                        stats = row["metrics"]
                        print(f"{row['tx_s']:.2f} tx/s, p95 {row['p95_us']/1000:.1f} ms, "
                              f"{stats['cas_conflicts']} CAS conflicts, "
                              f"{stats['head_puts']} HEAD PUTs", flush=True)
