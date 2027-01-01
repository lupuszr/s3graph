"""Paired ranking ablation on the two-household snapshots, with local inference."""

import argparse
import hashlib
import json
from pathlib import Path

import full_household as household
import select_path
from dbpedia_people import TWO_HOMES

MODES = {
    "paths": ["--paths"],
    "chains": ["--whole-chains"],
    "diverse": ["--diversify"],
    "both": ["--whole-chains", "--diversify"],
}
OPTIONS = {**MODES, "auto": []}


def fingerprint(folder):
    """Match the complete, ordered RDF and QR-GAT input to all selectors."""
    digest = hashlib.sha256()
    with (folder / "trace.jsonl").open() as rows:
        for line in rows:
            edge = json.loads(line)
            digest.update(
                json.dumps(
                    [edge[k] for k in ("subject", "predicate", "object", "logit")],
                    separators=(",", ":"),
                ).encode()
            )
            digest.update(b"\n")
    return digest.hexdigest()


def run(args):
    args.out.mkdir()
    for case in TWO_HOMES:
        household.retrieve(args, case, OPTIONS[args.mode])
    for case in TWO_HOMES:
        household.generate(args, case)
    select_path.evaluate(args.out, args.gguf, TWO_HOMES)
    for seed in range(5):
        select_path.evaluate(args.out, args.gguf, TWO_HOMES[:-1], seed)
    for case in TWO_HOMES:
        folder = args.out / case
        household.reference(args, case)
        household.audit(folder)
        household.write(folder / "pool.json", {"sha256": fingerprint(folder)})


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("base", type=Path)
    parser.add_argument("weights", type=Path)
    parser.add_argument("gguf", type=Path)
    parser.add_argument("vectors", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("mode", choices=OPTIONS)
    parser.add_argument("--binary", type=Path, default=Path("target/release/s3graph"))
    parser.add_argument(
        "--retriever", type=Path, default=Path("target/release/examples/qsrag_snapshot")
    )
    run(parser.parse_args())


if __name__ == "__main__":
    main()
