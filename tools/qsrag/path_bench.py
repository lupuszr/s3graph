"""Paired QR-GAT ranking experiment. Only the evaluator reads gold answers."""

import argparse
import json
import math
import re
import statistics
import subprocess
import sys
from pathlib import Path

from evaluate import metrics, read
from model import shortest_paths
from path_answers import distance

MODES = ["triples", "hybrid", "logit-paths", "paths"]
CHAIN_MODES = ["paths", "chains", "diverse", "both"]
AUTO_MODES = ["paths", "chains", "diverse", "auto"]
ROUTES = {"paths": "paths", "chains": "chains", "diverse-paths": "diverse"}
BUDGETS = ["small", "fixed", "adaptive"]


def timed_pass(binary, root, mode, stem):
    # Each fresh process includes the embedding table in its peak RSS.
    mac = sys.platform == "darwin"
    timer = (
        ["/usr/bin/time", "-l"]
        if mac
        else ["/usr/bin/time", "-f", "%M maximum RSS KiB"]
    )
    with stem.with_suffix(".jsonl").open("wb") as out:
        proc = subprocess.run(
            [*timer, binary, root, mode],
            check=False,
            stdout=out,
            stderr=subprocess.PIPE,
            text=True,
        )
    stem.with_suffix(".log").write_text(proc.stderr)
    proc.check_returncode()
    match = re.search(r"(\d+)\s+maximum (?:resident set size|RSS KiB)", proc.stderr)
    if not match:
        raise ValueError("missing peak RSS in timer output")
    results = list(read(stem.with_suffix(".jsonl")))
    timing = {"rss_bytes": int(match[1]) * (1 if mac else 1024)}
    for field in ["fixed_ms", "top100_ms", "ms"]:
        series = sorted(r[field] for r in results)
        timing[field + "_p50"] = statistics.median(series)
        timing[field + "_p95"] = series[math.ceil(0.95 * len(series)) - 1]
    return results, timing


def summarize(cases, baseline):
    summary = {
        key: (
            sum if key in ("full", "partial", "missing", "empty") else statistics.mean
        )(case[key] for case in cases)
        for key in cases[0]
    }
    delta = [
        x["connected_recall"] - y["connected_recall"] for x, y in zip(cases, baseline)
    ]
    summary.update(better=sum(d > 0 for d in delta), worse=sum(d < 0 for d in delta))
    return summary


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--binary", default="target/release/examples/qsrag_eval")
    parser.add_argument(
        "--compact",
        action="store_true",
        help="keep only the first raw output per mode after verifying subsequent rounds",
    )
    suite = parser.add_mutually_exclusive_group()
    suite.add_argument(
        "--chains",
        action="store_true",
        help="compare full chains and claim diversity against paths",
    )
    suite.add_argument(
        "--adaptive-ranking",
        action="store_true",
        help="check routing against all three fixed strategies",
    )
    parser.add_argument(
        "--rounds", type=int, choices=range(1, len(MODES) + 1), default=len(MODES)
    )
    args = parser.parse_args()
    modes = (
        AUTO_MODES if args.adaptive_ranking else CHAIN_MODES if args.chains else MODES
    )
    root, out = args.directory, args.output
    out.mkdir(parents=True, exist_ok=False)
    runs = {mode: [] for mode in modes}
    first = {}
    for round_id in range(args.rounds):
        # With four rounds each method occupies each position once.
        for mode in modes[round_id:] + modes[:round_id]:
            stem = out / f"{mode}-{round_id}"
            results, timing = timed_pass(args.binary, root, mode, stem)
            runs[mode].append(timing)
            for r in results:
                for key in ("ms", "fixed_ms", "top100_ms"):
                    del r[key]
            if results != first.setdefault(mode, results):
                raise ValueError(f"unstable selections in {mode}")
            if args.compact and round_id:
                stem.with_suffix(".jsonl").unlink()
            print(stem.name, "ok", flush=True)
    score(root, out, first, runs, modes)


def score(root, out, first, runs, modes=MODES):
    baseline = modes[0]
    rows = list(read(root / "test.jsonl"))
    train_ids = {x["id"] for x in read(root / "train.jsonl")}
    if not rows or any(len(v) != len(rows) for v in first.values()):
        raise ValueError("missing questions")
    if len({r["id"] for r in rows} - train_ids) != len(rows):
        raise ValueError("duplicate or overlapping question ids")
    evidence = []
    for i, row in enumerate(rows):
        targets = shortest_paths(row["graph"], row["topics"], row["answers"])
        base = first[baseline][i]
        case = {"id": row["id"], "nearest_answer_hops": distance(row)}
        for mode in modes:
            result = first[mode][i]
            if (
                result["id"] != row["id"]
                or result["mode"] != mode
                or result["logits"] != base["logits"]
                or len(result["logits"]) != len(row["graph"])
            ):
                raise ValueError("candidate or logit mismatch")
            case[mode] = {}
            for key in BUDGETS:
                ids = result[key]
                if len(ids) != len(base[key]):
                    raise ValueError("unequal evidence budget")
                if key == "adaptive" and any(
                    result["logits"][j] <= math.log(0.0001 / 0.9999) for j in ids
                ):
                    raise ValueError("ineligible edge")
                case[mode][key] = metrics(row, targets, ids)
                if mode == "auto":
                    decision = result["decisions"][key]
                    chosen = ROUTES[decision["chosen"]]
                    if ids != first[chosen][i][key] or decision["budget"] != len(ids):
                        raise ValueError(f"incorrect route for {row['id']}/{key}")
                    case.setdefault("decisions", {})[key] = decision
        evidence.append(case)

    report = {
        "questions": len(rows),
        "triples": sum(len(row["graph"]) for row in rows),
        "runs": runs,
        "median": {
            mode: {
                k: statistics.median(t[k] for t in runs[mode]) for k in runs[mode][0]
            }
            for mode in modes
        },
        "quality": {
            key: {
                mode: summarize(
                    [r[mode][key] for r in evidence],
                    [r[baseline][key] for r in evidence],
                )
                for mode in modes
            }
            for key in BUDGETS
        },
    }
    report["by_distance"] = {}
    for depth in dict.fromkeys(c["nearest_answer_hops"] for c in evidence):
        group = [c for c in evidence if c["nearest_answer_hops"] == depth]
        report["by_distance"][str(depth) if depth is not None else "missing"] = {
            "questions": len(group),
            "connected_recall": {
                key: {
                    mode: statistics.mean(
                        r[mode][key]["connected_recall"] for r in group
                    )
                    for mode in modes
                }
                for key in BUDGETS
            },
        }
    (out / "paths.json").write_text(
        json.dumps(report, indent=2, allow_nan=False) + "\n"
    )
    (out / "path-questions.jsonl").write_text(
        "".join(
            json.dumps(r, separators=(",", ":"), allow_nan=False) + "\n"
            for r in evidence
        )
    )


if __name__ == "__main__":
    main()
