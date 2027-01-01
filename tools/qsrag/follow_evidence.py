"""Diagnostic outward traversal after name resolution, with optional first-hop ranking."""

import argparse
import json
import subprocess
import tempfile
import time
from pathlib import Path


def follow(topic, outgoing, hops, budget, degree, seeds=None):
    """Follow IRIs only. Do not keep arbitrary prefixes of high-degree nodes."""
    queue = [(topic, 0)]
    visited = {topic}
    facts = []
    skipped = []
    for node, depth in queue:
        rows = seeds if depth == 0 and seeds is not None else outgoing(node)
        if rows is None or len(rows) > degree:
            skipped.append(node)
            continue
        for predicate, obj in sorted(set(rows)):
            if len(facts) == budget:
                return facts, skipped, True
            facts.append({"subject": node, "predicate": predicate, "object": obj})
            if depth + 1 < hops and obj.startswith("<") and obj not in visited:
                visited.add(obj)
                queue.append((obj, depth + 1))
    return facts, skipped, False


def query(args, directory):
    link = json.loads(args.lookup.read_text())
    if "topic" not in link:
        raise ValueError("one resolved topic is required")
    graph, question, topic = link["graph"], link["question"], link["topic"]
    steps = []
    seeds = None
    if args.ranking:
        ranked = json.loads(args.ranking.read_text())
        if graph != "<" + ranked["graph"] + ">" or ranked["question"] != question:
            raise ValueError("different graph or question")
        seeds = [
            (t["predicate"], t["object"])
            for t in ranked["triples"]
            if t["subject"] == topic
        ]

    def outgoing(node):
        path = directory / "next.rq"
        if args.incident:
            body = f"{{ {node} ?p ?o }} UNION {{ ?incoming ?p {node} }}"
        else:
            body = f"{node} ?p ?o"
        sparql = f"SELECT ?p ?o WHERE {{ GRAPH {graph} {{ {body} }} }} LIMIT {args.degree + 1}"
        path.write_text(sparql)
        start = time.monotonic()
        result = subprocess.run(
            [args.binary, "query", args.snapshot, path],
            capture_output=True,
            check=False,
        )
        if result.returncode:
            raise RuntimeError(result.stderr[:400])
        rows = json.loads(result.stdout)["Select"]["rows"]
        io = json.loads(result.stderr)
        steps.append(
            {
                "query": sparql,
                "rows": len(rows),
                "reads": io["reads"],
                "bytes": io["bytes"],
                "ms": round((time.monotonic() - start) * 1000, 3),
            }
        )
        if len(rows) > args.degree:
            return None
        return [(p, o) for p, o in rows if o is not None]

    triples, hubs, truncated = follow(
        topic, outgoing, args.hops, args.budget, args.degree, seeds
    )
    return {
        "question": question,
        "graph": graph[1:-1],
        "topic": topic,
        "ranked_start": seeds is not None,
        "incident": args.incident,
        "degree": args.degree,
        "hops": args.hops,
        "budget": args.budget,
        "steps": steps,
        "stopped": hubs,
        "truncated": truncated,
        "triples": triples,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("snapshot", type=Path)
    parser.add_argument("lookup", type=Path)
    parser.add_argument("--ranking", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/s3graph"))
    parser.add_argument("--degree", type=int, default=64)
    parser.add_argument(
        "--incident",
        action="store_true",
        help="count incoming rows toward the degree bound",
    )
    parser.add_argument("--hops", type=int, default=3)
    parser.add_argument("--budget", type=int, default=200)
    args = parser.parse_args()
    if min(args.degree, args.hops, args.budget) < 1:
        parser.error("expected positive bounds")
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(query(args, Path(temp)), indent=2))
