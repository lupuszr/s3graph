"""Let Qwen pick a predicate sequence. The input graph determines its endpoints."""

import argparse
import json
import random
import re
from collections import defaultdict
from pathlib import Path

from dbpedia_search import numbered


def options(row):
    """Group all simple paths in the retrieved facts by predicate sequence."""
    graph = defaultdict(list)
    for index, t in enumerate(row["triples"], 1):
        graph[t["subject"]].append((index, t["predicate"], t["object"]))
    paths = defaultdict(list)
    queue = [([row["topic"]], (), [])]
    for nodes, relations, steps in queue:
        for index, relation, obj in graph[nodes[-1]]:
            if obj in nodes:
                continue
            key = (*relations, relation)
            ids = steps + [index]
            paths[key].append({"ids": ids, "terminal": obj})
            if len(key) < row["hops"] and obj in graph:
                queue.append((nodes + [obj], key, ids))
    names = {}
    for key in sorted(paths):
        label = tuple(re.split("[/#:]", p[:-1])[-1] for p in key)
        if label in names:
            raise ValueError("ambiguous predicate label")
        names[label] = paths[key]
    return names


def evaluate(root, model, cases, seed=None):
    cache = {}
    for case in cases:
        directory = root / case
        row = json.loads((directory / "walk.json").read_text())
        table = options(row)
        offered = list(table)
        if seed is not None:
            random.Random(seed).shuffle(offered)
        key = row["question"], tuple(offered)
        if key not in cache:
            cache[key] = numbered(model, row["question"], offered)
        raw = cache[key]
        try:
            choice = json.loads(raw)
        except json.JSONDecodeError:
            choice = None
        selected = None
        matches = []
        if type(choice) is int and 1 <= choice <= len(offered):
            selected = offered[choice - 1]
            matches = table[selected]
        report = {
            "seed": seed,
            "question": row["question"],
            "offered": offered,
            "raw": raw,
            "selected": selected,
            "paths": matches,
        }
        filename = "choice.json" if seed is None else f"choice-{seed}.json"
        (directory / filename).write_text(json.dumps(report, indent=2) + "\n")
        print(case, choice, selected, [m["terminal"] for m in matches], flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("gguf", type=Path)
    parser.add_argument("cases", nargs="+")
    parser.add_argument("--seed", type=int)
    args = parser.parse_args()
    evaluate(args.root, args.gguf, args.cases, args.seed)
