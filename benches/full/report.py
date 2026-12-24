"""Audit the result matrix, pack anonymous timings, and build an interactive report."""
import argparse
import gzip
import json
from pathlib import Path
from statistics import median
from run import ENGINES, oc


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def read(path):
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt") as data:
        return [json.loads(line) for line in data]


def rss(row):
    memory = row["resources"]
    # Separate peak samples. Their sum gives an upper bound on concurrent sampled RSS.
    return sum(p["rss"] for p in memory.values()) / 2**20


def costs(rows):
    procs = list(rows[0]["resources"])
    return dict(rss=median(map(rss, rows)),
                cpu=median(sum(v["cpu_us"] for v in r["resources"].values())/1e6 for r in rows),
                processes={k: median(r["resources"][k]["rss"] for r in rows)/2**20 for k in procs},
                process_cpu={k: median(r["resources"][k]["cpu_us"] for r in rows)/1e6 for k in procs})


def io_mib(samples):
    return {k: median(sum(v[k] for v in r["resources"].values()) for r in samples)/2**20
            for k in ("read", "written")}


def storage(rows):
    queries = {"agents", "lubm1", "lubm10"}
    tests = queries | {"agents8", "counter", "base", "single", "split", "replicas", "large"}
    out = {key: {} for key in sorted(tests)}
    require(len(rows) == len(tests)*len(ENGINES), "incomplete disk evidence")
    for r in rows:
        name, key = r["backend"], r["suite"]
        require(name in ENGINES and name not in out[key] and r["matched"], "bad disk trial")
        require(r["clients"] == (8 if key in {"agents8", "counter"} else 1), "client count")
        d = r["disk"]
        require(d["allocated"] > 0 and d["logical"] > 0, "missing disk sample")
        if name == "rustfs":
            require(r["remaining"] == 0 and d["objects"] > 0, "RustFS inventory")
        item = dict(db=d["allocated"]/2**20, host=d.get("store", d)["allocated"]/2**20,
                    logical=d["logical"]/2**20, write=io_mib([r["write"]]))
        if name == "rustfs":
            item["objects"] = d["objects"]
            item["payload"] = d["payload"]/2**20
        if key in queries:
            require(len(r["validation"]) == 4, "incomplete disk read passes")
            item.update(first=io_mib(r["validation"][:1]), warm=io_mib(r["validation"][1:]))
        out[key][name] = item
    return out


def writes(data, counter):
    answer = {}
    for n in (1, 2, 4, 8):
        rows = [r for r in data if r["clients"] == n]
        require(sorted(r["run"] for r in rows) == [1, 2, 3], f"missing trials for {n}")
        for row in rows:
            require(sorted(r["seq"] for r in row["requests"]) == list(range(1, 137)), "requests")
            require(abs(row["tx_s"]*row["us"]-136e6) < 1, "throughput")
            if counter:
                require(row["after"] == 136, "lost update")
            else:
                require(row["after"]["digest"] == oc.ANSWER and row["after"]["rows"] == 203882,
                        "graph digest")
            if row["backend"] == "rustfs":
                require(row["remaining"] == 0, "leftover objects")
                lo = 2 if counter else 1
                require(sorted(r["version"] for r in row["requests"]) == list(range(lo, lo+136)), "versions")
        item = dict(tx_s=median(row["tx_s"] for row in rows),
                    seconds=median(row["us"] for row in rows)/1e6)
        for p in (50, 95, 99):
            item[f"p{p}_ms"] = median(row[f"p{p}_us"] for row in rows)/1000
        item.update(**costs(rows), low=min(r["tx_s"] for r in rows),
                    high=max(r["tx_s"] for r in rows))
        if rows[0]["backend"] == "rustfs":
            item["io"] = {key: median(r["metrics"][key] for r in rows)
                          for key in ("s3_gets", "s3_puts", "s3_deletes", "head_puts")}
        answer[str(n)] = item
    return answer


def reads(data, expected):
    require([r["run"] for r in data] == [0, 1, 2, 3], "incomplete read passes")
    keys = [q["query"] for q in data[0]["queries"]]
    require(len(keys) == len(set(keys)), "repeated query")
    if data[0]["suite"].startswith("lubm"):
        require(sorted(keys) == sorted(expected), "oracle query set")
    else:
        require(keys == ["full", "count", "by_predicate", "type"], "agents query set")
    for row in data:
        if row["backend"] == "rustfs":
            require(row["remaining"] == 0, "leftover objects")
        require([q["query"] for q in row["queries"]] == keys, "order")
        for q in row["queries"]:
            a = expected.setdefault(q["query"], q["answer"])
            require(all(a.get(k) == v for k, v in q["answer"].items()), "RDF mismatch " + q["query"])
    result = {}
    for phase, subset in (("first", data[:1]), ("warm", data[1:])):
        group = {}
        for i, key in enumerate(keys):
            values = [row["queries"][i] for row in subset]
            group[key] = dict(ms=median(q["us"] for q in values)/1000,
                              rows=values[0]["answer"]["rows"], bytes=median(q["bytes"] for q in values),
                              gets=median(q["metrics"].get("s3_gets", 0) for q in values))
        group["total"] = dict(ms=median(sum(q["us"] for q in row["queries"]) for row in subset)/1000,
                              **costs(subset),
                              gets=median(sum(q["metrics"].get("s3_gets", 0) for q in row["queries"])
                                          for row in subset))
        result[phase] = group
    result["load"] = data[0]["load"]
    return result


def scale(data):
    pins = json.loads((Path(__file__).resolve().parents[2] / "evidence/streaming-read.json").read_bytes())["pins"]
    result = {}
    for case in ("base", "single", "split", "replicas", "large"):
        rows = [r for r in data if r["case"] == case]
        require(sorted(r["run"] for r in rows) == [1, 2, 3], "incomplete batch series")
        for r in rows:
            require(r["request"] == pins[case]["request"], "wrong batch")
            if r["backend"] == "rustfs":
                require(r["remaining"] == 0, "leftover objects")
            require(len(r["queries"]) == 6, "incomplete read")
            for q in r["queries"]:
                require(q["sha256"] == pins[case][q["query"]], "batch answer mismatch")
        item = dict(ms=median(r["us"] for r in rows)/1000, **costs(rows),
                    bytes=pins[case]["size"], rows=pins[case]["rows"], graphs=pins[case]["graphs"])
        for q in ("full", "name", "group"):
            for repeat in (0, 1):
                values = [v["us"] for r in rows for v in r["queries"]
                          if v["repeat"] == repeat and v["query"] == q]
                require(len(values) == 3, "missing query samples")
                item[q + str(repeat)] = median(values)/1000
        result[case] = item
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("source", type=Path)
    p.add_argument("evidence", type=Path)
    p.add_argument("html", type=Path)
    p.add_argument("--reopen", type=Path, help="Directory with RustFS and Blazegraph reopen controls")
    p.add_argument("--ranges", type=Path, help="JSONL from range_trace.py --analyze")
    p.add_argument("--rocks", type=Path, help="JSONL from rocks_check.py")
    p.add_argument("--disk", type=Path, help="JSONL from resource_run.py")
    p.add_argument("--lubm", type=Path, default=Path("work/lubm"))
    args = p.parse_args()
    args.evidence.mkdir(parents=True, exist_ok=True)
    result = {}

    def evidence(file):
        raw = args.source / (file + ".jsonl")
        gz = args.evidence / (file + ".jsonl.gz")
        data = read(raw if raw.exists() else args.source / gz.name)
        if raw.exists():
            gz.write_bytes(gzip.compress(raw.read_bytes(), mtime=0))
        return data

    direct = evidence("oxigraph-counter")
    result["counter_control"] = {}
    for n in [1, 2, 4, 8]:
        seq = [r for r in direct if r["clients"] == n]
        require(sorted(r["run"] for r in seq) == [1, 2, 3], "control record count")
        for r in seq:
            require([q["seq"] for q in r["requests"]] == list(range(1, 137)), "counter inputs")
        result["counter_control"][str(n)] = [r["after"] for r in seq]
    trace, = evidence("counter-io")
    require(trace["after"] == 136 and len(trace["requests"]) == 136 and not trace["remaining"], "trace")
    result["get_trace"] = [v["s3_gets"] for v in trace["requests"]]
    for test in ["writes", "counter", "agents", "lubm1", "lubm10", "scale"]:
        result[test] = {}
        expected = {"full": dict(rows=203882, digest=oc.ANSWER)}
        if test.startswith("lubm"):
            path = args.lubm if test == "lubm1" else args.lubm / "ten"
            expected = json.loads((path / "answers.json").read_text())
        for name in ENGINES:
            variant = "oxigraph-serial" if name == "oxigraph" and test == "counter" else name
            data = evidence(variant + ("" if test == "writes" else "-" + test))
            require(all(row["backend"] == variant for row in data), "wrong engine")
            if test == "scale":
                item = scale(data)
            elif test in ["writes", "counter"]:
                item = writes(data, test == "counter")
            else:
                require(all(row["suite"] == test for row in data), "wrong suite")
                require(len(data[0]["queries"]) == (4 if test == "agents" else 14), "query count")
                item = reads(data, expected)
            result[test][name] = item
    if args.disk:
        result["disk"] = storage(read(args.disk))
        if args.disk.suffix != ".gz":
            (args.evidence / "disk.jsonl.gz").write_bytes(gzip.compress(args.disk.read_bytes(), mtime=0))
    elif (args.source / "disk.jsonl.gz").exists() or (args.source / "disk.jsonl").exists():
        result["disk"] = storage(evidence("disk"))
    if args.rocks or (args.source / "rocks-check.jsonl.gz").exists() or (args.source / "rocks-check.jsonl").exists():
        controls = read(args.rocks) if args.rocks else evidence("rocks-check")
        stages = {"agents", "agents8", "lubm1", "lubm10"}
        require(len(controls) == 4 and {r["suite"] for r in controls} == stages, "RocksDB control")
        for row in controls:
            for phase in ("closed", "reopened", "optimized"):
                f = row[phase]
                require(f["allocated"] == f["wal"] + f["sst"] + f["other"], "RocksDB files")
        result["rocks"] = {r["suite"]: r for r in controls}
        if args.rocks and args.rocks.suffix != ".gz":
            (args.evidence / "rocks-check.jsonl.gz").write_bytes(gzip.compress(args.rocks.read_bytes(), mtime=0))
    if args.ranges or (args.source / "ranges.jsonl.gz").exists() or (args.source / "ranges.jsonl").exists():
        from range_trace import simulate
        traces = read(args.ranges) if args.ranges else evidence("ranges")
        require([r["suite"] for r in traces] == ["agents", "lubm1", "lubm10"], "missing trace")
        result["ranges"] = {}
        for trace in traces:
            key = trace["suite"]
            require(not trace["remaining"], "trace not cleaned")
            events = trace["events"]
            require([row["query"] for row in events] ==
                    [q for q in result[key]["rustfs"]["warm"] if q != "total"] * 2, "query order")
            result["ranges"][key] = {
                str(mib): simulate(events, mib) for mib in (0, 1, 2, 4, 8, 16, 32, 64)
            }
        if args.ranges and args.ranges.suffix != ".gz":
            (args.evidence / "ranges.jsonl.gz").write_bytes(gzip.compress(args.ranges.read_bytes(), mtime=0))
    if args.reopen or (args.source / "rustfs-check.jsonl.gz").exists():
        data = {"oxigraph": result["rocks"]}
        for engine in ("rustfs", "blazegraph"):
            base = engine + "-check"
            if args.reopen:
                raw = args.reopen / (base + ".jsonl")
                records = read(raw)
                (args.evidence / (base + ".jsonl.gz")).write_bytes(gzip.compress(raw.read_bytes(), mtime=0))
            else:
                records = evidence(base)
            require(len(records) == 4, "missing database sizes")
            data[engine] = {row["suite"]: row for row in records}
        for key in ("agents", "agents8", "lubm1", "lubm10"):
            for engine in ENGINES:
                control = data[engine][key]
                require(engine != "rustfs" or control["remaining"] == 0, "unclean storage control")
                d = control["reopened"]
                require(d["allocated"] > 0 and d["logical"] > 0, "empty reopened store")
                item = result["disk"][key][engine]
                item.update(after_db=d["allocated"]/2**20, after_host=d.get("store", d)["allocated"]/2**20)
    summary = json.dumps(result, indent=2) + "\n"
    (args.evidence / "summary.json").write_text(summary)
    template = Path(__file__).with_name("chart.html.in").read_text()
    args.html.write_text(template.replace("__RESULTS__", json.dumps(result, separators=(",", ":"))))


if __name__ == "__main__":
    main()
