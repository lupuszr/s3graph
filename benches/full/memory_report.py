"""Validate a complete memory run and export tables plus deterministic gzipped samples."""
import argparse
from collections import Counter
from functools import cache
from hashlib import sha256
import gzip
import json
from pathlib import Path
from statistics import median

from read_report import load, stats, MIB

MODES = {"base": "Control", "count": "Indexed count", "compact": "Compact keys",
         "decoded": "Decoded LRU", "budget": "Workspace", "all": "All four"}
SUITES = {"agents": "DKG", "lubm1": "LUBM 1", "lubm10": "LUBM 10"}
RUNS = [0, 1, 2]
WAVES = [1, 2, 4, 8, 16]


@cache
def reference(suite):
    first = None
    for name in ("oxigraph", "blazegraph", "rustfs"):
        row = load(Path(__file__).resolve().parents[2] / "evidence/http-full", f"{name}-{suite}")[0]
        expected = {q["query"]: q["answer"] for q in row["queries"]}
        if first is not None:
            assert first == expected
        first = expected
    return first


def export(src, out, name):
    rows = load(src, name)
    data = b"".join((json.dumps(x, separators=(",", ":")) + "\n").encode() for x in rows)
    (out / (name + ".jsonl.gz")).write_bytes(gzip.compress(data, mtime=0))
    return rows


def summarize(rows):
    samples = []
    for row in rows:
        sample = stats(row)
        # read_report scales process counters while retaining the raw names.
        for key in list(sample):
            for old, new in (("cpu_us", "cpu_ms"), ("written", "written_kib"), ("read", "read_kib")):
                if key == old or key.startswith(old + "_"):
                    sample[new + key[len(old):]] = sample.pop(key)
        sample.update(reserved=row["peak_managed"]/MIB)
        if "managed" in row:
            sample["active"] = row["managed"]/MIB
        for k in ("indexed_counts", "decoded_hits", "workspace_spills", "workspace_spill_rows"):
            sample[k] = row["metrics"][k]
        samples.append(sample)
    summary = {k: round(median(x[k] for x in samples), 4) for k in samples[0]}
    summary.update(max_rss=max(s["rss_s3graph"] for s in samples), times=[x["ms"] for x in samples])
    return summary


def report(src, out):
    out.mkdir(exist_ok=True, parents=True)
    inv = export(src, out, "inventory")
    assert Counter(x["suite"] for x in inv) == Counter(SUITES.keys())
    for item in inv:
        assert item["remaining"] == 0 and item["cleaned"] == item["before"]["objects"]
        for key in ("objects", "payload"):
            assert item["before"][key] == item["after"][key]
        assert item["flags"] == inv[0]["flags"] and item["control"] == inv[0]["control"]
    count = 0
    summary = {}
    table = ["# Memory and elapsed time", "",
             "Each first pass starts a fresh s3graph process. Repeat is the median of two subsequent passes in that process. CPU and disk writes sum s3graph and RustFS. The two RSS columns are separate process peaks. Managed is the high-water reservation in this process. One suite contains all serial queries. A wave sends one request per connection.", ""]
    for suite, label in SUITES.items():
        ref = reference(suite)
        rows = export(src, out, suite)
        cases = [("suite", 1)] + [("parallel", n) for n in WAVES]
        if suite == "agents":
            cases += [("scan", 1), ("scan", 8)]
        assert len(rows) == len(cases)*len(MODES)*len(RUNS)
        summary[suite] = {}
        for test, n in cases:
            q = "count" if suite == "agents" else "q08"
            wanted = list(ref) if test == "suite" else [q]*n
            title = {"suite": "serial suite", "parallel": "COUNT(*)" if suite == "agents" else "Q8",
                     "scan": "COUNT(?s)"}[test]
            group = summary[suite][test + str(n)] = {}
            table += [f"## {label} · {title} · {n} client{'s' if n > 1 else ''}", "",
                      "| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |",
                      "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|"]
            for stage in ("first", "repeat"):
                sample = group[stage] = {}
                for mode, name in MODES.items():
                    chosen = [x for x in rows if (x["test"],x["clients"],x["mode"],x["stage"]) == (test,n,mode,stage)]
                    assert [x["run"] for x in chosen] == (RUNS[:1] if stage == "first" else RUNS[1:])
                    for x in chosen:
                        m = x["metrics"]
                        assert x["suite"] == suite and m["queries"] == len(wanted) and not m["errors"]
                        assert [y["query"] for y in x["queries"]] == wanted
                        assert all(y["answer"] == ref[y["query"]] for y in x["queries"])
                        assert m["result_rows"] == sum(ref[k]["rows"] for k in wanted)
                        assert m["indexed_counts"] == (wanted.count("count") if mode in ("all","count") and test != "scan" else 0)
                        assert 0 <= x["managed"] <= x["peak_managed"] <= (128*MIB if mode in ("budget","all") else 0)
                        if mode not in ("all","decoded"):
                            assert m["decoded_hits"] == 0
                        count += m["queries"]
                    r = sample[mode] = summarize(chosen)
                    table.append(f'| {stage} | {name} | {r["rss_s3graph"]:.1f} | {r["rss_rustfs"]:.1f} | {r["ms"]:.1f} | {r["cpu_ms"]:.1f} | {r["gets"]:g} | {r["reserved"]:.1f} | {r["workspace_spill_rows"]:,.0f} | {r["written_kib"]/1024:.2f} |')
            table.append("")
    print(count, "verified HTTP responses")
    for name in ("sweep", "spill"):
        rows = export(src, out, name)
        inv = rows.pop()
        assert inv["cleaned"] == inv["before"]["objects"] and inv["remaining"] == 0
        assert all(inv["before"][k] == inv["after"][k] for k in ("objects", "payload"))
        assert all(not r["metrics"]["indexed_counts"] and not r["metrics"]["errors"] for r in rows)
        field = "mib" if name == "sweep" else "mode"
        keys = [128,192,256,320,384,448,512,0] if name == "sweep" else ["compact","budget","both"]
        title = "Eight concurrent DKG scans by workspace MiB (0 disables reservations)" if name == "sweep" else "250,001 unique matches across two overlapping sections"
        table.extend([f"## {title}", "", "| Setting | Stage | App MiB | RustFS MiB | Wall ms | Keys spilled | App disk write MiB |",
                      "|---|---|---:|---:|---:|---:|---:|"])
        summary[name] = {}
        for key in keys:
            group = summary[name][str(key)] = {}
            selected = [r for r in rows if r[field] == key]
            assert [r["run"] for r in selected] == (RUNS if name == "sweep" else [0, 1])
            for row in selected:
                assert len(row["queries"]) == (8 if name == "sweep" else 1)
                if name == "sweep":
                    assert all(q["answer"] == reference("agents")["count"] for q in row["queries"])
                else:
                    assert bool(row["metrics"]["workspace_spill_rows"]) == (key != "compact")
                    value = '"250001"^^<http://www.w3.org/2001/XMLSchema#integer>'
                    encoded = json.dumps([["n"], [[value]]], separators=(",", ":")).encode()
                    assert row["queries"][0]["answer"]["sha256"] == sha256(encoded).hexdigest()
            for stage, sample in (("first",selected[:1]), ("repeat",selected[1:])):
                r = group[stage] = summarize(sample)
                table.append(f'| {key} | {stage} | {r["rss_s3graph"]:.1f} | {r["rss_rustfs"]:.1f} | {r["ms"]:.1f} | {r["workspace_spill_rows"]:,.0f} | {r["written_kib_s3graph"]/1024:.2f} |')
        table.append("")
        print(name, sum(len(row["queries"]) for row in rows), "verified responses")
    # These are prior three-process HTTP samples. They are never mixed into
    # the within-build comparison or the current validation count.
    archive = Path(__file__).resolve().parents[2] / "evidence/memory-read/previous"
    if archive.exists():
        summary["previous"] = previous = {}
        for suite in SUITES:
            ref = reference(suite)
            previous[suite] = {}
            for name in ("oxigraph", "blazegraph"):
                data = previous[suite][name] = {}
                rows = load(archive, name + "-" + suite)
                assert len(rows) == 12
                for n in (1,8):
                    for stage in ("first","repeat"):
                        selected = [x for x in rows if x["clients"] == n and x["stage"] == stage]
                        assert [x["run"] for x in selected] == [1,2,3]
                        for row in selected:
                            assert row["suite"] == suite and row["mode"] == name
                            wanted = list(ref) if n == 1 else ["count" if suite == "agents" else "q08"] * n
                            assert [q["query"] for q in row["queries"]] == wanted
                            assert all(q["answer"] == ref[q["query"]] for q in row["queries"])
                        measures = [dict(wall=x["us"]/1000, rss=x["resources"][name]["rss"]/MIB,
                                         cpu=x["resources"][name]["cpu_us"]/1000,
                                         write=x["resources"][name]["written"]/1024) for x in selected]
                        data[str(n)+stage] = {k:median(y[k] for y in measures) for k in measures[0]}
    (out / "results.md").write_text("\n".join(table))
    (out / "summary.json").write_text(json.dumps(summary, indent=2)+"\n")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("input", type=Path)
    p.add_argument("out", type=Path)
    args = p.parse_args()
    report(args.input, args.out)
