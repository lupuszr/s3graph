"""One full-data fit per hyperparameter pair, with three checkpoints each."""

import argparse
import json
import random
import time
from itertools import product
from pathlib import Path

import torch
from full_data import digest
from full_graphs import load, vectors
from model import Retriever

GRID = {"fast": 1e-3, "slow": 3e-4}
WEIGHTS = [1, 16]
EPOCHS = [2, 4, 8]
RUNS = {
    f"{name}-{w}": {"lr": lr, "positive_weight": w}
    for (name, lr), w in product(GRID.items(), WEIGHTS)
}


def prepare_case(graph):
    flags = torch.zeros((len(graph.nodes), 2))
    flags[:, 0] = 1
    flags[torch.from_numpy(graph.topics)] = torch.tensor([0.0, 1.0])
    labels = torch.zeros(graph.edges.shape[1])
    labels[torch.from_numpy(graph.labels)] = 1.0
    return (
        graph.info["qid"],
        torch.from_numpy(graph.nodes),
        torch.from_numpy(graph.rels),
        flags,
        torch.from_numpy(graph.edges).long(),
    ), labels


def train_epoch(net, optimizer, loss_fn, table, rows):
    net.train()
    total = 0.0
    for case, labels in rows:
        optimizer.zero_grad(set_to_none=True)
        loss = loss_fn(net(table, case, factored=True), labels)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0, error_if_nonfinite=True)
        optimizer.step()
        total += loss.item()
    return total / len(rows)


def fit(root, run):
    torch.set_num_threads(2)
    torch.manual_seed(42)
    rng = random.Random(42)
    table = torch.from_numpy(vectors(root, "train"))
    info = json.loads((root / "table.json").read_text())
    graphs = load(root, "train")
    rows = [prepare_case(g) for g in graphs]
    if any(not len(y) for _, y in rows):
        raise ValueError("unexpected empty training graph")
    settings = RUNS[run]
    model = Retriever(table.size(1))
    optimizer = torch.optim.AdamW(model.parameters(), lr=settings["lr"])
    loss_fn = torch.nn.BCEWithLogitsLoss(
        pos_weight=torch.tensor(float(settings["positive_weight"]))
    )
    directory = root / run
    directory.mkdir(exist_ok=True)
    stats = []
    for epoch in range(1, max(EPOCHS) + 1):
        start = time.monotonic()
        rng.shuffle(rows)
        loss = train_epoch(model, optimizer, loss_fn, table, rows)
        log = dict(
            run=run,
            epoch=epoch,
            loss=loss,
            seconds=time.monotonic() - start,
            graphs=len(rows),
            **settings,
        )
        if epoch in EPOCHS:
            path = directory / f"epoch-{epoch}.json"
            with path.with_suffix(".tmp").open("w") as f:
                json.dump(
                    model.eval().export(info["encoder"]["model"]),
                    f,
                    allow_nan=False,
                    separators=(",", ":"),
                )
            path.with_suffix(".tmp").replace(path)
            log["sha256"] = digest(path)
        print(json.dumps(log), flush=True)
        stats.append(log)
        (directory / "fit.json").write_text(
            json.dumps(stats, indent=2, allow_nan=False) + "\n"
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("run", choices=RUNS)
    args = parser.parse_args()
    fit(args.directory, args.run)
