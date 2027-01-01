"""Freeze an unused WebQSP split and encode only uncached inputs locally."""

import argparse
import hashlib
import json
import re
import shutil
import time
import unicodedata
from pathlib import Path

import numpy as np
import pyarrow.compute as pc
import pyarrow.parquet as pq
from identity import metadata

SHARDS = {
    "test-00000-of-00002-9ee8d68f7d951e1f.parquet": "3e756abdcdf944e72fb7408ff670ff33d030c1a81413338478904e8b07c64235",
    "test-00001-of-00002-773a7b8213e159f5.parquet": "0f7b81b759a0c0a7e675f567b7b378687c849d5aeb75cd50409de80b1c5b0a83",
}
GROUPS = ("small", "large")


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as src:
        for block in iter(lambda: src.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def normalize(text):
    return " ".join(re.findall(r"\w+", unicodedata.normalize("NFKC", text).casefold()))


def split(pilot, second, root):
    seen_ids, seen_texts, topics, graphs = set(), set(), set(), set()
    prior_topics, prior_graphs = set(), set()
    strict = {group: [] for group in GROUPS}

    def add(row):
        seen_ids.add(row["id"])
        seen_texts.add(normalize(row["question"]))

    excluded = {}
    for key in ("train", "test"):
        with (pilot / f"{key}.jsonl").open() as f:
            n = 0
            for n, line in enumerate(f, 1):
                row = json.loads(line)
                add(row)
                prior_topics.update(row["topics"])
                prior_graphs.add(tuple(tuple(edge) for edge in row["graph"]))
                if key == "train":
                    topics.update(row["topics"])
                    graphs.add(tuple(tuple(edge) for edge in row["graph"]))
            excluded[key] = n
    plan = {
        "weights": digest(pilot / "weights.json"),
        "shards": SHARDS,
        "excluded": excluded,
        "raw": 0,
        "id_overlap": 0,
        "text_overlap": 0,
        "above_3000": 0,
        "groups": {},
    }
    for group in GROUPS:
        path = root / group
        path.mkdir()
        shutil.copyfile(pilot / "weights.json", path / "weights.json")
        (path / "train.jsonl").symlink_to((pilot / "train.jsonl").resolve())
        plan["groups"][group] = {
            "ids": [],
            "triples": 0,
            "training_topic": [],
            "training_graph": [],
        }
    for folder, (name, sha) in zip((pilot, second), SHARDS.items()):
        file = folder / name
        if digest(file) != sha:
            raise ValueError(f"unexpected input {name}")
        for batch in pq.ParquetFile(file).iter_batches(batch_size=16):
            sizes = pc.list_value_length(batch.column("graph")).to_pylist()
            for i, size in enumerate(sizes):
                plan["raw"] += 1
                qid = batch.column("id")[i].as_py()
                question = batch.column("question")[i].as_py()
                if qid in seen_ids:
                    plan["id_overlap"] += 1
                    continue
                if normalize(question) in seen_texts:
                    plan["text_overlap"] += 1
                    continue
                add({"id": qid, "question": question})
                if size > 3000:
                    plan["above_3000"] += 1
                    continue
                group = "small" if size <= 1500 else "large"
                info = plan["groups"][group]
                raw = batch.slice(i, 1).to_pylist()[0]
                graph = sorted(
                    {
                        (h, r.replace(".", " ").replace("_", " "), t)
                        for h, r, t in raw["graph"]
                    }
                )
                info["ids"].append(qid)
                info["triples"] += len(graph)
                if topics.intersection(raw["q_entity"]):
                    info["training_topic"].append(qid)
                if tuple(graph) in graphs:
                    info["training_graph"].append(qid)
                if (
                    not prior_topics.intersection(raw["q_entity"])
                    and tuple(graph) not in prior_graphs
                ):
                    strict[group].append(qid)
                with (root / group / "test.jsonl").open("a") as out:
                    print(
                        json.dumps(
                            {
                                "id": qid,
                                "question": question,
                                "topics": raw["q_entity"],
                                "answers": raw["a_entity"],
                                "graph": graph,
                            }
                        ),
                        file=out,
                    )
    for group, info in plan["groups"].items():
        info["test_sha256"] = digest(root / group / "test.jsonl")
        print(group, len(info["ids"]), info["triples"], "triples", flush=True)
    (root / "plan.json").write_text(json.dumps(plan, indent=2) + "\n")
    (root / "strict.json").write_text(json.dumps(strict, indent=2) + "\n")


def vectors(model, dest, sources, device, batch_size):
    from encode import encode
    from transformers import AutoTokenizer

    meta = metadata(model)
    dim = meta["dimensions"]
    texts = set()
    with (dest / "test.jsonl").open() as f:
        for line in f:
            row = json.loads(line)
            texts.add(row["question"])
            for triple in row["graph"]:
                texts.update(triple)
    cached = []
    with (dest / "vectors.tmp").open("wb") as out:
        for source in sources:
            if meta != json.loads((source / "encoder.json").read_text()):
                raise ValueError("encoder mismatch")
            table = json.loads((source / "texts.json").read_text())
            data = np.memmap(source / "vectors.f32", dtype="<f4", mode="r").reshape(
                len(table), dim
            )
            for i, text in enumerate(table):
                if text in texts:
                    out.write(data[i].tobytes())
                    texts.remove(text)
                    cached.append(text)
        # Reduce padding for MPS. Exact token counts use the encoder's own tokenizer.
        tokenizer = AutoTokenizer.from_pretrained(model, local_files_only=True)
        new = sorted(texts)
        lengths = (
            tokenizer(new, max_length=128, truncation=True, return_length=True)[
                "length"
            ]
            if new
            else []
        )
        new = [text for _, text in sorted(zip(lengths, new))]
        print(
            dest.name,
            "reuse",
            len(cached),
            "new",
            len(new),
            "tokens",
            sum(lengths),
            flush=True,
        )
        start = time.monotonic()
        done = 0
        for rows in encode(model, new, batch_size, device) if new else ():
            out.write(rows.numpy().astype("<f4", copy=False).tobytes())
            done += len(rows)
            if done % (batch_size * 20) == 0 or done == len(new):
                print(
                    dest.name,
                    done,
                    len(new),
                    round(time.monotonic() - start, 2),
                    flush=True,
                )
        if done != len(new):
            raise ValueError("incomplete encoding")
    (dest / "vectors.tmp").replace(dest / "vectors.f32")
    (dest / "texts.json").write_text(json.dumps(cached + new))
    (dest / "encoder.json").write_text(json.dumps(meta))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("pilot", type=Path)
    parser.add_argument("second_shard_directory", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--device", default="mps")
    parser.add_argument("--batch-size", type=int, default=128)
    parser.add_argument("--split-only", action="store_true")
    args = parser.parse_args()
    if args.batch_size < 1:
        parser.error("batch size must be positive")
    args.output.mkdir()
    split(args.pilot, args.second_shard_directory, args.output)
    if args.split_only:
        return
    sources = [args.pilot]
    for group in GROUPS:
        dest = args.output / group
        vectors(args.pilot / "model", dest, sources, args.device, args.batch_size)
        sources.append(dest)


if __name__ == "__main__":
    main()
