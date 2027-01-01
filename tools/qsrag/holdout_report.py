"""Audit a frozen holdout and summarize paired retrieval and answer coverage."""

import argparse
import hashlib
import json
import statistics
from collections import defaultdict
from itertools import zip_longest
from pathlib import Path

import numpy as np
from holdout import GROUPS, digest, normalize
from model import shortest_paths
from path_answers import distance, read

MODES = ("triples", "hybrid", "logit-paths", "paths")
BUDGETS = ("small", "fixed", "adaptive")


def fingerprint(row):
    return hashlib.sha256(
        json.dumps(row["graph"], separators=(",", ":")).encode()
    ).hexdigest()


def supervision(row):
    labels = shortest_paths(row["graph"], row["topics"], row["answers"])
    return {tuple(row["graph"][i]) for i in labels}


def audit(pilot, run):
    topics, graphs, ids, texts = set(), set(), set(), set()
    fitted_edges, positives = set(), set()
    for split in ("train", "test"):
        for row in read(pilot / f"{split}.jsonl"):
            # train.py skips graphs that have no positive edges.
            if split == "train" and (labels := supervision(row)):
                fitted_edges.update(map(tuple, row["graph"]))
                positives.update(labels)
            topics.update(row["topics"])
            graphs.add(fingerprint(row))
            ids.add(row["id"])
            texts.add(normalize(row["question"]))
    entities = {node for s, _, o in fitted_edges for node in (s, o)}
    plan = json.loads((run / "plan.json").read_text())
    strict = json.loads((run / "strict.json").read_text())
    if digest(pilot / "weights.json") != plan["weights"]:
        raise ValueError("pilot checkpoint changed")
    for group in GROUPS:
        root = run / group
        expected = plan["groups"][group]
        if (
            digest(root / "weights.json") != plan["weights"]
            or digest(root / "test.jsonl") != expected["test_sha256"]
        ):
            raise ValueError("holdout inputs changed")
        cases = read(root / "paired/path-questions.jsonl")
        if [r["id"] for r in cases] != expected["ids"]:
            raise ValueError("unexpected question order")
        outputs = read(root / "answers.jsonl")
        answers = iter(outputs)
        clean_ids = []
        for row, case in zip_longest(test_rows(root), cases):
            if row is None or case is None:
                raise ValueError("test and result counts differ")
            qid, text, key = row["id"], normalize(row["question"]), fingerprint(row)
            if qid in ids or text in texts or qid != case["id"]:
                raise ValueError("overlapping or misaligned question")
            ids.add(qid)
            texts.add(text)
            clean = not topics.intersection(row["topics"]) and key not in graphs
            if clean:
                clean_ids.append(qid)
            depth = distance(row)
            if depth != case["nearest_answer_hops"]:
                raise ValueError("inconsistent reference distance")
            qa = None
            if depth == 2 and len(set(row["answers"])) == 1:
                qa = next(answers, None)
                if not qa or qa["id"] != qid:
                    raise ValueError(f"missing paired generation for {qid}")
                for mode in ("triples", "paths"):
                    output = qa[mode]
                    exact = " ".join(output["output"].casefold().split()) == " ".join(
                        row["answers"][0].casefold().split()
                    )
                    status = (
                        "exact"
                        if exact
                        else (
                            "unknown"
                            if output["output"].upper() == "UNKNOWN"
                            else "wrong"
                        )
                    )
                    if output["status"] != status or output["connected"] != bool(
                        case[mode]["small"]["connected_recall"]
                    ):
                        raise ValueError("answer check failed")
            labels = supervision(row)
            yield dict(
                case,
                group=group,
                strict=clean,
                graph=key,
                candidates=len(row["graph"]),
                topic_seen_as_entity=bool(entities.intersection(row["topics"])),
                seen_candidates=sum(tuple(e) in fitted_edges for e in row["graph"]),
                path_edges=len(labels),
                seen_path_edges=len(labels & fitted_edges),
                seen_as_positive=len(labels & positives),
                qa=qa,
            )
        if clean_ids != strict[group] or next(answers, None) is not None:
            raise ValueError("cohort or answer mismatch")


def test_rows(root):
    with (root / "test.jsonl").open() as source:
        for line in source:
            yield json.loads(line)


def interval(rows, delta):
    """Resample whole candidate graphs to keep related questions together."""
    groups = defaultdict(list)
    for row, diff in zip(rows, delta):
        groups[row["graph"]].append(diff)
    totals = np.array([sum(v) for v in groups.values()])
    counts = np.array([len(v) for v in groups.values()])
    rng = np.random.default_rng(42)
    samples = []
    for _ in range(20):
        index = rng.integers(len(groups), size=(500, len(groups)))
        samples.extend(totals[index].sum(axis=1) / counts[index].sum(axis=1))
    return np.quantile(samples, [0.025, 0.975]).tolist()


def paired(rows, value):
    delta = [value(row, "paths") - value(row, "triples") for row in rows]
    return {
        "gain": statistics.mean(delta),
        "interval": interval(rows, delta),
        "better": sum(d > 0 for d in delta),
        "worse": sum(d < 0 for d in delta),
    }


def summarize(rows):
    result = {
        "questions": len(rows),
        "graphs": len({r["graph"] for r in rows}),
        "triples": sum(r["candidates"] for r in rows),
        "overlap": {
            key: sum(r[key] for r in rows)
            for key in (
                "topic_seen_as_entity",
                "seen_candidates",
                "path_edges",
                "seen_path_edges",
                "seen_as_positive",
            )
        },
    }
    for budget in BUDGETS:
        result[budget] = {
            mode: {
                metric: statistics.mean(r[mode][budget][metric] for r in rows)
                for metric in (
                    "edges",
                    "connected_recall",
                    "answer_recall",
                    "path_recall",
                )
            }
            for mode in MODES
        }
        result[budget]["paired"] = paired(
            rows, lambda r, m, k=budget: r[m][k]["connected_recall"]
        )
    answers = [r for r in rows if r["qa"]]
    if answers:
        qa = {"questions": len(answers)}
        for mode in ("triples", "paths"):
            obs = [r["qa"][mode] for r in answers]
            qa[mode] = {
                s: sum(x["status"] == s for x in obs)
                for s in ("exact", "unknown", "wrong")
            }
            qa[mode]["connected"] = sum(x["connected"] for x in obs)
            qa[mode]["supported_exact"] = sum(
                x["connected"] and x["status"] == "exact" for x in obs
            )
        qa["paired"] = paired(answers, lambda r, m: r["qa"][m]["status"] == "exact")
        result["answers"] = qa
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("pilot", type=Path)
    parser.add_argument("run", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    rows = list(audit(args.pilot, args.run))
    fresh = [r for r in rows if r["strict"]]
    report = {
        "strict": summarize(fresh),
        "all_new_questions": summarize(rows),
        "unseen_entity": summarize([r for r in fresh if not r["topic_seen_as_entity"]]),
    }
    for group in GROUPS:
        report[group] = summarize([r for r in fresh if r["group"] == group])
    for depth in (0, 1, 2, None):
        subset = [r for r in fresh if r["nearest_answer_hops"] == depth]
        if subset:
            report[f"hops_{depth}" if depth is not None else "missing"] = summarize(
                subset
            )
    args.output.mkdir(exist_ok=True, parents=True)
    (args.output / "metrics.json").write_text(
        json.dumps(report, indent=2, allow_nan=False) + "\n"
    )
    (args.output / "questions.jsonl").write_text(
        "".join(
            json.dumps(r, separators=(",", ":"), allow_nan=False) + "\n" for r in rows
        )
    )
    print(json.dumps(report["strict"], indent=2))


if __name__ == "__main__":
    main()
