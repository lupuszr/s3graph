"""Run the complete retrieval and answer chain on all two-household snapshots."""

import argparse
import json
import subprocess
import tempfile
import time
from collections import Counter
from pathlib import Path

import dbpedia_search
import select_path
from answer_retrieved import answer
from dbpedia_people import DBO, EX, TWO_HOMES

QUESTION = "Where does Csordas Lena live?"
REFERENCE = (
    Path(__file__).resolve().parents[2] / "evidence/qsrag/dbpedia-people/two-homes.rq"
)


def write(path, value):
    path.write_text(
        json.dumps(value, indent=2, ensure_ascii=False, allow_nan=False) + "\n"
    )


def retrieve(args, case, ranking_flags=()):
    snapshot = args.base / case / "data"
    folder = args.out / case
    folder.mkdir()
    with tempfile.TemporaryDirectory() as tmp:
        link = dbpedia_search.run(snapshot, args.binary, None, QUESTION, Path(tmp))
    write(folder / "link.json", link)
    if link["status"] != "linked" or len(link["identity"]) != 1:
        raise ValueError("expected a unique person from the two name orders")
    command = [
        args.retriever,
        snapshot,
        args.weights,
        "--vectors" if args.vectors else "--embedder",
        args.vectors or args.embedder,
        "--topic",
        link["topic"][1:-1],
        "--graph",
        link["graph"][1:-1],
        "--hops",
        "3",
        "--fanout-limit",
        "64",
        "--trace",
        folder / "trace.jsonl",
        *ranking_flags,
        QUESTION,
    ]
    start = time.monotonic()
    proc = subprocess.run(command, capture_output=True, check=False)
    elapsed = round(1000 * (time.monotonic() - start), 3)
    if proc.returncode:
        raise RuntimeError(proc.stderr[-500:])
    ranking = json.loads(proc.stdout)
    if (
        ranking["truncated"]
        or ranking["question"] != QUESTION
        or ranking["graph"] != link["graph"][1:-1]
    ):
        raise ValueError("truncated candidate graph or mixed inputs")
    io = json.loads(proc.stderr.splitlines()[-1])
    write(folder / "io.json", {"elapsed_ms": elapsed, "reader": io})
    write(folder / "ranking.json", ranking)
    # Adapt the same selected facts to the optional path chooser. No further reads.
    write(folder / "walk.json", {**ranking, "topic": link["topic"], "hops": 3})
    print(case, ranking["candidates"], len(ranking["triples"]), io["bytes"], flush=True)


def generate(args, case):
    folder = args.out / case
    ranking = json.loads((folder / "ranking.json").read_text())
    topic = json.loads((folder / "link.json").read_text())["topic"]
    result = answer(ranking, topic, args.gguf, False)
    if result["count"] != len(ranking["triples"]):
        raise ValueError("some ranked facts were withheld")
    write(folder / "answer.json", result)
    print(case, result["count"], result["raw"].replace("\n", " "), flush=True)


def reference(args, case):
    proc = subprocess.run(
        [args.binary, "query", args.base / case / "data", REFERENCE],
        capture_output=True,
        check=True,
    )
    write(args.out / case / "reference.json", json.loads(proc.stdout))


def audit(folder):
    """Read the answer key only after both answer modes have finished."""
    rows = json.loads((folder / "reference.json").read_text())["Select"]["rows"]
    ranking = json.loads((folder / "ranking.json").read_text())
    if len(rows) > 1:
        raise ValueError("multiple reference results")
    chain = []
    if rows:
        nodes = rows[0]
        predicates = [EX + "livesWith", EX + "hasFamily", DBO + "residence"]
        chain = [(nodes[i], f"<{p}>", nodes[i + 1]) for i, p in enumerate(predicates)]

    def key(triple):
        return triple["subject"], triple["predicate"], triple["object"]

    positions = {key(t): i for i, t in enumerate(ranking["triples"], 1)}
    found = {}
    seen = set()
    count = 0
    with (folder / "trace.jsonl").open() as source:
        for count, line in enumerate(source, 1):
            edge = json.loads(line)
            triple = key(edge)
            if edge["rank"] != count or edge["selected"] != (triple in positions):
                raise ValueError("inconsistent trace")
            if edge["selected"]:
                if edge["rerank"]["position"] != positions[triple]:
                    raise ValueError("selection order mismatch")
                seen.add(triple)
            if triple in chain:
                found[triple] = edge
    if count != ranking["candidates"] or seen != positions.keys():
        raise ValueError("incomplete trace")
    write(
        folder / "audit.json",
        {
            "reference": rows[0][-1] if rows else None,
            "chain": [found.get(t) for t in chain],
            "selected_positions": [positions.get(t) for t in chain],
            "selected_predicates": Counter(t["predicate"] for t in ranking["triples"]),
        },
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("base", type=Path)
    parser.add_argument("weights", type=Path)
    parser.add_argument("gguf", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/s3graph"))
    parser.add_argument(
        "--retriever", type=Path, default=Path("target/release/examples/qsrag_snapshot")
    )
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--vectors", type=Path)
    source.add_argument("--embedder", type=Path)
    args = parser.parse_args()
    args.out.mkdir()
    for case in TWO_HOMES:
        retrieve(args, case)
    for case in TWO_HOMES:
        generate(args, case)
    select_path.evaluate(args.out, args.gguf, TWO_HOMES)
    for case in TWO_HOMES:
        reference(args, case)
        audit(args.out / case)


if __name__ == "__main__":
    main()
