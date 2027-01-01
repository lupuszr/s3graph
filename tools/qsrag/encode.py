"""Encode prepared strings locally. No network access or remote model code."""

import argparse
import json
import sys
import time
from pathlib import Path

import torch
from identity import metadata
from transformers import AutoTokenizer, Qwen3Model


@torch.inference_mode()
def encode(model_path, texts, batch_size, device):
    tokenizer = AutoTokenizer.from_pretrained(
        model_path, local_files_only=True, padding_side="right"
    )
    model = Qwen3Model.from_pretrained(
        model_path,
        local_files_only=True,
        dtype=torch.float32 if device == "cpu" else torch.bfloat16,
    )
    model = model.eval().to(device)
    for start in range(0, len(texts), batch_size):
        batch = tokenizer(
            texts[start : start + batch_size],
            max_length=128,
            truncation=True,
            padding=True,
            return_tensors="pt",
        )
        hidden = model(**batch.to(device), use_cache=False).last_hidden_state
        last = batch.attention_mask.sum(dim=1) - 1
        rows = torch.nn.functional.normalize(
            hidden[torch.arange(len(last), device=device), last].float(), dim=1
        ).cpu()
        if not torch.isfinite(rows).all() or (rows.norm(dim=1) < 0.99).any():
            raise ValueError("invalid encoder output")
        yield rows


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("model", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--device", default="cpu")
    parser.add_argument("--batch-size", type=int, default=64)
    args = parser.parse_args()
    if args.batch_size <= 0:
        parser.error("batch size must be positive")
    root = args.directory
    identity = metadata(args.model)
    texts = set()
    for split in ("train", "test"):
        for line in (root / (split + ".jsonl")).read_text().splitlines():
            row = json.loads(line)
            texts.add(row["question"])
            for h, r, t in row["graph"]:
                texts.update((h, r, t))
    texts = sorted(texts, key=lambda text: (len(text), text))
    print(len(texts), "unique texts", flush=True)
    start = time.monotonic()
    done = 0
    with (root / "vectors.tmp").open("wb") as out:
        for rows in encode(args.model, texts, args.batch_size, args.device):
            out.write(rows.numpy().astype("<f4", copy=False).tobytes())
            done += len(rows)
            if done % (args.batch_size * 20) == 0 or done == len(texts):
                print(done, round(time.monotonic() - start, 2), flush=True, file=sys.stderr)
    # Publish metadata last so a failed encoding cannot pair new texts with old rows.
    (root / "encoder.json").unlink(missing_ok=True)
    (root / "vectors.tmp").replace(root / "vectors.f32")
    (root / "texts.json").write_text(json.dumps(texts))
    (root / "encoder.json").write_text(json.dumps(identity))


if __name__ == "__main__":
    main()
