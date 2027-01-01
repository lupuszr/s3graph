"""Regenerate the tiny Rust inference test with PyTorch. No QA data needed."""

import json

import torch
from model import Retriever

torch.manual_seed(123)
model = Retriever(2, heads=2, width=2, layers=2, hidden=4).eval()
vectors = torch.tensor([[1.0, 0.0], [0.0, 1.0], [1.0, 1.0], [-1.0, 1.0]])
case = (
    0,
    torch.tensor([1, 2, 3]),
    torch.tensor([0, 2]),
    torch.tensor([[0.0, 1.0], [1.0, 0.0], [1.0, 0.0]]),
    torch.tensor([[0, 0, 1], [0, 1, 2], [1, 0, 2], [2, 1, 0], [1, 1, 1]]).T,
)
with torch.no_grad():
    reference = model(vectors, case).tolist()
    # Reference each outgoing neighborhood with a separate dense softmax.
    qid, nodes, relations, flags, (h, r, t) = case
    q, rel = vectors[qid], vectors[relations]
    attention = []
    for stack, (i, j) in zip(model.directions, [(h, t), (t, h)]):
        x = torch.cat([vectors[nodes], q.expand(len(nodes), -1), flags], dim=1)
        layers = []
        for layer in stack:
            base = layer.activation(layer.source(x)[i] + layer.target(x)[j] + layer.edge(rel)[r])
            plus = layer.query(q) * layer.relation(rel)[r]
            logits = (base * layer.attention.flatten() + plus).view(len(i), 2, -1).sum(-1)
            weights = torch.empty_like(logits)
            for node in i.unique():
                weights[i == node] = torch.softmax(logits[i == node], dim=0)
            layers.append(weights.tolist())
            x = layer(x, q, rel, i, r, j)
        attention.append(layers)
fixture = {"weights": model.export("tiny"), "reference": reference, "attention": attention}
print(json.dumps(fixture, separators=(",", ":")))
