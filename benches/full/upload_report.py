"""Compare HTTP streaming with a buffered release using matched RDF readbacks."""
import argparse
import json
from pathlib import Path
from statistics import mean

import membership_report
from lifecycle_report import MIB, SUITES, archive, read, summarize


def compare_windows(source, output, clock):
    """Optional streaming control with arbitrary 64 KiB parser boundaries."""
    if not (source / "plain").is_dir():
        return []
    control = output / "plain"
    control.mkdir(exist_ok=True)
    windows = []
    for run in (1, 2):
        for suite in [*SUITES, "uploads"]:
            file = f"{run}-{suite}-rustfs"
            raw = read(source / "plain" / f"{file}.jsonl")
            final = read(source / f"{file}.jsonl")
            assert raw[-1]["remaining"] == 0 and raw[-1]["cleaned"] > 0
            assert len(raw) == len(final)
            if suite == "uploads":
                assert raw[1] == final[1]
            for row, other in zip(raw[:-1], final[:-1]):
                if "exports" in row:
                    continue
                assert row["id"] == other["id"] and row["answers"] == other["answers"]
                assert row["engine"] == "rustfs" and row["samples"] >= 2
                windows.append(dict(id=row["id"], trial=run, **summarize(row, *clock)))
            archive(control, file, raw)
    archive(control, "idle-2-rustfs", read(source / "plain" / "idle-2-rustfs.jsonl"))
    return windows


def report(source, output, reference):
    membership_report.report(source, output, reference)
    clock = json.loads((source / "timebase.json").read_text())
    summary = json.loads((output / "summary.json").read_text())
    parallel = dict(id=201, kind="write", suite="uploads", requests=8,
                    label="Eight concurrent 50.58 MB inserts")
    expected = {}
    builds = [("before", [3, 4]), ("after", [1, 2])]
    if list(source.glob("*-uploads-oxigraph.jsonl*")):
        builds.append(("oxigraph", [1, 2]))
    for build, runs in builds:
        engine = "oxigraph" if build == "oxigraph" else "rustfs"
        observations = []
        for run in runs:
            file = f"{run}-uploads-{engine}"
            case, check, end = read(source / f"{file}.jsonl")
            assert case["id"] == 201 and case["requests"] == 8
            assert case["engine"] == engine and case["samples"] >= 2
            if engine == "rustfs":
                assert case["io"]["updates"] == 8
                assert not case["io"]["errors"] and not case["io"]["rejected"]
                assert end["cleaned"] > 0 and end["remaining"] == 0
            assert case["answers"][0]["rows"] == 8 and check["input_bytes"] == 404616680
            assert len(check["exports"]) == 8
            for graph in check["exports"]:
                assert graph["rows"] == 80400 and graph["digest"]
                assert graph == expected.setdefault("export", graph)
            assert case["answers"] == expected.setdefault("counts", case["answers"])
            summary["storage"].append(dict(build=build, trial=run, suite="uploads", **end))
            archive(output, file, [case, check, end])
            app = case["resources"]["s3graph" if engine == "rustfs" else "oxigraph"]
            obs = summarize(case, *clock)
            obs.update(app_write=app["written"]/MIB, app_idle=app["idle"]/MIB,
                       app_footprint=app["footprint"]/MIB, app_read=app["read"]/MIB,
                       app_cpu=app["cpu_kticks"]*clock[0]/clock[1]/1000,
                       put_mib=case["io"].get("storage_put_bytes", 0)/MIB,
                       get_mib=case["io"].get("storage_read_bytes", 0)/MIB)
            observations.append(obs)
        parallel[build] = {k: round(mean(x[k] for x in observations), 5)
                           for k in observations[0]}
    summary.update(parallel=parallel, parallel_checks=18*len(builds),
                   windows=compare_windows(source, output, clock))
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    table = (output / "results.md").read_text().replace(
        "Transaction membership results", "HTTP upload results").replace(
        "the original release followed by the new build",
        "the buffered build followed by the streaming build")
    fields = ("app", "rss", "footprint", "ms", "cpu", "app_write", "gets", "puts")
    values = [f"{parallel['before'][k]:,.1f} → {parallel['after'][k]:,.1f}" for k in fields]
    table += f"| 201 | {parallel['label']} | " + " | ".join(values) + " |\n"
    (output / "results.md").write_text(table)
    print("Parallel uploads verified across", 2 * len(builds), "runs")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("work", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--reference", type=Path, default=Path("evidence/compare50"))
    args = cli.parse_args()
    report(args.work, args.output, args.reference)
