#!/usr/bin/env python3
"""Encode one snapshot request. Save the returned vectors for counterfactuals."""

import json
import os
import shutil
import sys
from pathlib import Path
from tempfile import NamedTemporaryFile

from identity import metadata


def main():
    model = Path(os.environ["QSRAG_ENCODER"])
    meta = metadata(model)
    texts = sorted(set(json.load(sys.stdin)), key=lambda t: (len(t), t))
    if not texts:
        print(json.dumps(dict(**meta, vectors={})))
        return

    import orjson
    from encode import encode

    target = Path(os.environ["QSRAG_SAVE_VECTORS"])
    device = os.getenv("QSRAG_DEVICE", "cpu")
    with NamedTemporaryFile(dir=target.parent) as dst:
        dst.write(orjson.dumps(meta)[:-1] + b',"vectors":{')
        count = 0
        for matrix in encode(model, texts, 96, device):
            for vector in matrix.numpy():
                if count:
                    dst.write(b",")
                dst.write(orjson.dumps(texts[count]) + b":")
                dst.write(orjson.dumps(vector, option=orjson.OPT_SERIALIZE_NUMPY))
                count += 1
        if count != len(texts):
            raise ValueError("incomplete encoder output")
        dst.write(b"}}")
        dst.flush()
        os.link(dst.name, target)
        dst.seek(0)
        shutil.copyfileobj(dst, sys.stdout.buffer)


if __name__ == "__main__":
    main()
