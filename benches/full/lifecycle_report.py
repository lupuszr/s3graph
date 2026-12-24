"""Validate two independent paired trials and summarize process samples."""
import argparse
import gzip
import json
from pathlib import Path
from statistics import median

SUITES = {"agents":[*range(1,11),102,106], "lubm":[*range(11,26),119],
          "base":[26,27], "single":[28,29], "split":[30,31], "replicas":[32,33],
          "large":[34,35], "updates":list(range(36,51))}
NAMES = ["rustfs","oxigraph"]
MIB = 1 << 20


def read(path):
    if path.exists():
        raw = path.read_bytes()
    else:
        raw = gzip.decompress(path.with_suffix(".jsonl.gz").read_bytes())
    return [json.loads(line) for line in raw.splitlines()]


def archive(out, name, rows):
    raw = "".join(json.dumps(line, separators=(",",":"))+"\n" for line in rows).encode()
    (out/(name+".jsonl.gz")).write_bytes(gzip.compress(raw, mtime=0))


def summarize(row, num, den):
    app = "s3graph" if row["engine"] == "rustfs" else "oxigraph"
    res = row["resources"]
    total = res["combined"]
    return dict(app=res[app]["rss"]/MIB, storage=res.get("rustfs",{}).get("rss",0)/MIB,
                rss=total["rss"]/MIB, idle=total["idle"]/MIB, before=total["before"]/MIB,
                extra=(total["rss"]-total["before"])/MIB,
                footprint=total["footprint"]/MIB, idle_footprint=total["idle_footprint"]/MIB,
                ms=row["us"]/1000, cpu=total["cpu_kticks"]*num/den/1000,
                read=total["read"]/MIB, written=total["written"]/MIB, http=row["response_bytes"]/MIB,
                gets=row["io"].get("s3_gets",0), puts=row["io"].get("s3_puts",0))


def report(src,out,rounds):
    out.mkdir(exist_ok=True,parents=True)
    num,den = json.loads((src/"timebase.json").read_text())
    (out/"timebase.json").write_text(json.dumps([num,den])+"\n")
    answers, samples, metadata, idle = {}, {}, {}, {}
    inventory = []
    total_checks = 0
    for run in range(1,rounds+1):
        for name in NAMES:
            for suite,ids in SUITES.items():
                file = f"{run}-{suite}-{name}"
                rows = read(src/(file+".jsonl"))
                end = rows.pop()
                assert [r["id"] for r in rows] == ids, file
                assert "disk" in end
                if name == "rustfs":
                    assert end["remaining"] == 0 and end["cleaned"] > 0
                inventory.append(dict(run=run,suite=suite,engine=name,**end))
                for r in rows:
                    assert r["engine"] == name
                    i = r["id"]
                    # The pilot driver recorded Mach kiloticks under a microsecond label.
                    for data in r["resources"].values():
                        if "cpu_us" in data:
                            data["cpu_kticks"] = data.pop("cpu_us")
                        assert data["rss"] >= max(data["before"],data["end"])
                    assert r["samples"] >= 2
                    assert r["answers"] and answers.setdefault(i,r["answers"]) == r["answers"], (i,run,name)
                    if i>100:
                        assert r["answers"] == answers[i-100]
                    for result in r["answers"]:
                        assert "digest" in result or "sha256" in result
                    total_checks += len(r["answers"])
                    meta = dict(label=r["label"],suite=suite,kind=r["kind"],requests=r["requests"])
                    assert metadata.setdefault(i,meta) == meta
                    samples.setdefault((i,name),[]).append(summarize(r,num,den))
                archive(out,file,rows+[end])
            file = f"idle-{run}-{name}"
            path = src/(file+".jsonl")
            if path.exists() or path.with_suffix(".jsonl.gz").exists():
                rows = read(path)
                assert [x["seconds"] for x in rows] == [1,5,15,30]
                archive(out,file,rows)
                idle[f"{run}-{name}"] = rows
    results = []
    for i,meta in sorted(metadata.items()):
        row = dict(id=i,**meta)
        for name in NAMES:
            data = samples[i,name]
            assert len(data) == rounds
            row[name] = {k:round(median(v[k] for v in data),4) for k in data[0]}
        results.append(row)
    primary = [r for r in results if r["id"]<=50]
    assert [r["id"] for r in primary] == list(range(1,51))
    print(total_checks, "individual answer checks",len(inventory),"isolated stores")
    for subset in (primary,primary[:10],primary[10:25],primary[25:35],primary[35:]):
        print(subset[0]["id"],subset[-1]["id"],{k:sum(r["rustfs"][k]<r["oxigraph"][k] for r in subset)
                                for k in ["app","rss","idle","footprint","ms","cpu"]})
    for name in NAMES:
        print(name,"peak", max((r[name]["rss"], r["id"]) for r in primary))
    control = []
    if (src/"cache-check.jsonl").exists() or (src/"cache-check.jsonl.gz").exists():
        raw = read(src/"cache-check.jsonl")
        assert len(raw) == 25 and raw[-1]["remaining"] == 0
        archive(out,"cache-check",raw)
        for n in (1,8):
            for phase in ("first","repeat"):
                for mib in (0,8,32):
                    selected = [r for r in raw[:-1] if (r["mib"],r["n"],r["phase"]) == (mib,n,phase)]
                    assert [r["trial"] for r in selected] == [1,2]
                    assert all(not r["io"]["errors"] and r["io"]["queries"] == (14 if n==1 else 8) for r in selected)
                    measures = [summarize(dict(r,engine="rustfs",response_bytes=r["io"]["result_bytes"]),num,den)
                                for r in selected]
                    stats = {k:round(median(x[k] for x in measures),4) for k in measures[0]}
                    control.append(dict(n=n,mib=mib,phase=phase,**stats))
        print("cache checks",sum(r["io"]["queries"] for r in raw[:-1]))
    output = dict(rounds=rounds, checks=total_checks, results=results, idle=idle, inventory=inventory, cache=control)
    (out/"summary.json").write_text(json.dumps(output,indent=2)+"\n")
    table = ["# Paired HTTP results", "",
             "RSS in MiB, elapsed time in ms. Combined values use simultaneous s3graph and RustFS samples. Idle is the sample 250 ms after the response. Rows over 100 are restart controls excluded from totals.", "",
             "| # | Workload | s3graph | RustFS | Combined | Oxigraph | Combined idle | Oxi idle | Combined ms | Oxi ms |",
             "|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for row in results:
        a,b = row["rustfs"],row["oxigraph"]
        table.append(f'| {row["id"]} | {row["label"]} | {a["app"]:.1f} | {a["storage"]:.1f} | {a["rss"]:.1f} | {b["rss"]:.1f} | {a["idle"]:.1f} | {b["idle"]:.1f} | {a["ms"]:.2f} | {b["ms"]:.2f} |')
    if control:
        table.extend(["","## Separate LUBM 10 cache control","","| Requests | Stage | Cache MiB | Application MiB | Combined MiB | Wall ms | GET |",
                      "|---|---|---:|---:|---:|---:|---:|"])
        for row in control:
            label = "14 serial" if row["n"] == 1 else "8 concurrent Q8"
            table.append(f'| {label} | {row["phase"]} | {row["mib"]} | {row["app"]:.1f} | {row["rss"]:.1f} | {row["ms"]:.1f} | {row["gets"]:g} |')
    (out/"results.md").write_text("\n".join(table)+"\n")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("work", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--rounds",type=int,default=2)
    args=p.parse_args()
    report(args.work, args.output, args.rounds)
