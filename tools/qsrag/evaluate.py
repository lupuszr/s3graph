"""Compare native Rust logits against PyTorch and measure retrieval on held-out graphs."""

import argparse
import json
import math
import statistics
from collections import defaultdict
from pathlib import Path

from model import shortest_paths


def read(path):
    for line in path.read_text().splitlines():
        yield json.loads(line)


def metrics(row, positive, indices):
    graph, answers = row["graph"], set(row["answers"])
    if len(set(indices)) != len(indices) or any(i < 0 or i >= len(graph) for i in indices):
        raise ValueError("invalid selection")
    found = answers.intersection(term for i in indices for term in (graph[i][0], graph[i][2]))
    adjacent = defaultdict(list)
    for i in indices:
        h, _, t = graph[i]
        adjacent[h].append(t)
        adjacent[t].append(h)
    reached = set(row["topics"])
    stack = list(reached)
    while stack:
        for node in adjacent[stack.pop()]:
            if node not in reached:
                reached.add(node)
                stack.append(node)
    correct = len(positive.intersection(indices))
    return {
        "edges": len(indices),
        "answer_recall": len(found) / len(answers) if answers else 0.0,
        "connected_recall": len(found & reached) / len(answers) if answers else 0.0,
        "path_recall": correct / len(positive) if positive else 0.0,
        "path_precision": correct / len(indices) if indices else 0.0,
        "full": int(found == answers and bool(found)),
        "partial": int(0 < len(found) < len(answers)),
        "missing": int(not found),
        "empty": int(not indices),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    root = parser.parse_args().directory
    cases, runtime, errors = [], [], []
    train = {row["id"] for row in read(root / "train.jsonl")}
    rows = list(read(root / "test.jsonl"))
    reference = list(read(root / "reference.jsonl"))
    rust = list(read(root / "rust.jsonl"))
    if not rows or not len(rows) == len(reference) == len(rust):
        raise ValueError("incomplete evaluation")
    for row, ref, native in zip(rows, reference, rust):
        if not row["id"] == ref["id"] == native["id"] or row["id"] in train:
            raise ValueError("question mismatch or split overlap")
        if not len(ref["logits"]) == len(native["logits"]) == len(row["graph"]):
            raise ValueError("triple mismatch")
        errors.extend(abs(a - b) for a, b in zip(ref["logits"], native["logits"]))
        runtime.append(native["ms"])
        positive = shortest_paths(row["graph"], row["topics"], row["answers"])
        results = {"pool": metrics(row, positive, list(range(len(row["graph"]))))}
        if len(native["adaptive"]) != len(native["matched"]):
            raise ValueError("mismatched adaptive evidence budget")
        for name in ("baseline", "fixed", "adaptive", "matched"):
            results[name] = metrics(row, positive, native[name])
        cases.append(dict(id=row["id"], **results))
    if any(not math.isfinite(e) or e > 1e-3 for e in errors):
        raise ValueError(f"logit mismatch: {max(errors)}")
    summary = {
        "questions": len(rows),
        "logits": len(errors),
        "max_abs_error": max(errors),
        "median_ms": statistics.median(runtime),
        "p95_ms": sorted(runtime)[math.ceil(0.95 * len(rows)) - 1],
    }
    for name in ("pool", "baseline", "fixed", "adaptive", "matched"):
        summary[name] = {
            k: (sum if k in ("full", "partial", "missing", "empty") else statistics.mean)(
                c[name][k] for c in cases
            )
            for k in cases[0][name]
        }
    (root / "per-question.json").write_text(json.dumps(cases, indent=2))
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
