"""Supply the actual adaptive QR-GAT result to a local reasoner, with stable edge IDs."""

import argparse
import json
import subprocess
import time
from pathlib import Path

PREFIXES = {
    "urn:fixture:person:": "person:",
    "urn:fixture:household:": "home:",
    "http://dbpedia.org/resource/": "dbr:",
    "http://dbpedia.org/ontology/": "dbo:",
    "http://www.w3.org/2000/01/rdf-schema#": "rdfs:",
    "http://xmlns.com/foaf/0.1/": "foaf:",
    "https://example.org/": "ex:",
}


def display(value):
    if value.startswith("<") and value.endswith(">"):
        for prefix, name in PREFIXES.items():
            if value[1:].startswith(prefix):
                return name + value[len(prefix) + 1 : -1]
    return value


def evidence(ranking, topic, forward):
    rows = {
        i: [r["subject"], r["predicate"], r["object"]]
        for i, r in enumerate(ranking["triples"], 1)
    }
    if forward:
        visited = {topic}
        while True:
            frontier = {o for s, _, o in rows.values() if s in visited} - visited
            if not frontier:
                break
            visited.update(frontier)
        rows = {i: t for i, t in rows.items() if t[0] in visited}
    return {i: list(map(display, t)) for i, t in rows.items()}


def validate_path(raw, topic, rows):
    """Verify connectivity, not semantic relevance. Never substitute a different edge."""
    try:
        ids = json.loads(raw)
    except json.JSONDecodeError:
        return {"status": "invalid"}
    if not isinstance(ids, list):
        return {"status": "invalid"}
    if not ids:
        return {"status": "abstained"}
    node = display(topic)
    visited = {node}
    for index in ids:
        if type(index) is not int or index not in rows:
            return {"status": "invalid"}
        source, _, target = rows[index]
        if source != node or target in visited:
            return {"status": "disconnected"}
        node = target
        visited.add(node)
    return {"status": "connected", "terminal": node}


def answer(ranking, topic, gguf, forward, path=False):
    rows = evidence(ranking, topic, forward)
    text = "\n".join(f"{i}. {s} {p} {o}" for i, (s, p, o) in rows.items())
    task = (
        "Return ONLY a JSON array of fact numbers forming a directed path from the topic to the answer. "
        "Start at the topic. Each next fact must have the previous object's ID as its subject. "
        "Use the relations that support the exact question. If no unique answer is supported, return []."
        if path
        else "Return a JSON object with an answer string and an evidence array of the supporting fact numbers. "
        "Use UNKNOWN if the facts do not support an answer."
    )
    prompt = (
        "<|im_start|>user\nAnswer the English question using only the numbered RDF facts below. "
        "The topic is a candidate match from the name lookup. Assume this match for this question. "
        "Follow the facts from that individual. Ignore unrelated individuals. "
        + task
        + "\n"
        + ranking["question"]
        + "\nTopic "
        + display(topic)
        + "\n"
        + text
        + "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
    )
    start = time.monotonic()
    run = subprocess.run(
        [
            "llama-completion",
            "-m",
            gguf,
            "--temp",
            "0",
            "-n",
            "96",
            "-c",
            "8192",
            "--no-warmup",
            "--no-display-prompt",
            "--no-conversation",
            "-p",
            prompt,
        ],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        check=True,
    )
    if "truncating input" in run.stderr or "context shift" in run.stderr:
        raise ValueError("context overflow")
    raw = run.stdout.strip().removesuffix("[end of text]").strip()
    return {
        "question": ranking["question"],
        "topic": topic,
        "forward_only": forward,
        "count": len(rows),
        "facts": rows,
        "raw": raw,
        **({"path": validate_path(raw, topic, rows)} if path else {}),
        "elapsed_ms": round(1000 * (time.monotonic() - start), 3),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("ranking", type=Path)
    parser.add_argument("lookup", type=Path)
    parser.add_argument("gguf", type=Path)
    parser.add_argument("--forward-only", action="store_true")
    parser.add_argument(
        "--path",
        action="store_true",
        help="request ordered fact IDs and validate the path",
    )
    args = parser.parse_args()
    rank = json.loads(args.ranking.read_text())
    link = json.loads(args.lookup.read_text())
    if rank["question"] != link["question"] or rank["graph"] != link["graph"].strip(
        "<>"
    ):
        raise ValueError("different query or graph")
    print(
        json.dumps(
            answer(rank, link["topic"], args.gguf, args.forward_only, args.path),
            indent=2,
            ensure_ascii=False,
        )
    )
