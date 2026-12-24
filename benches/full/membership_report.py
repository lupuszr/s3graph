"""Check the same HTTP operations across two builds and archived Oxigraph."""
import argparse
import json
from pathlib import Path
from statistics import mean

from lifecycle_report import MIB, SUITES, archive, read, summarize


def report(source, output, reference):
    output.mkdir(parents=True, exist_ok=True)
    clock = json.loads((source / "timebase.json").read_text())
    assert clock == json.loads((reference / "timebase.json").read_text())
    (output / "timebase.json").write_text(json.dumps(clock) + "\n")
    rows, answers, storage = {}, {}, []
    checked = 0
    for name, path, rounds, engine in [
        ("before", source, [3, 4], "rustfs"),
        ("after", source, [1, 2], "rustfs"),
        ("oxigraph", reference, [1, 2], "oxigraph"),
    ]:
        for run in rounds:
            for suite, ids in SUITES.items():
                file = f"{run}-{suite}-{engine}"
                batch = read(path / f"{file}.jsonl")
                end = batch[-1]
                assert [r["id"] for r in batch[:-1]] == ids, file
                if engine == "rustfs":
                    assert end["cleaned"] > 0 and end["remaining"] == 0
                    archive(output, file, batch)
                storage.append(dict(build=name, trial=run, suite=suite, **end))
                for r in batch[:-1]:
                    i = r["id"]
                    assert r["engine"] == engine and r["samples"] >= 2
                    assert r["answers"] and answers.setdefault(i, r["answers"]) == r["answers"], (file, i)
                    if i > 100:
                        assert answers[i] == answers[i-100]
                    checked += len(r["answers"])
                    meta = {k: r[k] for k in ("label", "kind", "requests")}
                    row = rows.setdefault(i, dict(id=i, suite=suite, **meta))
                    assert all(row[k] == meta[k] for k in meta)
                    m = summarize(r, *clock)
                    app = r["resources"]["s3graph" if engine == "rustfs" else "oxigraph"]
                    m.update(app_write=app["written"]/MIB, app_idle=app["idle"]/MIB,
                             app_footprint=app["footprint"]/MIB, app_read=app["read"]/MIB,
                             app_cpu=app["cpu_kticks"]*clock[0]/clock[1]/1000,
                             put_mib=r["io"].get("storage_put_bytes", 0)/MIB,
                             get_mib=r["io"].get("storage_read_bytes", 0)/MIB)
                    row.setdefault(name, []).append(m)
            if engine == "rustfs" and run % 2 == 0:
                file = f"idle-{run}-{engine}"
                idle = read(path / f"{file}.jsonl")
                assert [r["seconds"] for r in idle] == [1, 5, 15, 30]
                archive(output, file, idle)

    results = [rows[i] for i in sorted(rows)]
    for r in results:
        for name in ("before", "after", "oxigraph"):
            values = r[name]
            assert len(values) == 2
            r[name] = {k: round(mean(t[k] for t in values), 5) for k in values[0]}
    assert [r["id"] for r in results] == [*range(1, 51), 102, 106, 119]
    print(checked, "answer checks across all builds")
    for group in ("all", "write", "read", "mixed"):
        tests = [r for r in results[:50] if group in ("all", r["kind"])]
        for vs in ("before", "oxigraph"):
            print(group, len(tests), vs, {k: sum(r["after"][k] < r[vs][k] for r in tests)
                  for k in ("app", "rss", "footprint", "ms", "cpu")})
    controls = []
    if list(source.glob("5-replay-rustfs.jsonl*")):
        for run, build in enumerate(("after","before","before","after","after","before"), 5):
            file = f"{run}-replay-rustfs"
            case, export, end = read(source / (file + ".jsonl"))
            assert case["id"] == 1 and case["answers"] == answers[1]
            assert export["id"] == 6 and export["answers"] == answers[6]
            assert end["remaining"] == 0 and end["cleaned"] > 0
            archive(output, file, [case, export, end])
            controls.append(dict(build=build, trial=run, **summarize(case, *clock)))
    extra = []
    if list(source.glob("11-updates-rustfs.jsonl*")):
        for run, build in enumerate(("before", "after", "after", "before"), 11):
            for suite in ("updates", "single"):
                file = f"{run}-{suite}-rustfs"
                batch = read(source / (file + ".jsonl"))
                assert batch[-1]["remaining"] == 0 and batch[-1]["cleaned"] > 0
                assert [r["id"] for r in batch[:-1]] == SUITES[suite]
                for case in batch[:-1]:
                    assert case["answers"] == answers[case["id"]]
                    extra.append(dict(id=case["id"], build=build, trial=run, **summarize(case, *clock)))
                archive(output, file, batch)
    summary = dict(results=results, storage=storage, answer_checks=checked, replay=controls, extra=extra)
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    lines = ["# Transaction membership results", "",
             "Each cell shows the original release followed by the new build. "
             "Memory is sampled in MiB. Total RSS and CPU include RustFS. "
             "The disk column is the s3graph process write counter. "
             "Cases 102, 106 and 119 reopen the application.", "",
             "| ID | Operation | App RSS | Total RSS | Total footprint | HTTP ms | CPU ms | App disk MiB | GET | PUT |",
             "|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for r in results:
        def pair(key):
            return f"{r['before'][key]:,.1f} → {r['after'][key]:,.1f}"
        fields = ("app", "rss", "footprint", "ms", "cpu", "app_write", "gets", "puts")
        lines.append(f"| {r['id']} | {r['label']} | " + " | ".join(map(pair, fields)) + " |")
    (output / "results.md").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("work", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--reference", type=Path, default=Path("evidence/compare50"))
    args = cli.parse_args()
    report(args.work, args.output, args.reference)
