"""Optional local answer check on all two-hop, single-target cases of a paired run."""

import argparse
import json
import subprocess
from collections import defaultdict
from pathlib import Path


def distance(row):
    graph = defaultdict(list)
    for h, _, t in row["graph"]:
        graph[h].append(t)
        graph[t].append(h)
    queue = list(row["topics"])
    depth = dict.fromkeys(queue, 0)
    for u in queue:
        for v in graph[u]:
            if v not in depth:
                depth[v] = depth[u] + 1
                queue.append(v)
    return min((depth[t] for t in row["answers"] if t in depth), default=None)


def read(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def answer(model, row, ids):
    data = {
        "question": row["question"],
        "topics": row["topics"],
        "triples": [row["graph"][i] for i in ids],
    }
    prompt = (
        "<|im_start|>user\nAnswer the question using only the supplied graph. "
        "Follow the relations from the topic. Copy one exact answer entity label from "
        "the triples. If unsupported, reply UNKNOWN. Output only the label or UNKNOWN.\n"
        + json.dumps(data, ensure_ascii=False)
        + "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
    )
    output = subprocess.run(
        [
            "llama-completion",
            "-m",
            model,
            "--temp",
            "0",
            "-n",
            "48",
            "-c",
            "2048",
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
    if "truncating input" in output.stderr or "context shift" in output.stderr:
        raise ValueError("context overflow")
    return output.stdout.strip().removesuffix("[end of text]").strip()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("paired", type=Path)
    parser.add_argument("gguf", type=Path)
    args = parser.parse_args()
    rankings = {m: read(args.paired / f"{m}-0.jsonl") for m in ("triples", "paths")}
    for i, row in enumerate(read(args.directory / "test.jsonl")):
        if len(set(row["answers"])) != 1 or distance(row) != 2:
            continue
        target = row["answers"][0]
        case = {"id": row["id"]}
        for mode, results in rankings.items():
            result = results[i]
            if result["id"] != row["id"]:
                raise ValueError("question mismatch")
            ids = result["small"]
            text = answer(args.gguf, row, ids)
            exact = " ".join(text.casefold().split()) == " ".join(
                target.casefold().split()
            )
            supported = (
                distance(dict(row, graph=[row["graph"][j] for j in ids])) is not None
            )
            status = (
                "exact"
                if exact
                else ("unknown" if text.upper() == "UNKNOWN" else "wrong")
            )
            case[mode] = {"output": text, "status": status, "connected": supported}
        print(json.dumps(case), flush=True)


if __name__ == "__main__":
    main()
