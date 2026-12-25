"""Reproduce independent expectations only. No s3graph code or timings here."""
import bz2
import hashlib
import io
import json
import sys
import urllib.request
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

ROOT = Path("target/wdbench")
REV = "6767ee2612ad0cde510c3e2791f4ad7acf7794ab"
SAMPLE = {
    "single_bgps": [27, 63, 88, 192],
    "multiple_bgps": [349, 351, 352, 353, 676],
    "paths": [253, 311, 317, 420, 606, 625, 660],
    "opts": [370, 378],
    "c2rpqs": [158, 166, 204, 240],
}


def sample():
    import rdflib

    rdflib.NORMALIZE_LITERALS = False
    with bz2.open(ROOT / "prefix.bz2") as stream:
        data = b"".join(stream.readline() for _ in range(100_000))
    graph = rdflib.Graph().parse(data=data, format="nt")
    assert len(graph) == 99_690
    answers = {}
    for suite, numbers in SAMPLE.items():
        lines = (ROOT / "Queries" / (suite + ".txt")).read_text().splitlines()
        for number in numbers:
            index, pattern = lines[number - 1].split(",", 1)
            assert int(index) == number
            result = graph.query("SELECT * WHERE { " + pattern + " }")
            names = sorted(map(str, result.vars))
            rows = [[row[k].n3() if row[k] is not None else None for k in names]
                    for row in result]
            # Compare bags, retaining repeated rows and unbound cells.
            def encode(v):
                return json.dumps(v, ensure_ascii=False, separators=(",", ":"))

            lines_out = [encode(names)] + sorted(map(encode, rows))
            digest = hashlib.sha256(("\n".join(lines_out) + "\n").encode()).hexdigest()
            answers[f"{suite}/{number}"] = [len(rows), digest]
    return answers


def full_counts():
    # Use the original three SPARQL systems. Skip timeouts, partial agreements
    # with a conflicting successful run, and single-engine observations.
    counts = {}
    for suite, book in zip(SAMPLE, ["Single_BGP", "Multiple%20BGP", "Paths", "Optional", "C2RPQ"]):
        url = f"https://raw.githubusercontent.com/MillenniumDB/WDBench/{REV}/Results/{book}.xlsx"
        with urllib.request.urlopen(url, timeout=60) as response:
            archive = zipfile.ZipFile(io.BytesIO(response.read()))
        strings = ["".join(s.itertext()) for s in ET.fromstring(archive.read("xl/sharedStrings.xml"))]
        names = ET.fromstring(archive.read("xl/workbook.xml")).find("{*}sheets")
        matches = {}
        for i, sheet in enumerate(names, 1):
            if sheet.get("name") not in {"BLAZE", "BLAZEGRAPH", "JENA", "VIRTUOSO"}:
                continue
            table = ET.fromstring(archive.read(f"xl/worksheets/sheet{i}.xml"))
            for row in table.find("{*}sheetData")[1:]:
                values = {}
                for cell in row:
                    value = cell.findtext("{*}v")
                    if value is not None:
                        values[cell.get("r").rstrip("0123456789")] = strings[int(value)] if cell.get("t") == "s" else value
                if values.get("C") == "OK":
                    number = int(float(values["A"]))
                    matches.setdefault(number, []).append(int(float(values["B"])))
        for number, observations in matches.items():
            if len(observations) >= 2 and len(set(observations)) == 1:
                counts[f"{suite}/{number}"] = observations[0]
    return counts


if __name__ == "__main__":
    mode = sys.argv[1]
    answers = {"sample": sample, "full-counts": full_counts}[mode]()
    if mode == "sample":
        records = [f'  "{k}": {json.dumps(v)}' for k, v in sorted(answers.items())]
        print("{\n" + ",\n".join(records) + "\n}")
    else:
        print(json.dumps(answers, sort_keys=True))
