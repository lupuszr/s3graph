"""Run the English household path experiment against a DBpedia snapshot."""

import argparse
import itertools
import json
import re
import subprocess
import tempfile
import time
from pathlib import Path

from dbpedia_people import DBO, FAMILY, LABEL
from household_search import choose, complete, resolve_path

GRAPH = "<urn:dbpedia:facts>"


def numbered(gguf, question, paths):
    """Ask for the index of a complete path. The model sees no RDF values."""
    options = []
    for i, path in enumerate(paths, 1):
        steps = [re.sub(r"(?<=[a-z])(?=[A-Z])", " ", p).lower() for p in path]
        options.append(f"{i}. person -> " + " -> ".join(steps))
    prompt = (
        "<|im_start|>user\nWhich relation chain answers the exact question? "
        "Start at the named person. Each arrow follows one relation. "
        "Match the meaning of the question to the entire chain and especially its final relation. "
        "Choose by meaning, regardless of length. Return only the number of the best "
        "option or 0 if no option fits.\n"
        + question
        + "\n"
        + "\n".join(options)
        + "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
    )
    return complete(gguf, prompt)


def run(snapshot, binary, gguf, question, directory, use_numbers=False):
    report = {
        "question": question,
        "graph": GRAPH,
        "steps": [],
        "answers": [],
        "triples": [],
    }
    metrics = report["steps"]

    def select(stage, projection, body):
        query = f"SELECT DISTINCT {projection} WHERE {{ GRAPH {GRAPH} {{ {body} }} }}"
        path = directory / f"{stage}.rq"
        path.write_text(query + "\n")
        start = time.monotonic()
        call = subprocess.run(
            [binary, "query", snapshot, path],
            capture_output=True,
            text=True,
            check=False,
        )
        elapsed = 1000 * (time.monotonic() - start)
        if call.returncode:
            raise RuntimeError(f"{stage} failed: {call.stderr[:400]}")
        data = json.loads(call.stdout)["Select"]["rows"]
        io = json.loads(call.stderr)
        metrics.append(
            {
                "stage": stage,
                "query": query,
                "rows": len(data),
                "elapsed_ms": round(elapsed, 3),
                "io": {
                    k: io[k]
                    for k in (
                        "reads",
                        "bytes",
                        "decoded",
                        "calls",
                        "yielded",
                        "segment_checks",
                    )
                },
            }
        )
        return data

    # This benchmark assumes two capitalized name tokens after an interrogative.
    # Try both name orders and require one match across the entire named graph.
    names = [t for t in re.findall(r"\w+", question)[1:] if t[0].isupper()]
    if len(names) != 2:
        raise ValueError("expected a two-part name")
    links = []
    for i, (family, given) in enumerate(itertools.permutations(names)):
        label = json.dumps(given, ensure_ascii=False) + "@en"
        surname = json.dumps(family, ensure_ascii=False)
        rows = select(
            f"identity-{i}",
            "?s ?parent",
            f"?parent <{FAMILY}> {surname} . ?s <{DBO}parent> ?parent . ?s <{LABEL}> {label} .",
        )
        for person, parent in rows:
            links.append(
                [
                    [person, f"<{LABEL}>", label],
                    [person, f"<{DBO}parent>", parent],
                    [parent, f"<{FAMILY}>", surname],
                ]
            )
    report["identity"] = links
    people = {chain[0][0] for chain in links}
    if len(people) != 1:
        report["status"] = "ambiguous" if people else "no-match"
        return report
    person = next(iter(people))
    report["topic"] = person
    report["basis"] = "parent_hint"
    if gguf is None:
        return dict(report, status="linked")
    offered = select(
        "paths", "?p ?q", f"{person} ?p ?mid . OPTIONAL {{ ?mid ?q ?end }}"
    )
    paths = {(p,) for p, _ in offered}
    paths.update((p, q) for p, q in offered if q)
    local = {}
    for path in sorted(paths):
        key = tuple(re.split("[/#:]", part[:-1])[-1] for part in path)
        if key in local:
            raise ValueError("ambiguous short predicate names")
        local[key] = path
    report["paths"] = list(local)
    start = time.monotonic()
    planner = numbered if use_numbers else choose
    output = planner(gguf, question, list(local))
    report["planner_ms"] = round((time.monotonic() - start) * 1000, 3)
    report["model_output"] = output
    report["planner"] = planner.__name__
    try:
        choice = json.loads(output)
    except json.JSONDecodeError:
        choice = None
    if use_numbers:
        if type(choice) is not int or not 0 <= choice <= len(local):
            return dict(report, status="invalid")
        choice = list(list(local)[choice - 1]) if choice else []
    if not isinstance(choice, list) or not all(isinstance(x, str) for x in choice):
        return dict(report, status="invalid")
    key = resolve_path(local, choice, True)
    if not key:
        return dict(report, status="invalid" if choice else "abstained")
    report["path"] = key
    report["completed_suffix"] = key != tuple(choice)
    predicates = local[key]
    variables = [f"?x{i}" for i in range(len(predicates))]
    nodes = [person, *variables]
    body = " ".join(
        f"{nodes[i]} {p} {nodes[i + 1]} ." for i, p in enumerate(predicates)
    )
    rows = select("fetch", " ".join(variables), body)
    for row in rows:
        for i, p in enumerate(predicates):
            edge = [person if i == 0 else row[i - 1], p, row[i]]
            if edge not in report["triples"]:
                report["triples"].append(edge)
    report["answers"] = sorted({row[-1] for row in rows})
    report["status"] = "candidate" if rows else "empty"
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("snapshot", type=Path)
    parser.add_argument(
        "gguf", type=Path, nargs="?", help="omit to resolve identity only"
    )
    parser.add_argument("question")
    parser.add_argument("--numbered", action="store_true")
    parser.add_argument("--binary", type=Path, default=Path("target/release/s3graph"))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        print(
            json.dumps(
                run(
                    args.snapshot,
                    args.binary,
                    args.gguf,
                    args.question,
                    Path(temp),
                    args.numbered,
                ),
                indent=2,
                ensure_ascii=False,
            )
        )
