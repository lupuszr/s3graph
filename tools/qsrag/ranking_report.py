"""Paired fixed-budget comparisons against the archived router and validation replay."""

import argparse
import statistics
from collections import Counter
from pathlib import Path

from chain_report import load, save_rows
from full_household import write
from holdout_report import interval
from path_answers import read
from path_bench import BUDGETS, ROUTES


def paired(rows):
    before = [r[r["previous_fixed"]]["fixed"]["connected_recall"] for r in rows]
    after = [r["auto"]["fixed"]["connected_recall"] for r in rows]
    diff = [a - b for a, b in zip(after, before)]
    inspected = sorted(r["decisions"]["fixed"]["inspected"] for r in rows)
    return {
        "questions": len(rows),
        "graphs": len({r["graph"] for r in rows}),
        "previous": statistics.mean(before),
        "current": statistics.mean(after),
        "delta": statistics.mean(diff),
        "paired_95": interval(rows, diff),
        "better": [r["id"] for r, d in zip(rows, diff) if d > 0],
        "worse": [r["id"] for r, d in zip(rows, diff) if d < 0],
        "previous_choices": Counter(r["previous_fixed"] for r in rows),
        "inspected_median": statistics.median(inspected),
        "inspected_max": max(inspected),
        "beyond_two_windows": sum(n > 200 for n in inspected),
    }


def report(out, validation):
    root = Path(__file__).resolve().parents[2] / "evidence/qsrag"
    old = {r["id"]: r for r in read(root / "adaptive-ranking/web-questions.jsonl")}
    rows = read(out / "web-questions.jsonl")
    if [r["id"] for r in rows] != list(old):
        raise ValueError("different questions")
    for row in rows:
        prev = old[row["id"]]
        if any(
            prev[k] != row[k] for k in ("strict", "graph", "paths", "chains", "diverse")
        ):
            raise ValueError("control results changed")
        for k in BUDGETS:
            route = ROUTES[prev["decisions"][k]["chosen"]]
            if row[route][k] != prev["auto"][k] or (
                k != "fixed" and row["auto"][k] != prev["auto"][k]
            ):
                raise ValueError("unexpected ranking change")
        row["previous_fixed"] = ROUTES[prev["decisions"]["fixed"]["chosen"]]
    extra = read(validation / "validation.jsonl")
    info = load(validation / "validation.json")
    if (
        info["weights"] != load(root / "holdout/plan.json")["weights"]
        or len(extra) != info["questions"]
    ):
        raise ValueError("validation input mismatch")
    if {r["id"] for r in extra}.intersection(old) or {
        r["graph"] for r in extra
    }.intersection(r["graph"] for r in rows):
        raise ValueError("shared validation questions or graphs")
    save_rows(out / "validation.jsonl", extra)
    write(out / "validation.json", info)
    write(
        out / "paired.json",
        {
            "strict": paired([r for r in rows if r["strict"]]),
            "all": paired(rows),
            "validation": paired(extra),
        },
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("out", type=Path)
    parser.add_argument("validation", type=Path)
    args = parser.parse_args()
    report(args.out, args.validation)
