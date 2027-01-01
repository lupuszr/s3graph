"""Offline QR-GAT training model. The database executes the exported weights in Rust."""

from collections import defaultdict, deque

import torch
from torch import nn


def shortest_paths(edges, topics, answers):
    """Union of all shortest undirected paths for each (topic, answer) pair."""
    adjacent = defaultdict(list)
    for i, (h, _, t) in enumerate(edges):
        adjacent[h].append((t, i))
        adjacent[t].append((h, i))
    positive = set()
    for topic in set(topics):
        queue = deque([topic])
        distances = {topic: 0}
        while queue:
            node = queue.popleft()
            for nxt, _ in adjacent[node]:
                if nxt not in distances:
                    distances[nxt] = distances[node] + 1
                    queue.append(nxt)
        seen = set(answers).intersection(distances)
        queue = deque(seen)
        while queue:
            node = queue.popleft()
            for prev, edge in adjacent[node]:
                if distances.get(prev) == distances[node] - 1:
                    positive.add(edge)
                    if prev not in seen:
                        queue.append(prev)
                        seen.add(prev)
    return positive


def prepare(row, ids):
    graph = row["graph"]
    topics = set(row["topics"])
    nodes, relations = {}, {}
    edges = []
    for h, r, t in graph:
        edges.append(
            (
                nodes.setdefault(h, len(nodes)),
                relations.setdefault(r, len(relations)),
                nodes.setdefault(t, len(nodes)),
            )
        )
    return (
        ids[row["question"]],
        torch.tensor([ids[x] for x in nodes]),
        torch.tensor([ids[x] for x in relations]),
        torch.tensor([[float(x not in topics), float(x in topics)] for x in nodes]),
        torch.tensor(edges, dtype=torch.long).reshape(-1, 3).T.contiguous(),
    )


def flat(tensor):
    return tensor.detach().flatten().tolist()


class Layer(nn.Module):
    def __init__(self, inputs, dim, heads, width):
        super().__init__()
        self.heads = heads
        hidden = heads * width
        self.source = nn.Linear(inputs, hidden, bias=False)
        self.target = nn.Linear(inputs, hidden, bias=False)
        self.edge = nn.Linear(dim, hidden, bias=False)
        self.query = nn.Linear(dim, hidden, bias=False)
        self.relation = nn.Linear(dim, hidden, bias=False)
        self.attention = nn.Parameter(torch.empty(heads, width))
        nn.init.xavier_uniform_(self.attention)
        self.norm = nn.LayerNorm(hidden)
        self.activation = nn.LeakyReLU(0.2)

    def forward(self, x, query, relations, i, r, j):
        source, target = self.source(x), self.target(x)
        base = self.activation(source[i] + target[j] + self.edge(relations)[r])
        logits = (base.view(len(i), self.heads, -1) * self.attention).sum(-1)
        plus = self.query(query) * self.relation(relations)
        logits = logits + plus.view(len(relations), self.heads, -1).sum(-1)[r]
        shape = (len(x), self.heads)
        peak = logits.new_full(shape, -torch.inf)
        peak.scatter_reduce_(0, i[:, None].expand_as(logits), logits.detach(), "amax")
        weights = (logits - peak[i]).exp()
        denom = logits.new_zeros(shape).index_add_(0, i, weights)
        values = target[j].view(len(i), self.heads, -1)
        messages = values * (weights / denom[i]).unsqueeze(-1)
        result = torch.zeros_like(target).index_add_(0, i, messages.flatten(1))
        return self.norm(result)

    def export(self):
        matrices = {
            k: flat(getattr(self, k).weight)
            for k in ("source", "target", "edge", "query", "relation")
        }
        return dict(
            **matrices,
            attention=flat(self.attention),
            scale=flat(self.norm.weight),
            bias=flat(self.norm.bias),
        )


class Retriever(nn.Module):
    def __init__(self, dim, heads=2, width=16, layers=2, hidden=32, dropout=0.1):
        super().__init__()
        self.dim, self.heads, self.width = dim, heads, width
        self.dropout = nn.Dropout(dropout)
        size = heads * width
        self.directions = nn.ModuleList(
            [
                nn.ModuleList(
                    [
                        Layer(size if n else 2 * dim + 2, dim, heads, width)
                        for n in range(layers)
                    ]
                )
                for _ in range(2)
            ]
        )
        self.first = nn.Linear(2 * dim + 4 * size, hidden, bias=False)
        self.second = nn.Linear(hidden, 1, bias=False)

    def forward(self, vectors, case, *, factored=False):
        qid, nodes, rel, flags, (h, r, t) = case
        q, entity, relation = (
            vectors[qid].float(),
            vectors[nodes].float(),
            vectors[rel].float(),
        )
        initial = self.dropout(
            torch.cat([entity, q.expand(len(nodes), -1), flags], dim=1)
        )
        outputs = []
        for layers, (i, j) in zip(self.directions, [(h, t), (t, h)]):
            x = initial
            for layer in layers:
                x = layer(x, q, relation, i, r, j)
            outputs.append(x)
        x = torch.cat(outputs, dim=1)
        if factored:
            # Same linear map as below. Avoid repeating the 1024-wide question
            # and predicate vectors for every edge in a large graph.
            width = x.shape[1]
            wq, wh, wr, wt = self.first.weight.split(
                (self.dim, width, self.dim, width), dim=1
            )
            linear = nn.functional.linear
            rows = (
                linear(q, wq)
                + linear(x, wh)[h]
                + linear(relation, wr)[r]
                + linear(x, wt)[t]
            )
            return self.second(rows.relu()).flatten()
        triples = torch.cat([q.expand(len(h), -1), x[h], relation[r], x[t]], dim=1)
        return self.second(self.first(triples).relu()).flatten()

    def export(self, encoder):
        forward, reverse = [
            [layer.export() for layer in stack] for stack in self.directions
        ]
        return {
            "format": "s3graph-qr-gat-1",
            "encoder": encoder,
            "dim": self.dim,
            "heads": self.heads,
            "width": self.width,
            "forward": forward,
            "reverse": reverse,
            "first": flat(self.first.weight),
            "second": flat(self.second.weight),
        }
