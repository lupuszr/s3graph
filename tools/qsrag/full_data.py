"""Build a resumable, shared embedding table for every RoG-WebQSP graph."""

import argparse
import hashlib
import json
import shutil
import time
from pathlib import Path

import numpy as np
import pyarrow.compute as pc
import pyarrow.parquet as pq
from identity import metadata

SPLITS = {"train": 2826, "validation": 246, "test": 1628}


def digest(file):
    h = hashlib.sha256()
    with file.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def shards(root, split):
    for line in Path(__file__).with_name("full.sha256").read_text().splitlines():
        sha, name = line.split()
        if name.startswith(split + "-"):
            path = root / name
            if digest(path) != sha:
                raise ValueError(f"invalid source {name}")
            yield pq.ParquetFile(path)


def relation(text):
    return text.replace(".", " ").replace("_", " ")


def vocabulary(root, model, sources):
    from transformers import AutoTokenizer

    meta = metadata(model)
    tokenizer = AutoTokenizer.from_pretrained(model, local_files_only=True)
    entries = []
    done = set()
    ids = set()
    stats = {}
    for split, expected in SPLITS.items():
        new = set()
        rows = triples = 0
        for shard in shards(root, split):
            for batch in shard.iter_batches(
                batch_size=32, columns=["id", "question", "graph"]
            ):
                ids.update(batch[0].to_pylist())
                rows += batch.num_rows
                new.update(batch[1].to_pylist())
                edges = batch[2].flatten()
                triples += len(edges)
                for i in range(3):
                    strings = pc.unique(pc.list_element(edges, i)).to_pylist()
                    new.update(map(relation, strings) if i == 1 else strings)
        if rows != expected or len(ids) != rows + sum(
            s["rows"] for s in stats.values()
        ):
            raise ValueError(f"duplicate or incomplete {split}")
        new.difference_update(done)
        done.update(new)
        texts = sorted(new)
        del new
        lengths = []
        for offset in range(0, len(texts), 8192):
            lengths.extend(
                tokenizer(
                    texts[offset : offset + 8192],
                    max_length=128,
                    truncation=True,
                    return_length=True,
                )["length"]
            )
        order = sorted(range(len(texts)), key=lengths.__getitem__)
        entries.extend(texts[i] for i in order)
        stats[split] = {
            "rows": rows,
            "triples": triples,
            "new_texts": len(texts),
            "end": len(entries),
            "tokens": sum(lengths),
        }
        print(split, stats[split], flush=True)
    del done, texts, lengths, order
    # Prefix all splits with verified existing embeddings. No cached labels or model scores.
    pending = set(entries)
    cached = []
    with (root / "vectors.tmp").open("wb") as out:
        for source in sources:
            if json.loads((source / "encoder.json").read_text()) != meta:
                raise ValueError("incompatible encoder")
            table = json.loads((source / "texts.json").read_text())
            data = np.memmap(source / "vectors.f32", dtype="<f4", mode="r").reshape(
                len(table), meta["dimensions"]
            )
            for i, text in enumerate(table):
                if text in pending:
                    pending.remove(text)
                    cached.append(text)
                    out.write(data[i].astype("<f2").tobytes())
    for split in SPLITS:
        s = stats[split]
        s["ready_at"] = len(cached) + sum(t in pending for t in entries[: s["end"]])
    order = cached + [t for t in entries if t in pending]
    manifest = {
        "splits": stats,
        "encoder": meta,
        "rows": len(order),
        "cached": len(cached),
    }
    print(
        "table",
        len(order),
        "cached",
        len(cached),
        "to encode",
        len(pending),
        stats,
        flush=True,
    )
    (root / "texts.json").write_text(json.dumps(order))
    manifest["texts_sha256"] = digest(root / "texts.json")
    (root / "vectors.tmp").replace(root / "vectors.f16")
    (root / "table.json").write_text(json.dumps(manifest, indent=2) + "\n")


def encode_remaining(root, model, batch_size, device):
    from encode import encode

    manifest = json.loads((root / "table.json").read_text())
    if (
        metadata(model) != manifest["encoder"]
        or digest(root / "texts.json") != manifest["texts_sha256"]
    ):
        raise ValueError("encoder or inputs changed")
    texts = json.loads((root / "texts.json").read_text())
    path = root / "vectors.f16"
    stride = 2 * manifest["encoder"]["dimensions"]
    offset = path.stat().st_size // stride
    if not manifest["cached"] <= offset <= len(texts) == manifest["rows"]:
        raise ValueError("unexpected table size")
    if shutil.disk_usage(root).free < (len(texts) - offset) * stride + 700 * 1024**2:
        raise ValueError("insufficient disk space for embeddings")
    start = time.monotonic()
    done = offset
    with path.open("r+b") as out:
        out.seek(offset * stride)
        out.truncate()
        for rows in encode(model, texts[offset:], batch_size, device):
            out.write(rows.numpy().astype("<f2").tobytes())
            done += len(rows)
            if (done - offset) % (batch_size * 16) == 0 or done == len(texts):
                out.flush()
                print(
                    "encoded",
                    done,
                    len(texts),
                    round(time.monotonic() - start, 2),
                    flush=True,
                )
    if done != len(texts):
        raise ValueError("incomplete input")
    (root / "vectors.sha256").write_text(digest(path) + "  vectors.f16\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("model", type=Path)
    parser.add_argument("--cache", action="append", default=[], type=Path)
    parser.add_argument("--batch", type=int, default=256)
    parser.add_argument("--device", default="mps")
    args = parser.parse_args()
    if not (args.root / "table.json").is_file():
        vocabulary(args.root, args.model, args.cache)
    encode_remaining(args.root, args.model, args.batch, args.device)
