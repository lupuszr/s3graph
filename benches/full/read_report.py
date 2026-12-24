"""Audit the HTTP read matrix and create portable raw evidence, tables and a chart."""
import argparse
from collections import Counter
import gzip
from itertools import product
import json
from pathlib import Path
from statistics import median

SUITES = {"agents": "DKG agents", "lubm1": "LUBM 1", "lubm10": "LUBM 10", "fanout": "32 objects"}
MODES = {"base": "Baseline", "cache": "16 MiB cache", "flight": "Singleflight",
         "pool": "Shared pool", "lean": "Reduced diagnostics", "all": "All four"}
MIB = 2**20


def load(src, name):
    file = src / (name + ".jsonl")
    raw = file.read_bytes() if file.exists() else gzip.decompress(file.with_suffix(".jsonl.gz").read_bytes())
    return [json.loads(x) for x in raw.splitlines()]


def stats(row):
    res, m = row["resources"], row["metrics"]
    out = dict(ms=row["us"]/1000, gets=m["s3_gets"], rdf=m["rdf_reads"],
               metadata=m["s3_gets"]-m["rdf_reads"], hits=m["rdf_cache_hits"], joined=m["rdf_coalesced"],
               transfer=m["storage_read_bytes"]/1024, raw=m["rdf_read_bytes"]/1024,
               cache=row["cache"]/MIB, puts=m["s3_puts"], deletes=m["s3_deletes"],
               http=m["result_bytes"]/MIB, stored=m["storage_put_bytes"],
               qps=len(row["queries"])*1e6/row["us"])
    for k, scale in (("rss", MIB), ("cpu_us", 1000), ("read", 1024), ("written", 1024)):
        out[k] = sum(p[k] for p in res.values())/scale
        for name, process in res.items():
            out[k+"_"+name] = process[k]/scale
    return out


def aggregate(rows):
    runs = [stats(row) for row in rows]
    out = {k: round(median(r[k] for r in runs), 4) for k in runs[0]}
    out["range"] = [r["ms"] for r in runs]
    out["pool"] = any(r["pool_ready"] for r in rows)
    return out


def audit(src):
    inventories = load(src, "inventory")
    assert Counter(x["suite"] for x in inventories) == Counter(SUITES.keys())
    for item in inventories:
        assert item["remaining"] == 0 and item["cleaned"] == item["before"]["objects"]
        for key in ("objects", "payload"):
            assert item["before"][key] == item["after"][key]
    answers = {}
    count = 0
    chart = {}
    for suite in SUITES:
        rows = load(src, suite)
        keys = [(r["mode"], r["run"], r["clients"], r["stage"]) for r in rows]
        assert sorted(keys) == sorted(product(MODES, (1, 2, 3), (1, 8), ("first", "repeat")))
        for r in rows:
            m = r["metrics"]
            assert r["suite"] == suite and 0 <= r["cache"] <= 16*MIB
            assert m["queries"] == len(r["queries"]) and m["errors"] == 0
            assert m["queries"] == (8 if r["clients"] == 8 else {"agents": 4, "fanout": 1}.get(suite, 14))
            assert m["s3_gets"] >= m["rdf_reads"] + m["queries"]
            assert m["s3_puts"] == m["s3_deletes"] == m["queries"]
            if r["mode"] not in ("cache", "all"):
                assert r["cache"] == m["rdf_cache_hits"] == 0
            if r["mode"] not in ("flight", "all"):
                assert m["rdf_coalesced"] == 0
            if r["mode"] in ("pool", "all") and suite == "fanout":
                assert r["pool_ready"]
            for q in r["queries"]:
                key = (suite, q["query"])
                assert answers.setdefault(key, q["answer"]) == q["answer"]
                count += 1
        chart[suite] = {}
        for clients, stage in product((1, 8), ("first", "repeat")):
            group = chart[suite][str(clients)+stage] = {}
            for mode in MODES:
                group[mode] = aggregate([r for r in rows if (r["mode"], r["clients"], r["stage"]) ==
                                         (mode, clients, stage)])
    return chart, count, inventories


def tables(chart, count, inventories):
    lines = ["# HTTP read results", "", f"All {count:,} HTTP responses matched the expected RDF bindings.",
             "Values are medians of three runs per condition. Negative time deltas mean faster reads.",
             "See [method and interpretation](README.md) for measurement boundaries.", "",
             "## Stored data", "",
             "| Fixture | Objects | S3 payload, MiB | RustFS disk, MiB before / after | Remaining after cleanup |",
             "|---|---:|---:|---:|---:|"]
    for x in inventories:
        a, b = x["before"], x["after"]
        lines.append(f'| {SUITES[x["suite"]]} | {a["objects"]} | {a["payload"]/MIB:.3f} | '
                     f'{a["store"]["allocated"]/MIB:.3f} / {b["store"]["allocated"]/MIB:.3f} | {x["remaining"]} |')
    for suite, name in SUITES.items():
        lines.extend(["", f"## {name}", ""])
        for phase, group in chart[suite].items():
            clients = "Serial" if phase[0]=="1" else "Eight simultaneous clients"
            label = phase[1:]
            lines.extend([f"### {clients}, {label}", "",
                          "| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |",
                          "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"])
            for mode, title in MODES.items():
                v = group[mode]
                change = 100*(v["ms"]/group["base"]["ms"]-1)
                lines.append(f'| {title} | {v["ms"]:.1f} | {change:+.1f}% | {v["gets"]} | {v["rdf"]} | '
                             f'{v["joined"]} | {v["hits"]} | {v["transfer"]:.1f} | {v["cpu_us"]:.1f} | '
                             f'{v["rss"]:.1f} | {v["read"]:.0f} / {v["written"]:.0f} |')
            lines.extend(["", "| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |",
                          "|---|---:|---:|---:|---:|---:|---:|"])
            for mode, title in MODES.items():
                v = group[mode]
                lines.append(f'| {title} | {min(v["range"]):.1f}–{max(v["range"]):.1f} | '
                             f'{v["cpu_us_s3graph"]:.1f} | {v["cpu_us_rustfs"]:.1f} | '
                             f'{v["rss_s3graph"]:.1f} | {v["rss_rustfs"]:.1f} | {v["cache"]:.3f} |')
            lines.append("")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("html", type=Path)
    args = parser.parse_args()
    chart, count, inventories = audit(args.source)
    args.output.mkdir(exist_ok=True, parents=True)
    for f in [*SUITES, "inventory"]:
        raw = args.source / (f+".jsonl")
        if raw.exists():
            (args.output/(f+".jsonl.gz")).write_bytes(gzip.compress(raw.read_bytes(), mtime=0))
    (args.output/"results.md").write_text(tables(chart, count, inventories))
    (args.output/"summary.json").write_text(json.dumps(chart, indent=2)+"\n")
    template = Path(__file__).with_name("read_chart.html.in").read_text()
    args.html.write_text(template.replace("__DATA__", json.dumps(chart)).replace("__COUNT__", f"{count:,}".replace(",", ".")))
    print(count, "verified replies")


if __name__ == "__main__":
    main()
