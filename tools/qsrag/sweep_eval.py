"""Validate checkpoints, lock one winner, then evaluate a paired WebQSP test."""

import argparse
import gzip
import json
import subprocess
import time
from collections import defaultdict
from pathlib import Path

import numpy as np
from full_data import digest
from full_graphs import load, vectors
from sweep_train import EPOCHS, RUNS

POLICIES = ("triples", "hybrid", "logit-paths", "paths")
BUDGETS = ("small", "fixed", "adaptive")
METRICS = ("answer", "connected", "path", "edges")
BASELINE = "fast-1/epoch-8"
OBJECTIVE = "paths: Answer Recall@100, then connected recall at five, then earliest epoch and grid order"


def measure(graph, indices):
    edges = graph.edges
    if len(indices) != len(set(indices)) or any(
        i < 0 or i >= edges.shape[1] for i in indices
    ):
        raise ValueError("invalid edge index")
    reachable = set(graph.topics.tolist())
    adjacency = defaultdict(list)
    for a, _, b in edges[:, indices].T.tolist():
        adjacency[a].append(b)
        adjacency[b].append(a)
    stack = list(reachable)
    while stack:
        for other in adjacency[stack.pop()]:
            if other not in reachable:
                stack.append(other)
                reachable.add(other)
    # Each missing answer uses -1. Retain its multiplicity in the denominator.
    hits = set(graph.answers.tolist()).intersection(adjacency)
    return {
        "answer": len(hits) / max(len(graph.answers), 1),
        "connected": len(hits & reachable) / max(len(graph.answers), 1),
        "path": len(set(graph.labels.tolist()).intersection(indices))
        / max(len(graph.labels), 1),
        "edges": len(indices),
    }


def score(worker, graph, table, encoder):
    mask = np.zeros(len(graph.nodes), dtype=bool)
    mask[graph.topics] = True
    header = {
        "id": graph.info["id"],
        "encoder": encoder,
        "topics": mask.tolist(),
        "predicates": len(graph.rels),
        "edges": graph.edges.T.tolist(),
    }
    worker.stdin.write((json.dumps(header, separators=(",", ":")) + "\n").encode())
    # Send only the active graph's vectors, never labels or reference answers.
    for values in (table[graph.info["qid"]], table[graph.nodes], table[graph.rels]):
        worker.stdin.write(values.astype("<f4").tobytes())
    worker.stdin.flush()
    line = worker.stdout.readline()
    if not line:
        raise RuntimeError(f"missing Rust result for {graph.info['id']}")
    result = json.loads(line)
    if result["id"] != header["id"]:
        raise ValueError("unaligned graph")
    return result["results"]


def assess(graph, selections):
    metrics = {}
    for key in BUDGETS:
        n = len(selections["triples"][key])
        k = {"small": 5, "fixed": 100}.get(key)
        if k and n != min(k, graph.edges.shape[1]):
            raise ValueError("unexpected selection count")
        if any(len(selections[p][key]) != n for p in POLICIES):
            raise ValueError("policies received unequal budgets")
        metrics[key] = {p: measure(graph, selections[p][key]) for p in POLICIES}
    return metrics


def average(rows):
    return {
        key: {
            p: {m: float(np.mean([r[key][p][m] for r in rows])) for m in METRICS}
            for p in POLICIES
        }
        for key in BUDGETS
    }


def evaluate(root, binary, split, models, out):
    graphs = load(root, split)
    table = vectors(root, split)
    encoder = json.loads((root / "table.json").read_text())["encoder"]["model"]
    digests = {name: digest(path) for name, path in models.items()}
    metrics = defaultdict(list)
    start = time.monotonic()
    tmp = out / f"{split}.tmp"
    with (
        subprocess.Popen(
            [binary, *models.values()], stdin=subprocess.PIPE, stdout=subprocess.PIPE
        ) as worker,
        gzip.open(tmp, "wt", compresslevel=3) as log,
    ):
        for n, graph in enumerate(graphs, 1):
            results = score(worker, graph, table, encoder)
            if len(results) != len(models):
                raise ValueError("checkpoint count mismatch")
            case = {
                "id": graph.info["id"],
                "hops": graph.info["hops"],
                "references": len(graph.answers),
                "candidates": graph.edges.shape[1],
                "results": {},
            }
            for name, selections in zip(models, results):
                values = assess(graph, selections)
                case["results"][name] = {
                    "metrics": values,
                    "top5": selections["paths"]["small"],
                }
                metrics[name].append(values)
            print(json.dumps(case, separators=(",", ":"), allow_nan=False), file=log)
            if n % 50 == 0 or n == len(graphs):
                print(
                    split,
                    n,
                    len(graphs),
                    round(time.monotonic() - start, 2),
                    flush=True,
                )
        worker.stdin.close()
        if worker.wait() != 0:
            raise RuntimeError("scorer failed")
    tmp.replace(out / f"{split}.jsonl.gz")
    return {
        name: {"sha256": digests[name], "scores": average(rows)}
        for name, rows in metrics.items()
    }


def choose(results):
    def objective(key):
        m = results[key]["scores"]
        return (
            m["fixed"]["paths"]["answer"],
            m["small"]["paths"]["connected"],
            -int(key.split("-")[-1]),
        )

    return max(results, key=objective)


def save(path, data):
    path.with_suffix(".tmp").write_text(
        json.dumps(data, indent=2, allow_nan=False) + "\n"
    )
    path.with_suffix(".tmp").replace(path)


def validate(root, binary, out):
    models = {
        f"{name}/epoch-{epoch}": root / name / f"epoch-{epoch}.json"
        for name in RUNS
        for epoch in EPOCHS
    }
    results = evaluate(root, binary, "validation", models, out)
    winner = choose(results)
    save(
        out / "selection.json",
        {"objective": OBJECTIVE, "winner": winner, "models": results},
    )
    print(
        "validation winner",
        winner,
        results[winner]["scores"]["fixed"]["paths"],
        flush=True,
    )


def test(root, binary, out, pilot):
    locked = json.loads((out / "selection.json").read_text())
    if locked["winner"] != choose(locked["models"]):
        raise ValueError("winner does not match the validation objective")
    models = {"pilot": pilot / "weights.json"}
    for name, key in (("full", BASELINE), ("tuned", locked["winner"])):
        path = root / (key + ".json")
        if digest(path) != locked["models"][key]["sha256"]:
            raise ValueError("checkpoint changed after validation")
        models[name] = path
    results = evaluate(root, binary, "test", models, out)
    save(out / "test.json", results)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--test", type=Path, metavar="PILOT")
    args = parser.parse_args()
    args.out.mkdir(exist_ok=True)
    if args.test:
        test(args.root, args.binary, args.out, args.test)
    else:
        validate(args.root, args.binary, args.out)
