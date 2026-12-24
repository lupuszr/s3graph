"""Run the streaming comparison against a private, loopback-only S3 prefix."""
import argparse
import hashlib
import os
from pathlib import Path
import secrets
import subprocess
import sys
from urllib.parse import urlsplit

import boto3
from botocore.config import Config


def run():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("args", nargs=argparse.REMAINDER)
    opts = parser.parse_args()
    url = os.environ["AWS_ENDPOINT_URL_S3"]
    parsed = urlsplit(url)
    if not (parsed.port and parsed.port > 1024 and url == f"https://127.0.0.1:{parsed.port}"):
        raise ValueError("only local HTTPS S3 is supported")
    bucket = os.environ["RFC226_BUCKET"]
    client = boto3.client("s3", endpoint_url=url, verify=os.environ["AWS_CA_BUNDLE"],
                          config=Config(proxies={}, s3={"addressing_style": "path"}))
    if client.get_bucket_versioning(Bucket=bucket).get("Status"):
        raise ValueError("requires a bucket without versioning")
    prefix = f"bench/hg-{secrets.token_hex(16)}/"
    def check_empty():
        if client.list_objects_v2(Bucket=bucket, Prefix=prefix, MaxKeys=1).get("Contents"):
            raise RuntimeError("prefix is not empty")

    check_empty()
    owned = []
    try:
        root = Path("snapshot")
        for file in [root / "catalog.z", *sorted(root.glob("*.bin"))]:
            key = prefix + file.name
            data = file.read_bytes()
            owned.append(key)
            client.put_object(Bucket=bucket, Key=key, Body=data)
            body = client.get_object(Bucket=bucket, Key=key)["Body"].read()
            if hashlib.sha256(body).digest() != hashlib.sha256(data).digest():
                raise ValueError("upload mismatch")
        subprocess.run([sys.executable, str(Path(__file__).with_name("planner_matrix.py")),
                        opts.binary, opts.out, "--remote", "--series", "stream", *opts.args],
                       check=True, env=dict(os.environ, HG_PREFIX=prefix))
    finally:
        for key in owned:
            client.delete_object(Bucket=bucket, Key=key)
        check_empty()
        print("removed", len(owned), "staged objects, verified empty", flush=True)


if __name__ == "__main__":
    run()
