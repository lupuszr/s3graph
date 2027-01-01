"""Repeat the pilot's local Qwen check with the matched five-triple selections."""

import argparse
import gzip
import json
from itertools import zip_longest
from pathlib import Path

from full_graphs import raw_rows
from path_answers import answer, distance


def judge(row, indices, text):
    exact = " ".join(text.casefold().split()) == " ".join(
        row["answers"][0].casefold().split()
    )
    subset = dict(row, graph=[row["graph"][j] for j in indices])
    return {
        "output": text,
        "status": "exact"
        if exact
        else "unknown"
        if text.upper() == "UNKNOWN"
        else "wrong",
        "connected": distance(subset) is not None,
    }


def generate(root, out, model):
    with gzip.open(out / "test.jsonl.gz", "rt") as src:
        cases = [json.loads(line) for line in src]
    n = 0
    with (out / "answers.jsonl").open("x") as dest:
        for row, case in zip_longest(raw_rows(root, "test"), cases):
            if not row or not case or row["id"] != case["id"]:
                raise ValueError("input order mismatch")
            if len(set(row["answers"])) != 1 or distance(row) != 2:
                continue
            record = {"id": case["id"]}
            outputs = {}
            for model_name, results in case["results"].items():
                indices = tuple(results["top5"])
                if indices not in outputs:
                    outputs[indices] = answer(model, row, indices)
                result = judge(row, indices, outputs[indices])
                if result["connected"] != bool(
                    results["metrics"]["small"]["paths"]["connected"]
                ):
                    raise ValueError("inconsistent reference path")
                record[model_name] = result
            print(json.dumps(record), file=dest, flush=True)
            n += 1
            if n % 10 == 0:
                print(n, "paired answers", flush=True)
    if n != sum(r["hops"] == 2 and r["references"] == 1 for r in cases):
        raise ValueError("incomplete answer evaluation")
    print("completed", n, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("gguf", type=Path)
    args = parser.parse_args()
    generate(args.root, args.out, args.gguf)
