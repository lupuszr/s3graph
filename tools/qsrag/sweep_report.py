"""Recompute paired statistics and audit the full WebQSP sweep."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path
from statistics import mean

from full_data import SPLITS, digest
from full_graphs import load
from holdout_report import interval
from sweep_eval import BASELINE, BUDGETS, POLICIES, average, choose, measure, save
from sweep_train import EPOCHS, RUNS

MODELS = ("pilot", "full", "tuned")
COHORT = (
    Path(__file__).resolve().parents[2]
    / "evidence"
    / "qsrag"
    / "holdout"
    / "strict.json"
)


def graph_key(g):
    h = hashlib.sha256()
    for x in (g.nodes, g.rels, g.edges):
        h.update(x.size.to_bytes(8, "little"))
        h.update(x.tobytes())
    return h.hexdigest()


def audit(root, out, with_answers):
    select = json.loads((out / "selection.json").read_text())
    result = json.loads((out / "test.json").read_text())
    if choose(select["models"]) != select["winner"]:
        raise ValueError("selection mismatch")
    expected = {f"{name}/epoch-{ep}" for name in RUNS for ep in EPOCHS}
    if set(select["models"]) != expected:
        raise ValueError("incomplete sweep")
    for key, run in select["models"].items():
        if run["sha256"] != digest(root / (key + ".json")):
            raise ValueError("checkpoint changed")
    for name, model in (("full", BASELINE), ("tuned", select["winner"])):
        if result[name]["sha256"] != select["models"][model]["sha256"]:
            raise ValueError("incorrect checkpoint")
    for split, models in [("validation", select["models"]), ("test", result)]:
        with gzip.open(out / f"{split}.jsonl.gz", "rt") as f:
            rows = [json.loads(line) for line in f]
        if len(rows) != SPLITS[split] or len({r["id"] for r in rows}) != len(rows):
            raise ValueError("missing or duplicated questions")
        for key, model in models.items():
            if average([r["results"][key]["metrics"] for r in rows]) != model["scores"]:
                raise ValueError("incorrect summary")
        for g, row in zip(load(root, split), rows):
            if (
                g.info["id"] != row["id"]
                or row["hops"] != g.info["hops"]
                or row["candidates"] != g.edges.shape[1]
                or row["references"] != len(g.answers)
            ):
                raise ValueError("graph mismatch")
            row["graph"] = graph_key(g)
            row["available"] = int((g.answers >= 0).sum())
            for item in row["results"].values():
                if measure(g, item["top5"]) != item["metrics"]["small"]["paths"]:
                    raise ValueError("incorrect five-edge selection score")
    if with_answers:
        qa = [
            json.loads(line)
            for line in (out / "answers.jsonl").read_text().splitlines()
        ]
        expected = [r for r in rows if r["hops"] == 2 and r["references"] == 1]
        if [q["id"] for q in qa] != [r["id"] for r in expected]:
            raise ValueError("missing or misaligned paired predictions")
        for r, q in zip(expected, qa):
            r["qa"] = q
            for m in MODELS:
                if q[m]["connected"] != bool(
                    r["results"][m]["metrics"]["small"]["paths"]["connected"]
                ):
                    raise ValueError("answer path mismatch")
    return rows


def change(rows, value, before, after):
    diff = [value(r, after) - value(r, before) for r in rows]
    return {
        "gain": mean(diff),
        "interval": interval(rows, diff),
        "better": sum(d > 0 for d in diff),
        "worse": sum(d < 0 for d in diff),
    }


def in_graph_recall(row, checkpoint, budget, policy):
    """SubgraphRAG convention. Call only for cases with an available reference."""
    value = row["results"][checkpoint]["metrics"][budget][policy]["answer"]
    hits = round(value * row["references"])
    if not 0 <= hits <= row["available"] or hits / row["references"] != value:
        raise ValueError("invalid answer count")
    return hits / row["available"]


def summarize(rows, paired):
    qa = [r for r in rows if "qa" in r]
    available = [r for r in rows if r["available"]]
    result = {
        "n": len(rows),
        "graphs": len({r["graph"] for r in rows}),
        "triples": sum(r["candidates"] for r in rows),
        "ceiling": mean(r["available"] / r["references"] for r in rows),
        "available_questions": len(available),
        "partial_graphs": sum(r["available"] < r["references"] for r in available),
        "in_graph_recall": {
            m: {
                b: {
                    p: mean(in_graph_recall(r, m, b, p) for r in available)
                    for p in POLICIES
                }
                for b in BUDGETS
            }
            for m in MODELS
            if available
        },
        "retrieval": {
            m: average([r["results"][m]["metrics"] for r in rows]) for m in MODELS
        },
    }
    if qa:
        counts = {"n": len(qa)}
        for model in MODELS:
            answers = [q["qa"][model] for q in qa]
            c = {
                s: sum(a["status"] == s for a in answers)
                for s in ("exact", "wrong", "unknown")
            }
            c["connected"] = sum(a["connected"] for a in answers)
            c["supported_exact"] = sum(
                a["connected"] and a["status"] == "exact" for a in answers
            )
            counts[model] = c
        result["answers"] = counts
    if paired:
        result["comparison"] = {}
        for first, last in (("pilot", "tuned"), ("full", "tuned"), ("pilot", "full")):
            delta = {}
            for budget, metric in (
                ("fixed", "answer"),
                ("small", "connected"),
                ("adaptive", "connected"),
            ):
                delta[budget] = change(
                    rows,
                    lambda r, m, b=budget, k=metric: r["results"][m]["metrics"][b][
                        "paths"
                    ][k],
                    first,
                    last,
                )
            if qa:
                delta["answers"] = change(
                    qa, lambda r, m: r["qa"][m]["status"] == "exact", first, last
                )
            if available:
                delta["in_graph_at_100"] = change(
                    available,
                    lambda r, m: in_graph_recall(r, m, "fixed", "paths"),
                    first,
                    last,
                )
            result["comparison"][first + "_" + last] = delta
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--retrieval-only", action="store_true")
    args = parser.parse_args()
    rows = audit(args.root, args.out, not args.retrieval_only)
    cohort = {i for ids in json.loads(COHORT.read_text()).values() for i in ids}
    pilot = json.loads((COHORT.parent.parent / "per-question.json").read_text())
    previous = {r["id"] for r in pilot}
    group_info = json.loads(COHORT.with_name("plan.json").read_text())["groups"]
    previous.update(i for group in group_info.values() for i in group["ids"])
    groups = {
        "all": rows,
        "prior392": [r for r in rows if r["id"] in cohort],
        "new1102": [r for r in rows if r["id"] not in previous],
    }
    if len(groups["prior392"]) != len(cohort) or len(groups["new1102"]) != 1102:
        raise ValueError("prior cohort missing")
    for h in (0, 1, 2, None):
        groups[f"hops_{h}"] = [r for r in rows if r["hops"] == h]
    stats = {
        k: summarize(group, k in ("all", "prior392", "new1102"))
        for k, group in groups.items()
    }
    save(args.out / "summary.json", stats)
    for key, r in stats.items():
        print(
            key,
            r["n"],
            [round(r["retrieval"][m]["fixed"]["paths"]["answer"], 5) for m in MODELS],
            r.get("answers"),
        )


if __name__ == "__main__":
    main()
