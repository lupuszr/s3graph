"""Compute per-trial totals first, then medians. Print a reproducible JSON summary."""
import gzip
import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path


def runs(file):
    with gzip.open(root / file, "rt") as stream:
        return list(map(json.loads, stream))


def cost(samples):
    return {
        "ms": sum(s["us"] for s in samples) / 1000,
        "skipped_rows": sum(s.get("skipped", 0) for s in samples),
        **{k: sum(s["io"][k] for s in samples)
           for k in ("reads", "data_reads", "read_bytes", "data_read_bytes", "writes",
                     "written_bytes", "data_written_bytes")},
    }


def medians(items):
    return {k: statistics.median(i[k] for i in items) for k in items[0]}


root = Path(sys.argv[1])
trials = defaultdict(list)
pairs = []
views = set()
probe_views = set()
sequences = set()
for trial in runs("runs.jsonl.gz"):
    phase = trial["phase"]
    method = trial["method"]
    if phase == "setup":
        trials["setup/index"].append(cost(trial["samples"]))
        continue
    after = trial["after"]
    if phase == "cases":
        probe_views.add((after["rows"], after["digest"]))
        for case in trial["samples"]:
            trials[f'{case["op"]}/{method}'].append(cost([case]))
        continue
    views.add((after["rows"], after["digest"]))
    item = cost(trial["samples"])
    item.update(rss_mib=trial["rss"] / (1 << 20), process_cpu_ms=trial["cpu_us"] / 1000,
                retained_bytes=after["stored"], active_bytes=after["active"],
                segments=after["segments"], physical=after["physical"],
                select_ms=after["read_us"] / 1000, select_rdf_reads=after["io"]["data_reads"],
                select_rdf_bytes=after["io"]["data_read_bytes"])
    if phase == "history":
        sequences.add(tuple(s["op"] for s in trial["samples"]))
    if phase == "compact":
        item["collected_bytes"] = trial["retained_one"]["stored"]
        item["previous_bytes"] = trial["before"]["stored"]
    trials[f"{phase}/{method}"].append(item)

for trial in runs("paired.jsonl.gz"):
    record = {}
    for view in trial["after"]:
        views.add((view["rows"], view["digest"]))
    methods = trial.get("order", ("segment", "exact"))
    steps = {m: [s for s in trial["samples"] if s["method"] == m] for m in methods}
    if len({tuple(s["op"] for s in group) for group in steps.values()}) != 1:
        raise ValueError("unpaired operations")
    for method, samples in steps.items():
        sequences.add(tuple(s["op"] for s in samples))
        for kind in ("INSERT", "DELETE", "all"):
            selected = [s for s in samples if kind == "all" or s["op"].endswith(kind)]
            trials[f"paired-{kind}/{method}"].append(cost(selected))
        record[method] = cost(samples)["ms"]
    pairs.append(record)
if (root / "rustfs.jsonl.gz").is_file():
    for trial in runs("rustfs.jsonl.gz"):
        if trial["remaining"] or not trial["cleaned"]:
            raise ValueError("RustFS trial cleanup failed")
        view = trial["after"]
        views.add((view["rows"], view["digest"]))
        method, samples = trial["method"], trial["samples"]
        sequences.add(tuple(s["op"] for s in samples))
        for kind in ("INSERT", "DELETE", "all"):
            selected = [s for s in samples if kind == "all" or s["op"].endswith(kind)]
            item = cost(selected)
            for counter in ("gets", "puts", "deletes", "put_bytes", "conflicts", "metadata_hits"):
                item[counter] = sum(s["io"][counter] for s in selected)
            if kind == "all":
                item.update(rss_mib=trial["rss"] / (1 << 20),
                            process_cpu_ms=trial["cpu_us"] / 1000,
                            retained_bytes=view["stored"], active_bytes=view["active"],
                            select_ms=view["read_us"] / 1000)
            trials[f"rustfs-{kind}/{method}"].append(item)

if len(sequences) != 1 or len(probe_views) != 1:
    raise ValueError("inconsistent operation order or probe answers")
if len(views) != 1:
    raise ValueError("inconsistent RDF views")
rows, digest = views.pop()
print(json.dumps(dict(rows=rows, digest=digest, paired_ms=pairs,
                      median={key: medians(vals) for key, vals in sorted(trials.items())}),
                 indent=2))
