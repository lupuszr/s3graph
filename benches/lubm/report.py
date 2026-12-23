"""Validate the fixed trial matrix and summarize only complete, correct runs."""
from collections import Counter
import json
import sys
from pathlib import Path
from statistics import median

engines = ["s3graph", "oxigraph", "blazegraph"]
if sys.argv[1:] == ["--plans"]:
    engines = ["s3graph", "lateral", "hash", "oxigraph", "blazegraph"]
elif sys.argv[1:]:
    raise SystemExit("usage: report.py [--plans]")
answers = json.loads(Path("answers.json").read_bytes())
queries = [f"q{i:02}" for i in range(1, 15)]
assert sorted(answers) == queries
scale = json.loads(Path("input.json").read_bytes()).get("universities", 1)
assert scale in (1, 10)
assert all(("published" in ref) == (scale == 1) for ref in answers.values())
data = [json.loads(line) for line in Path("runs.jsonl").read_text().splitlines()]
groups = {}
issues = []
for entry in data:
    trial = entry["trial"]
    name = entry["engine"]
    session = entry["series"] == "session"
    offset = (trial - 1) * 3
    ids = queries[offset:] + queries[:offset] if session else entry["order"][:1]
    assert entry["order"] == ids * 2
    key = name, "session" if session else ids[0], trial
    assert name in engines and key not in groups
    groups[key] = entry
    if (entry.get("error") or entry["status"] or entry["peak_bytes"] > 256 << 20
            or len(entry["runs"]) != len(ids) * 2):
        issues.append((key, entry.get("error", "incomplete")))
    for q, r in zip(entry["order"], entry["runs"]):
        ref = answers[q]
        if not (r["query"] == q and r["verified"] and r["rows"] == ref["rows"] == ref.get("published", r["rows"])
                and r["sha256"] == ref["sha256"]):
            issues.append((key, q, "mismatch"))
        if name in ("s3graph", "lateral", "hash"):
            assert r["io"]["gets"] == 0
for engine in engines:
    for q in queries + ["session"]:
        for trial in range(1, 6):
            if (engine, q, trial) not in groups:
                issues.append((engine, q, trial, "missing"))
if issues:
    raise SystemExit(f"Keep runs.jsonl and review failed cells before aggregation: {issues}")

def runs(engine, query):
    return [groups[engine, query, i] for i in range(1, 6)]


summary = {"workers": len(data), "executions": sum(len(a["runs"]) for a in data),
           "storage": json.loads(Path("storage.json").read_bytes()), "sessions": {}, "queries": {}}
for engine in engines:
    sessions = runs(engine, "session")
    totals = [[sum(r["query_ms"] for r in a["runs"][i:i+14]) for a in sessions] for i in [0, 14]]
    summary["sessions"][engine] = {
        "open": median(a["open_ms"] for a in sessions),
        "first_incl_open": median(v + a["open_ms"] for a, v in zip(sessions, totals[0])),
        "first": median(totals[0]), "second": median(totals[1]),
        "second_min": min(totals[1]), "second_max": max(totals[1]),
        "session_peak_mib": max(a["peak_bytes"] for a in sessions) / 2**20,
        "pair_peak_mib": max(a["peak_bytes"] for a in data if a["engine"] == engine
                             and a["series"] == "pair") / 2**20,
    }
for q in queries:
    stats = {"rows": answers[q]["rows"]}
    for engine in engines:
        pairs = runs(engine, q)
        second = [a["runs"][1]["query_ms"] for a in pairs]
        stats[engine] = {
            "incl_open": median(a["open_ms"] + a["runs"][0]["query_ms"] for a in pairs),
            "first": median(a["runs"][0]["query_ms"] for a in pairs),
            "repeat": median(second), "repeat_min": min(second), "repeat_max": max(second),
            "shared": median(r["query_ms"] for a in runs(engine, "session")
                             for r in a["runs"][14:] if r["query"] == q),
        }
    stats["s3graph"]["counters"] = {
        k: [median(a["runs"][i]["io"][k] for a in runs("s3graph", q)) for i in range(2)]
        for k in ["reads", "bytes", "decoded", "calls", "prefix_lookups", "subject_hits"]
    }
    if "lateral" in engines:
        for engine in ("s3graph", "lateral", "hash"):
            records = [r["io"] for a in runs(engine, "session")
                       for r in a["runs"][14:] if r["query"] == q]
            stats[engine]["calls"] = median(r["calls"] for r in records)
        decisions = [r["io"].get("joins", []) for a in data if a["engine"] == "s3graph"
                     for r in a["runs"] if r["query"] == q]
        assert len(decisions) == 20 and all(d == decisions[0] for d in decisions)
        stats["decisions"] = decisions[0]
        assert len(decisions[0]) < 128
        steps = {}
        for d in decisions[0]:
            steps.setdefault(d["step"], []).append(d["strategy"][0].upper())
        assert sorted(steps) == list(range(1, len(steps)+1))
        stats["plan"] = "".join(v[0] if len(set(v)) == 1 else "M" for _, v in sorted(steps.items()))
        if scale > 1:
            stats["batches"] = [len(v) for _, v in sorted(steps.items())]
    summary["queries"][q] = stats
print(summary["workers"], summary["executions"])
for engine in engines:
    print(engine, {k: round(v, 3) for k, v in summary["sessions"][engine].items()})
for metric in ["incl_open", "first", "repeat", "shared"]:
    print(metric, Counter(min(engines, key=lambda e: q[e][metric]) for q in summary["queries"].values()))
for q, row in summary["queries"].items():
    print(q, row["rows"], *[f"{row[e]['repeat']:.3f}" for e in engines],
          "shared", *[f"{row[e]['shared']:.3f}" for e in engines])
Path("summary.json").write_text(json.dumps(summary, indent=2) + "\n")

# An optional, separately rotated A/B experiment. Keep the primary matrix intact.
if "lateral" not in engines and Path("plans.jsonl").exists():
    plans = [json.loads(line) for line in Path("plans.jsonl").read_text().splitlines()]
    assert len(plans) == 10
    comparison = {}
    for name in ["s3graph", "hash"]:
        sessions = [r for r in plans if r["engine"] == name]
        assert sorted(r["trial"] for r in sessions) == [1, 2, 3, 4, 5]
        for r in sessions:
            assert "error" not in r and r["status"] == 0 and r["peak_bytes"] <= 256 << 20
            assert r["order"] == groups["s3graph", "session", r["trial"]]["order"]
            assert len(r["runs"]) == 28
            for q, res in zip(r["order"], r["runs"]):
                assert res["verified"] and res["query"] == q and res["sha256"] == answers[q]["sha256"]
        times = [sum(v["query_ms"] for v in r["runs"][14:]) for r in sessions]
        record = dict(second=median(times), second_min=min(times), second_max=max(times),
                      peak_mib=max(r["peak_bytes"] for r in sessions) / 2**20, queries={})
        for q in queries:
            samples = [v for r in sessions for v in r["runs"][14:] if v["query"] == q]
            record["queries"][q] = dict(ms=median(s["query_ms"] for s in samples),
                                         calls=median(s["io"]["calls"] for s in samples),
                                         yielded=median(s["io"]["yielded"] for s in samples))
        comparison[name] = record
    Path("plan-summary.json").write_text(json.dumps(comparison, indent=2) + "\n")
