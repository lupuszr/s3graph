"""Run the test-only operator enumeration, then check the full decision matrix."""
from collections import defaultdict
from itertools import product
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import time

import psutil


def measure():
    manifest = Path(os.environ["HARNESS"]).parents[1] / "Cargo.toml"
    build = subprocess.check_output(["cargo", "test", "--manifest-path", str(manifest), "--locked",
                                     "--lib", "--release", "--no-run", "--message-format=json"])
    executable, = (entry["executable"] for entry in map(json.loads, build.splitlines())
                   if entry.get("executable") and entry["target"]["name"] == "s3graph")
    cmd = [executable, "--ignored", "--exact", "adaptive::choices::compare_operators", "--nocapture"]
    scale = json.loads(Path("input.json").read_bytes()).get("universities", 1)
    start = time.monotonic()
    p = subprocess.Popen(cmd, env=dict(os.environ, S3GRAPH_LUBM=str(Path.cwd())))
    child = psutil.Process(p.pid)
    peak = 0
    while True:
        pid, status, usage = os.wait4(p.pid, os.WNOHANG)
        if pid:
            p.returncode = os.waitstatus_to_exitcode(status)
            break
        try:
            peak = max(peak, child.memory_info().rss)
        except psutil.NoSuchProcess:
            continue
        if peak > 256 << 20 or time.monotonic() - start > 600 * scale:
            p.kill()
        time.sleep(.002)
    peak = max(peak, int(usage.ru_maxrss) * (1 if sys.platform == "darwin" else 1024))
    assert p.returncode == 0 and peak <= 256 << 20, (p.returncode, peak)
    return peak


def report(peak):
    answers = json.loads(Path("answers.json").read_bytes())
    primary = json.loads(Path("summary.json").read_bytes())["queries"]
    raw = [json.loads(s) for s in Path("choices.jsonl").read_text().splitlines()]
    timings = defaultdict(dict)
    assert sorted(answers) == sorted(primary) == [f"q{i:02}" for i in range(1, 15)]
    for r in raw:
        q = r["query"]
        assert r["sha256"] == answers[q]["sha256"]
        if "batches" not in primary[q]:
            assert not r["trial"] or r["reads"] == 0
        if r["auto"]:
            assert r["plan"] == primary[q]["plan"]
            if "batches" in primary[q]:
                assert r["batches"] == primary[q]["batches"]
        samples = timings[q, "auto" if r["auto"] else r["plan"]]
        assert r["trial"] not in samples
        samples[r["trial"]] = r["ns"] / 1e6

    def time_ms(q, plan):
        values = timings.pop((q, plan))
        assert sorted(values) == list(range(6))
        return median(values[i] for i in range(1, 6))

    result = {}
    total = 0
    for q in sorted(primary):
        chosen = primary[q]["plan"]
        entry = dict(chosen=chosen, auto_ms=time_ms(q, "auto"))
        if chosen:
            plans = ["".join(p) for p in product("HL", repeat=len(chosen))]
            costs = {p: time_ms(q, p) for p in plans}
            best = min(costs, key=costs.get)
            total += len(plans)
            selected = costs.get(chosen, entry["auto_ms"])
            entry.update(best=best, plan_ms=costs, loss_ms=selected-costs[best])
            print(q, chosen, best, round(selected, 4), round(costs[best], 4))
        result[q] = entry
    assert not timings
    summary = dict(peak_bytes=peak, measured=sum(bool(r["trial"]) for r in raw),
                   warmups=sum(not r["trial"] for r in raw), combinations=total, queries=result)
    Path("choices-summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    report(measure())
