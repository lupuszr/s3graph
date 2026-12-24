"""Race two independent HTTP group writers on one disposable RustFS prefix."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import tempfile
from threading import Barrier

from overlap_concurrency import metrics, serve, storage


INCREMENT = b"""DELETE { <urn:counter> <urn:value> ?n }
INSERT { <urn:counter> <urn:value> ?next }
WHERE { <urn:counter> <urn:value> ?n BIND(?n + 1 AS ?next) }"""


def write(conn, key, body, replay=False):
    conn.request("POST", "/update", body, {"Content-Type": "application/sparql-update",
                                           "Idempotency-Key": key})
    r = conn.getresponse()
    r.read()
    if (r.status != 204 or r.getheader("Idempotency-Key") != key
            or r.getheader("X-S3graph-Replayed") != str(replay).lower()):
        raise ValueError(f"unexpected write response {r.status}")
    return dict(version=int(r.getheader("X-S3graph-Version")),
                retries=int(r.getheader("X-S3graph-Retries")))


def read_counter(conn):
    conn.request("POST", "/query", b"SELECT ?n WHERE { <urn:counter> <urn:value> ?n }",
                 {"Content-Type": "application/sparql-query",
                  "Accept": "application/sparql-results+json"})
    r = conn.getresponse()
    if r.status != 200:
        raise ValueError("query failed")
    only, = json.loads(r.read())["results"]["bindings"]
    return int(only["n"]["value"])


def race(exe, db):
    per_server = 4
    with serve(exe, db, "tree", per_server, 4) as (_, left), \
            serve(exe, db, "tree", per_server, 4) as (_, right):
        clients = left + right
        seed = write(left[0], "initial", b"INSERT DATA { <urn:counter> <urn:value> 0 }")
        gate = Barrier(len(clients), timeout=20)

        def increment(pair):
            index, conn = pair
            gate.wait()
            return write(conn, f"inc-{index}", INCREMENT)

        updates = []
        with ThreadPoolExecutor(len(clients)) as pool:
            for _ in range(4):
                updates.extend(pool.map(increment, enumerate(clients, len(updates))))
        versions = sorted(r["version"] for r in [seed] + updates)
        if versions != list(range(1, len(updates) + 2)):
            raise ValueError("lost or duplicate version")
        if any(read_counter(c) != len(updates) for c in [left[0], right[0]]):
            raise ValueError("lost WHERE update")
        counters = [metrics(left[0]), metrics(right[0])]
        for key, expected in (("updates", len(versions)), ("update_retries", sum(
                r["retries"] for r in updates)), ("conflict_responses", 0), ("errors", 0)):
            if sum(m[key] for m in counters) != expected:
                raise ValueError(f"inconsistent {key}")
        if not sum(m["cas_conflicts"] for m in counters):
            raise ValueError("no external publication race observed")
    # Neither process survives. Every key must still resolve without another HEAD PUT.
    with serve(exe, db, "tree", 1, 4) as (_, client):
        for index, original in enumerate(updates):
            receipt = write(client[0], f"inc-{index}", INCREMENT, replay=True)
            if receipt["version"] != original["version"]:
                raise ValueError("incorrect retained receipt")
        if read_counter(client[0]) != len(updates) or metrics(client[0])["head_puts"]:
            raise ValueError("replay published a change")
    return dict(metrics=counters, updates=updates, counter=len(updates), replayed=len(updates))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rustfs", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    exe = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "release/s3graph"
    with tempfile.TemporaryDirectory() as tmp, storage(
            Path(tmp), args.rustfs.resolve()) as (db, _, cleanup):
        result = race(exe, db)
    print(json.dumps(dict(**result, **cleanup), indent=2))
