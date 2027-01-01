"""Check the fixed-budget router on RoG-WebQSP validation in small local batches."""

import argparse
import hashlib
import json
import tempfile
from collections import Counter
from itertools import islice
from pathlib import Path

import numpy as np
from chain_report import coverage, save_rows
from full_data import SPLITS, digest
from full_graphs import raw_rows
from full_household import write
from holdout import GROUPS, normalize
from holdout_report import fingerprint
from path_answers import read
from path_bench import AUTO_MODES, ROUTES, score, timed_pass


def questions(full, pilot, holdout, excluded):
    ids, texts, topics, graphs = set(), set(), set(), set()
    for src in [pilot / "train.jsonl", pilot / "test.jsonl"] + [
        holdout / group / "test.jsonl" for group in GROUPS
    ]:
        for row in read(src):
            ids.add(row["id"])
            texts.add(normalize(row["question"]))
            topics.update(row["topics"])
            graphs.add(fingerprint(row))

    for row in raw_rows(full, "validation"):
        if row["id"] in ids or normalize(row["question"]) in texts:
            excluded["id_or_text"] += 1
        elif topics.intersection(row["topics"]) or fingerprint(row) in graphs:
            excluded["topic_or_graph"] += 1
        elif not any(
            s in row["topics"] or o in row["topics"] for s, _, o in row["graph"]
        ):
            excluded["no_linked_topic"] += 1
        else:
            yield row


def old_fixed(row, logits):
    """Original decision before lookahead, for reproducing comparisons without an old binary."""
    ids = sorted(range(len(logits)), key=logits.__getitem__, reverse=True)[:100]
    groups = Counter()
    for i in ids:
        s, p, o = row["graph"][i]
        if s not in row["topics"] and o not in row["topics"]:
            groups[p, o] += 1
    if len(ids) == len(logits) or sum(groups.values()) - len(groups) < 2:
        return "paths"
    return "chains" if max(groups.values()) > len(ids) // 2 else "diverse"


def batch_scores(batch, pilot, binary, tmp, ids, vectors, previous):
    for name in ("train.jsonl", "weights.json", "encoder.json"):
        (tmp / name).symlink_to((pilot / name).resolve())
    save_rows(tmp / "test.jsonl", batch)
    used = {row["question"] for row in batch}
    used.update(t for row in batch for edge in row["graph"] for t in edge)
    vocab = sorted(used, key=ids.__getitem__)
    write(tmp / "texts.json", vocab)
    with (tmp / "vectors.f32").open("wb") as stream:
        for i in range(0, len(vocab), 2048):
            chunk = vectors[[ids[t] for t in vocab[i : i + 2048]]].astype("<f4")
            if not np.allclose(np.linalg.norm(chunk, axis=1), 1.0, atol=0.005):
                raise ValueError("invalid or incomplete embedding")
            chunk.tofile(stream)

    first, runs = {}, {}
    for mode in AUTO_MODES:
        first[mode], timing = timed_pass(binary, tmp, mode, tmp / mode)
        runs[mode] = [timing]
    score(tmp, tmp, first, runs, AUTO_MODES)
    for i, case in enumerate(read(tmp / "path-questions.jsonl")):
        row = batch[i]
        result = first["auto"][i]
        before = old_fixed(row, result["logits"])
        if previous is not None:
            old = json.loads(next(previous))
            if (
                old["id"] != case["id"]
                or old["logits"] != result["logits"]
                or ROUTES[old["decisions"]["fixed"]["chosen"]] != before
                or old["fixed"] != first[before][i]["fixed"]
                or any(old[k] != result[k] for k in ("small", "adaptive"))
            ):
                raise ValueError(f"old selector mismatch in {case['id']}")
        yield dict(case, graph=fingerprint(row), previous_fixed=before)


def run(full, pilot, holdout, out, binary, previous):
    table = json.loads((full / "table.json").read_bytes())
    if table["encoder"] != json.loads((pilot / "encoder.json").read_bytes()):
        raise ValueError("encoder changed")
    if digest(full / "texts.json") != table["texts_sha256"]:
        raise ValueError("stale embedding vocabulary")
    out.mkdir()
    excluded = Counter()
    source = questions(full, pilot, holdout, excluded)
    ids = {t: i for i, t in enumerate(json.loads((full / "texts.json").read_bytes()))}
    vectors = np.memmap(full / "vectors.f16", mode="r", dtype="<f2").reshape(
        -1, table["encoder"]["dimensions"]
    )
    rows, triples = [], 0
    data = hashlib.sha256()
    while batch := list(islice(source, 12)):
        for r in batch:
            data.update((json.dumps(r, separators=(",", ":")) + "\n").encode())
            triples += len(r["graph"])
        with tempfile.TemporaryDirectory(dir=out) as tmp:
            rows.extend(
                batch_scores(batch, pilot, binary, Path(tmp), ids, vectors, previous)
            )
        print(len(rows), "questions checked", flush=True)
    if len(rows) + sum(excluded.values()) != SPLITS["validation"] or len(
        {r["id"] for r in rows}
    ) != len(rows):
        raise ValueError("incomplete or duplicate split")
    if previous is not None and next(previous, None) is not None:
        raise ValueError("unexpected extra questions")
    save_rows(out / "validation.jsonl", rows)
    write(
        out / "validation.json",
        {
            "excluded": excluded,
            "questions": len(rows),
            "triples": triples,
            "test_sha256": data.hexdigest(),
            "weights": digest(pilot / "weights.json"),
            "quality": coverage(rows, AUTO_MODES),
        },
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for key in ("full", "pilot", "holdout", "out"):
        parser.add_argument(key, type=Path)
    parser.add_argument("--binary", default="target/release/examples/qsrag_eval")
    parser.add_argument("--previous", type=argparse.FileType("r"))
    args = parser.parse_args()
    run(**vars(args))
