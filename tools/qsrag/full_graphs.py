"""Compact offline graph batches for the full QR-GAT experiment."""

import argparse
import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np
from full_data import SPLITS, digest, relation, shards
from model import shortest_paths
from path_answers import distance


def raw_rows(root, split):
    for file in shards(root, split):
        for batch in file.iter_batches(batch_size=8):
            for r in batch.to_pylist():
                yield {
                    "id": r["id"],
                    "question": r["question"],
                    "topics": r["q_entity"],
                    "answers": r["a_entity"],
                    "graph": sorted({(s, relation(p), o) for s, p, o in r["graph"]}),
                }


@dataclass
class Graph:
    info: dict
    nodes: np.ndarray
    rels: np.ndarray
    topics: np.ndarray
    edges: np.ndarray
    labels: np.ndarray
    answers: np.ndarray

    @classmethod
    def build(cls, row, ids):
        graph = row["graph"]
        nodes, rels = {}, {}
        edges = [
            (
                nodes.setdefault(s, len(nodes)),
                rels.setdefault(p, len(rels)),
                nodes.setdefault(o, len(nodes)),
            )
            for s, p, o in graph
        ]
        topics = sorted({nodes[t] for t in row["topics"] if t in nodes})
        labels = sorted(shortest_paths(graph, row["topics"], row["answers"]))
        answers = [nodes.get(a, -1) for a in sorted(set(row["answers"]))]
        info = {"id": row["id"], "qid": ids[row["question"]], "hops": distance(row)}
        arrays = (
            [ids[n] for n in nodes],
            [ids[p] for p in rels],
            topics,
            np.asarray(edges, dtype="<i4").reshape(-1, 3).T,
            labels,
            answers,
        )
        return cls(info, *(np.asarray(a, dtype="<i4") for a in arrays))

    def write(self, out):
        data = [
            self.nodes,
            self.rels,
            self.topics,
            self.edges,
            self.labels,
            self.answers,
        ]
        meta = dict(self.info, counts=[a.size for a in data])
        for a in data:
            out.write(a.tobytes())
        return meta


def pack(root):
    manifest = json.loads((root / "table.json").read_text())
    if digest(root / "texts.json") != manifest["texts_sha256"]:
        raise ValueError("stale vocabulary")
    ids = {s: i for i, s in enumerate(json.loads((root / "texts.json").read_text()))}
    for split, n in SPLITS.items():
        path = root / f"{split}.i32"
        meta = []
        with path.with_suffix(".tmp").open("wb") as out:
            for i, row in enumerate(raw_rows(root, split)):
                graph = Graph.build(row, ids)
                if len(graph.edges) and not len(graph.topics):
                    raise ValueError(f"missing topic for {row['id']}")
                meta.append(graph.write(out))
                if (i + 1) % 500 == 0:
                    print(split, i + 1, flush=True)
        if len(meta) != n:
            raise ValueError("incomplete split")
        path.with_suffix(".tmp").replace(path)
        info = {
            "texts_sha256": manifest["texts_sha256"],
            "data_sha256": digest(path),
            "cases": meta,
        }
        (root / f"{split}.json").write_text(json.dumps(info))
        print(
            split,
            len(meta),
            "rows",
            sum(r["counts"][3] // 3 for r in meta),
            "edges",
            sum(bool(r["counts"][4]) for r in meta),
            "with positive labels",
            sum(r["counts"][3] == 0 for r in meta),
            "empty",
            flush=True,
        )


def load(root, split):
    meta = json.loads((root / f"{split}.json").read_text())
    table = json.loads((root / "table.json").read_text())
    data = root / f"{split}.i32"
    if (
        digest(data) != meta["data_sha256"]
        or meta["texts_sha256"] != table["texts_sha256"]
    ):
        raise ValueError("stale graph data")
    arrays = np.memmap(data, dtype="<i4", mode="c")
    graphs = []
    offset = 0
    for row in meta["cases"]:
        values = []
        for size in row["counts"]:
            values.append(arrays[offset : offset + size])
            offset += size
        values[3] = values[3].reshape(3, -1)
        graphs.append(Graph(row, *values))
    if offset != len(arrays) or len(graphs) != SPLITS[split]:
        raise ValueError("incomplete graph data")
    return graphs


def vectors(root, split):
    table = json.loads((root / "table.json").read_text())
    dims = table["encoder"]["dimensions"]
    count = table["splits"][split]["ready_at"]
    # Train while the frozen text encoder finishes the later splits.
    return np.memmap(root / "vectors.f16", dtype="<f2", mode="c", shape=(count, dims))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    pack(parser.parse_args().root)
