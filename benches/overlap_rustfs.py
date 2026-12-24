"""Replay the same overlap history against a disposable HTTPS RustFS instance.

Requires boto3 and openssl. Only the freshly launched loopback bucket is used.
The Rust worker verifies the endpoint independently. No ambient AWS setup.
"""
import argparse
import contextlib
import gzip
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import ssl
import subprocess
import tempfile
import time

import boto3
from botocore.config import Config

import run_overlap


@contextlib.contextmanager
def server(binary, base):
    for name in list(os.environ):
        if name.startswith(("AWS_", "RFC226_", "RUSTFS_", "S3GRAPH_RUSTFS")):
            del os.environ[name]
    tls = base / "tls"
    tls.mkdir()
    data = base / "data"
    data.mkdir()

    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, cwd=base,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    openssl("req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=Temporary CA", "-keyout", "ca.key", "-out", "ca.crt")
    openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=127.0.0.1",
            "-keyout", "tls/rustfs_key.pem", "-out", "cert.csr")
    (base / "ext").write_text("subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n")
    openssl("x509", "-req", "-in", "cert.csr", "-CA", "ca.crt", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "1", "-out", "tls/rustfs_cert.pem", "-extfile", "ext")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    if port < 1024 or port == 9000:
        raise RuntimeError("unexpected port")
    addr = f"127.0.0.1:{port}"
    url = "https://" + addr
    bucket = "overlap-" + secrets.token_hex(10)
    access, secret = secrets.token_hex(9), secrets.token_hex(24)
    ca = str(base / "ca.crt")
    env = dict(PATH=os.environ["PATH"], HOME=str(base), RUSTFS_ACCESS_KEY=access,
               RUSTFS_SECRET_KEY=secret, RUSTFS_CONSOLE_ENABLE="false",
               RUSTFS_REGION="us-east-1", RUSTFS_TLS_PATH=str(tls))
    os.environ.update(AWS_ACCESS_KEY_ID=access, AWS_SECRET_ACCESS_KEY=secret,
                      AWS_ENDPOINT_URL_S3=url, AWS_DEFAULT_REGION="us-east-1",
                      AWS_CA_BUNDLE=ca, RFC226_BUCKET=bucket, S3GRAPH_RUSTFS="1",
                      AWS_EC2_METADATA_DISABLED="true", AWS_CONFIG_FILE=os.devnull,
                      AWS_SHARED_CREDENTIALS_FILE=os.devnull, NO_PROXY="127.0.0.1,localhost")
    with (base / "server.log").open("wb") as log:
        p = subprocess.Popen([binary, "server", "--address", addr, data],
                             env=env, cwd=base, stdout=log, stderr=log)
        try:
            ctx = ssl.create_default_context(cafile=ca)
            for _ in range(150):
                if p.poll() is not None:
                    raise RuntimeError("RustFS exited")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=1) as sock:
                        with ctx.wrap_socket(sock, server_hostname="127.0.0.1"):
                            break
                except OSError:
                    time.sleep(.15)
            else:
                raise RuntimeError("RustFS timed out")
            # Each trial gets new credentials. Never reuse the previous session.
            client = boto3.Session().client(
                "s3", endpoint_url=url, verify=ca,
                config=Config(proxies={}, s3={"addressing_style": "path"}))
            client.create_bucket(Bucket=bucket)
            try:
                yield client, bucket
            finally:
                client.delete_bucket(Bucket=bucket)
        finally:
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()


@contextlib.contextmanager
def trial_prefix(client, bucket):
    nonce = secrets.token_hex(16)
    prefix = "bench/rfc226/" + nonce + "/s3graph/"

    def inventory():
        pages = client.get_paginator("list_objects_v2").paginate(Bucket=bucket, Prefix=prefix)
        return [row["Key"] for page in pages for row in page.get("Contents", [])]

    if inventory():
        raise RuntimeError("nonempty trial prefix")
    cleanup = {}
    try:
        yield nonce, prefix, cleanup
    finally:
        keys = inventory()
        if not all(k.startswith(prefix) for k in keys):
            raise ValueError("out-of-scope key")
        for i in range(0, len(keys), 1000):
            reply = client.delete_objects(Bucket=bucket, Delete={
                "Objects": [{"Key": k} for k in keys[i:i + 1000]]})
            if reply.get("Errors"):
                raise RuntimeError("RustFS cleanup failed")
        if inventory():
            raise RuntimeError("trial prefix still populated")
        cleanup.update(cleaned=len(keys), remaining=0)


def trial(client, bucket, inputs, method, expected):
    with trial_prefix(client, bucket) as (nonce, _, cleanup):
        result = run_overlap.run("rustfs-replay", nonce, inputs, method)
        view, = run_overlap.run("rustfs-verify", nonce)["samples"]
        if (view["rows"], view["digest"]) != (expected["rows"], expected["digest"]):
            raise ValueError("RDF answer changed")
    return dict(method=method, after=view, **cleanup, **result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("copy", type=Path)
    parser.add_argument("rustfs", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    os.umask(0o077)
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve()
    run_overlap.EXE = target / "release/examples/overlap"
    with tempfile.TemporaryDirectory(dir=args.copy) as tmp, gzip.open(args.output, "xt") as out:
        base = Path(tmp).resolve()
        shutil.copytree(args.copy / "orig", base / "reference")
        expected = run_overlap.view(base / "reference")
        with server(args.rustfs.resolve(), base) as (s3, name):
            methods = ["segment", "exact", "indexed"]
            for count in range(args.rounds):
                for strategy in methods:
                    row = trial(s3, name, args.copy / "inputs", strategy, expected)
                    out.write(json.dumps(dict(run=count, **row), separators=(",", ":")) + "\n")
                    out.flush()
                    print(count, strategy, round(sum(r["us"] for r in row["samples"]) / 1000, 1),
                          "ms, cleaned", row["cleaned"], "verified empty", flush=True)
                methods = methods[1:] + methods[:1]
