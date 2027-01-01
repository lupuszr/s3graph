#!/usr/bin/env python3
"""LocalModel adapter for an operator-supplied Qwen3-Embedding directory."""

import json
import os
import sys
from pathlib import Path

from identity import metadata


def main():
    model = Path(os.environ["QSRAG_ENCODER"])
    texts = json.load(sys.stdin)
    result = metadata(model)
    vectors = {}
    if texts:
        from encode import encode

        start = 0
        for rows in encode(model, texts, 64, os.getenv("QSRAG_DEVICE", "cpu")):
            vectors.update(zip(texts[start : start + len(rows)], rows.tolist()))
            start += len(rows)
    json.dump(dict(**result, vectors=vectors), sys.stdout, allow_nan=False)


if __name__ == "__main__":
    main()
