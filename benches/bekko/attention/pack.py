"""Build a portable training-only archive from checked Rust exports."""
import argparse
import gzip
import hashlib
import tarfile
from pathlib import Path

from data import Scenes


def pack(data, out):
    here = Path(__file__).resolve().parent
    scenes = Scenes(data)
    files = [(here / f, f) for f in ("README.md", "model.py", "train.py", "data.py", "test_attention.py")]
    for f in ["manifest.json", *(s["file"] for s in scenes.meta["shards"])]:
        files.append((data / f, "data/" + f))
    with out.open("xb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb",
                                              compresslevel=5, mtime=0) as stream:
        with tarfile.open(fileobj=stream, mode="w|", format=tarfile.USTAR_FORMAT) as archive:
            for src, rel in files:
                entry = tarfile.TarInfo("s3graph-attention/" + rel)
                entry.size = src.stat().st_size
                entry.mode = 0o600
                with src.open("rb") as f:
                    archive.addfile(entry, f)
    digest = hashlib.sha256()
    with out.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(block)
    checksum = digest.hexdigest() + "  " + out.name + "\n"
    out.with_name(out.name + ".sha256").write_text(checksum)
    print(checksum, end="")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    pack(args.data, args.out)
