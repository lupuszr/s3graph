"""Read-only shards of complete legal menus. Split before learning any weights."""
import hashlib
import json
import mmap
import struct
from array import array

import numpy as np
import torch

from model import WIDTH, ACTIONS

HEADER = struct.Struct("<32sBBBB")
LABEL = np.dtype([("op", "u1"), ("f1", "<f4"), ("reward", "<f4")])


class Scenes:
    def __init__(self, path):
        manifest = (path / "manifest.json").read_bytes()
        self.digest = hashlib.sha256(manifest).hexdigest()
        self.meta = meta = json.loads(manifest)
        if meta["format"] != "S3SCENE1" or meta["width"] != WIDTH or not meta["encoder"]:
            raise ValueError("unsupported scene format")
        self.maps = []
        self.index = {(a, v): array("Q") for a in ACTIONS for v in (False, True)}
        self.stats = {k: dict(real=0, synthetic=0, labels=0, changes_f1=0, improves_f1=0,
                              positive=0, improves_state=0) for k in self.index}
        # The outer calibration split already uses the first word of this digest.
        groups = [set(), set()]
        count = 0
        for j, shard in enumerate(meta["shards"]):
            name = f"states-{j:05}.bin"
            if name != shard["file"]:
                raise ValueError("invalid shard name")
            with (path / name).open("rb") as f:
                data = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
            self.maps.append(data)
            if data[:8] != b"S3SCENE1" or hashlib.sha256(data).hexdigest() != shard["sha256"]:
                raise ValueError(f"corrupt shard {name}")
            offset = 8
            while offset < len(data):
                if offset + HEADER.size > len(data):
                    raise ValueError("partial scene header")
                group, h, n, m, synthetic = HEADER.unpack_from(data, offset)
                pos = offset + HEADER.size
                start = pos + LABEL.itemsize * m
                end = start + n * WIDTH * 4
                if (not (0 < m <= 16 and h < 12 and h + m + 2 <= n <= 48)
                        or synthetic > 1 or end > len(data) or end >= 2**32):
                    raise ValueError("invalid scene bounds")
                rows = np.frombuffer(data, LABEL, m, pos)
                x = np.frombuffer(data, "<f4", n * WIDTH, start).reshape(n, WIDTH)
                if (np.any(rows["op"] > 5) or not np.isfinite(x).all()
                        or not (np.abs(rows["f1"]) <= 1).all()
                        or not (np.abs(rows["reward"]) <= 2).all()
                        or not (x[-m:, 799:805].argmax(1) == rows["op"]).all()
                        or not (x[-m:, 799:805].sum(1) == 1).all()):
                    raise ValueError("invalid observation or labels")
                if int.from_bytes(group[:4], "big") % 5 == 0:
                    raise ValueError("calibration root in fit data")
                valid = int.from_bytes(group[4:8], "little") % 5 == 0
                groups[valid].add(group)
                for action, op in ACTIONS.items():
                    choices = rows[rows["op"] == op]
                    if len(choices):
                        key = (action, valid)
                        self.index[key].append((j << 32) | offset)
                        s = self.stats[key]
                        s["synthetic" if synthetic else "real"] += 1
                        s["labels"] += len(choices)
                        s["changes_f1"] += int(np.count_nonzero(choices["f1"]))
                        s["improves_f1"] += int((choices["f1"] > 0).sum())
                        s["positive"] += int((choices["reward"] > 0).sum())
                        s["improves_state"] += int((choices["f1"] > 0).any())
                count += 1
                offset = end
            if count != shard["end"]:
                raise ValueError("shard record count mismatch")
        self.roots = [len(g) for g in groups]
        if count != meta["states"] or not count or not all(self.roots) or groups[0] & groups[1]:
            raise ValueError("invalid state count or root split")
        for a in ACTIONS:
            if sum(self.stats[a, v]["labels"] for v in (True, False)) != meta[a]:
                raise ValueError("label count mismatch")

    def split(self, action, valid):
        return Split(self, action, valid)


class Split:
    def __init__(self, scenes, action, valid):
        self.scenes = scenes
        self.op = ACTIONS[action]
        self.index = scenes.index[action, valid]
        s = scenes.stats[action, valid]
        if not self.index:
            raise ValueError("empty action split")
        # Give original and generated questions equal mass if both are present.
        self.weights = [len(self.index) / (2 * s[k]) if s["real"] and s["synthetic"] else 1.
                        for k in ("real", "synthetic")]

    def __len__(self):
        return len(self.index)

    def __getitem__(self, i):
        entry = self.index[i]
        buf = self.scenes.maps[entry >> 32]
        pos = entry & 0xffffffff
        _, h, n, m, synthetic = HEADER.unpack_from(buf, pos)
        pos += HEADER.size
        labels = np.frombuffer(buf, LABEL, m, pos)
        x = np.frombuffer(buf, "<f4", n * WIDTH, pos + m * LABEL.itemsize).reshape(n, WIDTH)
        return x, h, labels["op"] == self.op, labels["reward"], self.weights[synthetic], labels["f1"]


def collate(rows):
    b = len(rows)
    steps = max(r[1] for r in rows)
    live = max(len(r[0]) - r[1] for r in rows)
    x = np.zeros((b, steps + live, WIDTH), np.float32)
    history = np.zeros((b, steps), bool)
    valid = np.zeros((b, live), bool)
    eligible = np.zeros_like(valid)
    gains = np.zeros((b, live), np.float32)
    f1 = np.zeros_like(gains)
    weights = np.empty(b, np.float32)
    for i, (tokens, h, acts, rewards, w, changes) in enumerate(rows):
        k = len(tokens) - h
        x[i, steps - h:steps + k] = tokens
        history[i, steps - h:] = True
        valid[i, :k] = True
        eligible[i, k-len(acts):k] = acts
        gains[i, k-len(acts):k] = rewards
        f1[i, k-len(acts):k] = changes
        weights[i] = w
    return tuple(torch.from_numpy(v) for v in (x, history, valid, eligible, gains, weights, f1))
