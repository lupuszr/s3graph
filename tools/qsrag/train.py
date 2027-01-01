"""Fit shortest-path evidence on train.jsonl only, then export a Rust checkpoint."""

import argparse
import json
import random
import time
from pathlib import Path

import numpy as np
import torch
from model import Retriever, prepare, shortest_paths


def load(directory):
    texts = json.loads((directory / "texts.json").read_text())
    metadata = json.loads((directory / "encoder.json").read_text())
    ids = {text: i for i, text in enumerate(texts)}
    vectors = torch.from_numpy(
        np.fromfile(directory / "vectors.f32", dtype="<f4").reshape(
            len(texts), metadata["dimensions"]
        )
    )
    if len(ids) != len(texts) or not torch.isfinite(vectors).all():
        raise ValueError("invalid vocabulary or vectors")
    return ids, vectors, metadata["model"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--epochs", type=int, default=8)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--heads", type=int, default=2)
    parser.add_argument("--width", type=int, default=16)
    parser.add_argument("--layers", type=int, default=2)
    parser.add_argument("--hidden", type=int, default=32)
    parser.add_argument("--positive-weight", type=float, default=1.0)
    args = parser.parse_args()
    if (
        min(args.epochs, args.heads, args.width, args.layers, args.hidden, args.positive_weight)
        <= 0
    ):
        parser.error("expected positive hyperparameters")
    torch.set_num_threads(1)
    torch.manual_seed(args.seed)
    rng = random.Random(args.seed)
    root = args.directory
    ids, vectors, encoder = load(root)
    rows = []
    skipped = 0
    for line in (root / "train.jsonl").read_text().splitlines():
        row = json.loads(line)
        positives = shortest_paths(row["graph"], row["topics"], row["answers"])
        if not positives:
            skipped += 1
            continue
        labels = torch.zeros(len(row["graph"]))
        labels[list(positives)] = 1
        rows.append((prepare(row, ids), labels))
    if not rows:
        raise ValueError("no reachable training examples")
    print(len(rows), "training graphs,", skipped, "without a positive path", flush=True)
    net = Retriever(vectors.size(1), args.heads, args.width, args.layers, args.hidden)
    optimizer = torch.optim.AdamW(net.parameters(), lr=0.001)
    loss_fn = torch.nn.BCEWithLogitsLoss(pos_weight=torch.tensor(args.positive_weight))
    for epoch in range(1, args.epochs + 1):
        start = time.monotonic()
        rng.shuffle(rows)
        total = 0
        for graph, labels in rows:
            optimizer.zero_grad(set_to_none=True)
            loss = loss_fn(net(vectors, graph), labels)
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0, error_if_nonfinite=True)
            optimizer.step()
            total += float(loss.detach())
        print(epoch, round(total / len(rows), 6), round(time.monotonic() - start, 2), flush=True)
    with (root / "weights.json").open("w") as out:
        json.dump(net.eval().export(encoder), out, allow_nan=False, separators=(",", ":"))
    # Independent reference logits for the Rust implementation. No answers are read here.
    with torch.no_grad(), (root / "reference.jsonl").open("w") as out:
        for line in (root / "test.jsonl").read_text().splitlines():
            row = json.loads(line)
            scores = net(vectors, prepare(row, ids)).tolist() if row["graph"] else []
            print(json.dumps({"id": row["id"], "logits": scores}, allow_nan=False), file=out)


if __name__ == "__main__":
    main()
