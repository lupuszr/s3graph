"""Verify paired retriever inputs and summarize the household and WebQSP ablations."""

import argparse
import json
import statistics
from collections import Counter
from pathlib import Path

from answer_retrieved import display, evidence
from chain_bench import MODES
from dbpedia_people import TWO_HOMES
from full_household import QUESTION, write
from select_path import options


def load(path):
    return json.loads(path.read_bytes())


def save_rows(path, rows):
    with path.open("w") as dst:
        for row in rows:
            dst.write(json.dumps(row, ensure_ascii=False, allow_nan=False) + "\n")


def decision(folder, menu, suffix, expected):
    choice = load(folder / f"choice{suffix}.json")
    offered = [tuple(p) for p in choice["offered"]]
    if sorted(offered) != sorted(menu):
        raise ValueError("the offered paths do not match the model evidence")
    try:
        n = json.loads(choice["raw"])
    except ValueError:
        n = None
    key = offered[n - 1] if type(n) is int and 1 <= n <= len(offered) else None
    paths = menu.get(key, [])
    if paths != choice["paths"]:
        raise ValueError("incorrect endpoints")
    return {
        "raw": choice["raw"],
        "offered": offered,
        "paths": paths,
        "supported": bool(expected) and len(paths) == 1 and paths[0]["ids"] == expected,
    }


def inspect(folder):
    info = load(folder / "audit.json")
    link = load(folder / "link.json")
    rank = load(folder / "ranking.json")
    answer = load(folder / "answer.json")
    io = load(folder / "io.json")
    positions = info["selected_positions"]
    gold = info["reference"]
    chain = [t for t in info["chain"] if t]
    if bool(gold) != bool(positions) or (gold and len(chain) != 3):
        raise ValueError("incomplete reference in the candidate graph")
    facts = {str(k): v for k, v in evidence(rank, link["topic"], False).items()}
    if (
        rank["question"] != QUESTION
        or answer["question"] != QUESTION
        or answer["facts"] != facts
    ):
        raise ValueError("changed model input")
    if rank["truncated"] or len(facts) != answer["count"]:
        raise ValueError("incomplete evidence")
    for step, position in zip(chain, positions):
        if position and facts[str(position)] != [
            display(step[k]) for k in ("subject", "predicate", "object")
        ]:
            raise ValueError("invalid path position")
    raw = answer["raw"].removeprefix("```json").removesuffix("```").strip()
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        parsed = None
    valid = (
        isinstance(parsed, dict)
        and isinstance(parsed.get("answer"), str)
        and isinstance(parsed.get("evidence"), list)
    )
    label = parsed["answer"].strip().removesuffix(".") if valid else "INVALID"
    refs = parsed["evidence"] if valid else []
    name = display(gold).removeprefix("dbr:") if gold else "UNKNOWN"
    correct = label in (name, "dbr:" + name) if gold else label == "UNKNOWN"
    present = bool(positions) and all(positions)
    cited = (
        present
        and correct
        and all(type(i) is int and str(i) in facts for i in refs)
        and all(i in refs for i in positions)
    )
    counts = Counter((p, o) for _, p, o in facts.values())
    menu = options(dict(rank, topic=link["topic"], hops=3))
    return {
        "pool": load(folder / "pool.json")["sha256"],
        "topic": link["topic"],
        "candidates": rank["candidates"],
        "reads": io["reader"]["reads"],
        "bytes": io["reader"]["bytes"],
        "retrieval_trace_ms": io["elapsed_ms"],
        "generation_ms": answer["elapsed_ms"],
        "expected": name,
        "raw": answer["raw"],
        "label": label,
        "correct": correct,
        "chain_present": present,
        "chain_cited": cited,
        "chain_positions": positions,
        "chain_trace": chain,
        "claims": len(counts),
        "most_repeated": counts.most_common(1)[0],
        "choice": decision(folder, menu, "", positions),
        "shuffles": [decision(folder, menu, f"-{i}", positions) for i in range(5)]
        if gold
        else [],
        "facts": facts,
    }


def summarize(rows):
    supported = [r for r in rows if r["expected"] != "UNKNOWN"]
    (control,) = [r for r in rows if r["expected"] == "UNKNOWN"]
    shuffled = [s for r in supported for s in r["shuffles"]]
    return {
        "questions_with_answer": len(supported),
        "complete": sum(r["chain_present"] for r in supported),
        "complete_in_first_10": sum(
            bool(r["chain_present"] and max(r["chain_positions"]) <= 10)
            for r in supported
        ),
        "correct": sum(r["correct"] for r in supported),
        "cited": sum(r["chain_cited"] for r in supported),
        "control": control["label"],
        "mean_unique_claims": statistics.mean(r["claims"] for r in supported),
        "mean_largest_group": statistics.mean(r["most_repeated"][1] for r in supported),
        "path_correct": sum(r["choice"]["supported"] for r in supported),
        "shuffle_correct": sum(p["supported"] for p in shuffled),
        "shuffle_rows": len(shuffled),
        "shuffle_prompts": len({tuple(map(tuple, p["offered"])) for p in shuffled}),
        "median_trace_ms": statistics.median(r["retrieval_trace_ms"] for r in rows),
        "median_generation_ms": statistics.median(r["generation_ms"] for r in rows),
    }


def households(root, dest):
    groups = {}
    checks = {}
    all_rows = []
    for mode in MODES:
        rows = []
        for case in TWO_HOMES:
            row = inspect(root / mode / case)
            paired = [
                row[k]
                for k in ("pool", "topic", "candidates", "reads", "bytes", "expected")
            ] + [len(row["facts"])]
            if checks.setdefault(case, paired) != paired:
                raise ValueError(
                    f"unequal pool, I/O, topic, target or prompt size in {mode}/{case}"
                )
            rows.append(row)
            all_rows.append(dict(mode=mode, case=case, **row))
        groups[mode] = summarize(rows)
    save_rows(dest / "household.jsonl", all_rows)
    return groups


def adaptive_households(root, dest):
    from path_bench import ROUTES

    frozen = Path(__file__).resolve().parents[2] / "evidence/qsrag/chain-ablation"
    prior = {
        (r["mode"], r["case"]): r
        for r in map(json.loads, (frozen / "household.jsonl").read_text().splitlines())
    }
    rows = []
    for case in TWO_HOMES:
        folder = root / "auto" / case
        row = inspect(folder)
        route = load(folder / "ranking.json")["decision"]
        chosen = ROUTES[route["chosen"]]
        for k in ("pool", "topic", "expected", "reads", "bytes", "candidates"):
            if row[k] != prior[chosen, case][k]:
                raise ValueError(f"changed {k} in {case}")
        if (
            route["budget"] != len(row["facts"])
            or row["facts"] != prior[chosen, case]["facts"]
        ):
            raise ValueError(f"changed evidence order in {case}")
        rows.append(dict(mode="auto", case=case, decision=route, **row))
    save_rows(dest / "household.jsonl", rows)
    return {
        mode: summarize([prior[mode, case] for case in TWO_HOMES]) for mode in MODES
    } | {"auto": summarize(rows)}


def holdout(root, dest, modes=MODES):
    frozen = Path(__file__).resolve().parents[2] / "evidence/qsrag/holdout"
    plan = load(frozen / "plan.json")
    strict = load(frozen / "strict.json")
    previous = {
        r["id"]: r
        for r in map(json.loads, (frozen / "questions.jsonl").read_text().splitlines())
    }
    rows = []
    for group in ("small", "large"):
        directory = root / f"web-{group}"
        report = load(directory / "paths.json")
        split = [
            json.loads(line)
            for line in (directory / "path-questions.jsonl").read_text().splitlines()
        ]
        if (
            len(split) != report["questions"]
            or [r["id"] for r in split] != plan["groups"][group]["ids"]
        ):
            raise ValueError("unexpected holdout split")
        ids = set(strict[group])
        if not ids.issubset({r["id"] for r in split}):
            raise ValueError("missing strict question")
        for row in split:
            old = previous[row["id"]]
            if row["paths"] != old["paths"] or old["strict"] != (row["id"] in ids):
                raise ValueError("baseline metrics or cohort changed")
            rows.append(
                dict(group=group, strict=old["strict"], graph=old["graph"], **row)
            )
        write(dest / f"web-{group}.json", report)
    if len({r["id"] for r in rows}) != len(rows):
        raise ValueError("question appears in both splits")
    save_rows(dest / "web-questions.jsonl", rows)
    return {
        "all": coverage(rows, modes),
        "strict": coverage([r for r in rows if r["strict"]], modes),
    }


def coverage(rows, modes=MODES):
    from holdout_report import interval

    summaries = {}
    for budget in ("small", "fixed", "adaptive"):
        summaries[budget] = {}
        for mode in modes:
            recalls = [r[mode][budget]["connected_recall"] for r in rows]
            baseline = [r["paths"][budget]["connected_recall"] for r in rows]
            diff = [x - y for x, y in zip(recalls, baseline)]
            summaries[budget][mode] = {
                "questions": len(rows),
                "mean": statistics.mean(recalls),
                "delta": statistics.mean(diff),
                "paired_95": interval(rows, diff),
                "full": sum(v == 1 for v in recalls),
                "partial": sum(0 < v < 1 for v in recalls),
                "missing": sum(v == 0 for v in recalls),
                "better": sum(d > 0 for d in diff),
                "worse": sum(d < 0 for d in diff),
                "mean_edges": statistics.mean(r[mode][budget]["edges"] for r in rows),
            }
            if mode == "auto":
                decisions = [r["decisions"][budget]["chosen"] for r in rows]
                candidates = [
                    [r[m][budget]["connected_recall"] for m in modes if m != "auto"]
                    for r in rows
                ]
                # This upper bound uses the reference answers after inference.
                # Ties where all selectors agree provide no evidence about routing.
                summaries[budget][mode].update(
                    choices=Counter(decisions),
                    different=sum(min(x) != max(x) for x in candidates),
                    missed_best=sum(a < max(x) for a, x in zip(recalls, candidates)),
                    oracle=statistics.mean(max(x) for x in candidates),
                    worse_ids=[r["id"] for r, d in zip(rows, diff) if d < 0],
                )
    return summaries


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--adaptive-ranking", action="store_true")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    if args.adaptive_ranking:
        from path_bench import AUTO_MODES

        modes = AUTO_MODES
        household = adaptive_households
    else:
        modes = MODES
        household = households
    summary = {
        "household": household(args.root, args.output),
        "webqsp": holdout(args.root, args.output, modes),
    }
    write(args.output / "summary.json", summary)


if __name__ == "__main__":
    main()
