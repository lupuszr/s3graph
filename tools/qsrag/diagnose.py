"""Reproduce the Mira ranking and isolate attention and classifier effects.

Run against the demo database. Only temporary checkpoint copies are modified.
"""

import argparse
import json
import statistics
import subprocess
import tempfile
from pathlib import Path


def ablate(weights, mode):
    if mode == "uniform_attention":
        for direction in ("forward", "reverse"):
            for layer in weights[direction]:
                for name in ("query", "attention"):
                    layer[name] = [0.0] * len(layer[name])
        return
    size = weights["heads"] * weights["width"]
    stride = 2 * weights["dim"] + 4 * size
    left, right = {
        "no_object_forward": (stride - 2 * size, stride - size),
        "no_object_reverse": (stride - size, stride),
        "no_object": (stride - 2 * size, stride),
        "no_predicate": (weights["dim"] + 2 * size, stride - 2 * size),
    }[mode]
    # Zero columns in the first MLP layer before ReLU, then run inference again.
    for start in range(0, len(weights["first"]), stride):
        weights["first"][start + left : start + right] = [0.0] * (right - left)


def evaluate_control(root, binary):
    """Compare equal evidence budgets using the existing held-out split and encoder."""
    from evaluate import metrics, read
    from model import shortest_paths

    rows = list(read(root / "test.jsonl"))
    positive = [shortest_paths(r["graph"], r["topics"], r["answers"]) for r in rows]
    report = {"questions": len(rows), "triples": sum(len(r["graph"]) for r in rows)}
    with tempfile.TemporaryDirectory() as folder:
        temp = Path(folder)
        for name in ("texts.json", "vectors.f32", "encoder.json", "test.jsonl"):
            (temp / name).symlink_to((root / name).resolve())
        weights = json.loads((root / "weights.json").read_text())
        ablate(weights, "no_object_forward")
        (temp / "weights.json").write_text(json.dumps(weights))
        for mode, directory in (("original", root), ("no_object_forward", temp)):
            output = subprocess.check_output([binary, directory, "triples"])
            scored = [json.loads(line) for line in output.splitlines()]
            if not rows or [r["id"] for r in rows] != [s["id"] for s in scored]:
                raise ValueError("test question mismatch")
            report[mode] = {}
            for k in (5, 100):
                cases = [
                    metrics(row, targets, score["fixed"][:k])
                    for row, targets, score in zip(rows, positive, scored)
                ]
                report[mode][f"top_{k}"] = {
                    key: statistics.mean(case[key] for case in cases)
                    for key in (
                        "edges",
                        "answer_recall",
                        "connected_recall",
                        "path_recall",
                    )
                }
    return report


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--binary", default="target/release/s3graph")
    parser.add_argument(
        "--evaluate",
        type=Path,
        metavar="QSRAG_EVAL",
        help="run the held-out comparison instead of the Mira example",
    )
    args = parser.parse_args()
    root = args.directory
    if args.evaluate:
        print(json.dumps(evaluate_control(root, args.evaluate), indent=2))
        return
    original = root / "weights.json"
    results = {}
    with tempfile.TemporaryDirectory() as temp:
        for mode in (
            "original",
            "one_hop",
            "uniform_attention",
            "no_object_forward",
            "no_object_reverse",
            "no_object",
            "no_predicate",
        ):
            path = original
            if mode not in ("original", "one_hop"):
                weights = json.loads(original.read_text())
                ablate(weights, mode)
                path = Path(temp) / "control.json"
                path.write_text(json.dumps(weights, separators=(",", ":")))
            command = [
                args.binary,
                "tx",
                root / "demo",
                "--vectors",
                root / "demo-vectors.json",
                "qsrag",
                "--topic",
                "https://example.org/Mira",
                "--graph",
                "https://example.org/people",
                "--weights",
                path,
                "--top-k",
                "5",
                "--hops",
                "1" if mode == "one_hop" else "2",
                "--explain",
                "In what country was Mira born?",
            ]
            data = json.loads(subprocess.check_output(command))
            if data["truncated"] or data["candidates"] != (
                3 if mode == "one_hop" else 7
            ):
                raise ValueError("expected the unmodified demo graph")
            results[mode] = [
                {
                    key: edge[key]
                    for key in ("rank", "subject", "predicate", "object", "logit")
                }
                for edge in data["ranking"]
            ]
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
