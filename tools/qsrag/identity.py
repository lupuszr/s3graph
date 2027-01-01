"""Identify the exact local single-file Qwen3 encoder and input recipe."""

import hashlib
import json


def metadata(path):
    digest = hashlib.sha256()
    for name in ("config.json", "tokenizer.json", "tokenizer_config.json", "model.safetensors"):
        content = hashlib.sha256()
        with (path / name).open("rb") as source:
            for block in iter(lambda: source.read(1 << 20), b""):
                content.update(block)
        digest.update(content.digest())
    return {
        "model": "qwen3:last-token:128:l2:" + digest.hexdigest(),
        "dimensions": json.loads((path / "config.json").read_text())["hidden_size"],
    }
