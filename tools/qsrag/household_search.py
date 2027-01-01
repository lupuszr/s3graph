"""Pilot: link a name, request reachable predicate paths, execute only the chosen path."""

import argparse
import json
import re
import subprocess
import tempfile
import time
import unicodedata
from pathlib import Path


def choose(model, question, paths):
    # The model can select a path, not supply arbitrary query text or entity IDs.
    prompt = (
        "<|im_start|>user\nChoose the shortest relation path from the person in the "
        "question to a value that answers the question. Each array lists the RDF "
        "predicates to follow in order. Reject paths that would only establish a "
        "fact about someone else. Do not guess. Return only one JSON array copied "
        "from the list, or [] if none supports an answer.\n"
        + json.dumps({"question": question, "paths": paths}, ensure_ascii=False)
        + "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
    )
    return complete(model, prompt)


def translate(model, question):
    return complete(
        model,
        (
            "<|im_start|>user\nTranslate this Hungarian question to English. Keep names "
            "unchanged. Only output the translated question, without answering.\n"
            + question
            + "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        ),
    )


def complete(model, prompt):
    run = subprocess.run(
        [
            "llama-completion",
            "-m",
            model,
            "--temp",
            "0",
            "-n",
            "48",
            "-c",
            "4096",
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
    return run.stdout.strip().removesuffix("[end of text]").strip()


def folded(token):
    return "".join(
        c
        for c in unicodedata.normalize("NFD", token.casefold())
        if not unicodedata.combining(c)
    )


def identify(select, args, graph, tokens):
    """Resolve a name in the fixture. A parent's surname is only a hint."""
    words = {folded(word) for word in tokens}
    variants = sorted(set(tokens) | {word.title() for word in words})
    values = " ".join(json.dumps(t, ensure_ascii=False) for t in variants)
    rows = select(
        "names",
        f"PREFIX ex: <{args.namespace}> SELECT DISTINCT ?s ?given ?own ?rel ?parent ?family "
        f"WHERE {{ VALUES ?given {{ {values} }} GRAPH {graph} {{ "
        "?s ex:name ?given . OPTIONAL { ?s ex:familyName ?own } "
        "OPTIONAL { VALUES ?rel { ex:father ex:mother ex:parent } "
        "?s ?rel ?parent . ?parent ex:familyName ?family } } } ORDER BY ?s ?given ?rel ?parent",
    )
    candidates = sorted({row[0] for row in rows})
    direct, relatives = {}, {}
    for person, given, own, rel, parent, family in rows:
        matched = [[person, f"<{args.namespace}name>", given]]
        others = words - {folded(json.loads(given))}
        if own:
            if folded(json.loads(own)) in others:
                direct[person] = matched + [
                    [person, f"<{args.namespace}familyName>", own]
                ]
        elif family and folded(json.loads(family)) in others:
            relatives[person] = matched + [
                [person, rel, parent],
                [parent, f"<{args.namespace}familyName>", family],
            ]
    possible = direct or relatives
    info = {"candidates": candidates, "matching": sorted(possible)}
    if len(possible) != 1:
        return None, dict(info, basis="unresolved", evidence=[])
    person, evidence = next(iter(possible.items()))
    return person, dict(
        info, basis="direct" if direct else "parent_hint", evidence=evidence
    )


def resolve_path(offered, requested, unique_suffix):
    key = tuple(requested)
    if key in offered:
        return key
    if not key or not unique_suffix:
        return None
    matches = [path for path in offered if path[-len(key) :] == key]
    return matches[0] if len(matches) == 1 else None


def search(args, work):
    steps = []
    version = args.version

    def select(name, text):
        nonlocal version
        file = work / (name + ".rq")
        file.write_text(text + "\n")
        cmd = [args.bin, "tx", args.db, "query"]
        if version is not None:
            cmd.extend(("--version", str(version)))
        start = time.monotonic()
        run = subprocess.run(cmd + [file], capture_output=True, text=True, check=True)
        obj = json.loads(run.stdout)
        if version is not None and version != obj["version"]:
            raise ValueError("snapshot changed")
        version = obj["version"]
        rows = obj["answer"]["Select"]["rows"]
        steps.append(
            {
                "name": name,
                "sparql": text,
                "rows": len(rows),
                "io": json.loads(run.stderr),
                "elapsed_ms": round(1000 * (time.monotonic() - start), 3),
            }
        )
        return rows

    def local(term):
        if not term.startswith("<" + args.namespace) or not term.endswith(">"):
            raise ValueError("outside the synthetic vocabulary")
        return term[len(args.namespace) + 1 : -1]

    tokens = re.findall(r"\w+", args.question)
    values = " ".join(json.dumps(t, ensure_ascii=False) for t in tokens)
    graph = f"<{args.graph}>"
    identity = None
    if args.family_hint:
        topic, identity = identify(select, args, graph, tokens)
        if not topic:
            return {
                "question": args.question,
                "version": version,
                "steps": steps,
                "identity": identity,
                "status": "unresolved",
                "triples": [],
                "answers": [],
            }
    else:
        matches = select(
            "link",
            f"SELECT DISTINCT ?s WHERE {{ VALUES ?token {{ {values} }} "
            f"GRAPH {graph} {{ ?s <{args.namespace}name> ?token }} }}",
        )
        if len(matches) != 1:
            raise ValueError("expected exactly one unambiguous name")
        topic = matches[0][0]
    rows = select(
        "paths",
        f"SELECT DISTINCT ?p ?q WHERE {{ GRAPH {graph} {{ "
        f"{topic} ?p ?mid . OPTIONAL {{ ?mid ?q ?end }} }} }} ORDER BY ?p ?q",
    )
    paths = {(p,) for p, _ in rows}
    paths.update((p, q) for p, q in rows if q)
    offered = {tuple(map(local, path)): path for path in sorted(paths)}
    start = time.monotonic()
    question = translate(args.gguf, args.question) if args.translate else args.question
    output = choose(args.gguf, question, list(offered))
    planner_ms = round(1000 * (time.monotonic() - start), 3)
    result = {
        "question": args.question,
        "planner_question": question,
        "version": version,
        "topic": topic,
        "identity": identity,
        "steps": steps,
        "available_paths": list(offered),
        "model_output": output,
        "planner_ms": planner_ms,
        "triples": [],
        "answers": [],
    }
    try:
        path = json.loads(output)
    except json.JSONDecodeError:
        path = None
    if not isinstance(path, list) or not all(isinstance(p, str) for p in path):
        return dict(result, status="invalid")
    if not path:
        return dict(result, status="abstain")
    resolved = resolve_path(offered, path, args.unique_suffix)
    if resolved is None:
        return dict(result, status="invalid")
    result["resolved_path"] = resolved
    result["completed_suffix"] = tuple(path) != resolved
    predicates = offered[resolved]
    nodes = [topic] + [f"?x{i}" for i in range(len(predicates))]
    body = " ".join(
        f"{nodes[i]} {p} {nodes[i + 1]} ." for i, p in enumerate(predicates)
    )
    found = select(
        "fetch",
        f"SELECT DISTINCT {' '.join(nodes[1:])} WHERE {{ GRAPH {graph} {{ {body} }} }}",
    )
    triples = set()
    for row in found:
        for i, p in enumerate(predicates):
            edge = (topic if not i else row[i - 1], p, row[i])
            if edge not in triples:
                triples.add(edge)
                result["triples"].append(edge)
    result["answers"] = sorted({r[-1] for r in found})
    return dict(result, status="found" if found else "empty")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("db", type=Path)
    parser.add_argument("gguf", type=Path)
    parser.add_argument("question")
    parser.add_argument("--version", type=int)
    parser.add_argument(
        "--unique-suffix",
        action="store_true",
        help="Complete a partial path when only one available path ends with it",
    )
    parser.add_argument(
        "--family-hint",
        action="store_true",
        help="Try a parent's surname if a direct match is unavailable",
    )
    parser.add_argument(
        "--translate",
        action="store_true",
        help="Translate Hungarian to English locally",
    )
    parser.add_argument("--bin", type=Path, default=Path("target/release/s3graph"))
    parser.add_argument("--namespace", default="https://example.org/")
    parser.add_argument("--graph", default="https://example.org/people")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(search(args, Path(temp)), ensure_ascii=False, indent=2))
