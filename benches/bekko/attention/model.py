"""One independent cursor policy per action. Training only needs PyTorch."""
import hashlib
import math
import struct

import numpy as np
import torch
from torch import nn
from torch.nn import functional as F

WIDTH, D, MEMORY, HEADS, DEPTH = 816, 256, 128, 8, 4
ACTIONS = {"follow": 5, "verify": 0}


class Block(nn.Module):
    def __init__(self):
        super().__init__()
        self.norm1 = nn.LayerNorm(D)
        self.qkv = nn.Linear(D, 3 * D)
        self.out = nn.Linear(D, D)
        self.norm2 = nn.LayerNorm(D)
        self.up = nn.Linear(D, 2 * D)
        self.down = nn.Linear(2 * D, D)
        self.drop = nn.Dropout(0.1)

    def forward(self, x, visible):
        b, n, _ = x.shape
        q, k, v = self.qkv(self.norm1(x)).view(b, n, 3, HEADS, D // HEADS).permute(2, 0, 3, 1, 4)
        # Explicit attention also works without FlashAttention on Volta.
        logits = (q @ k.transpose(-1, -2)).float() / math.sqrt(D // HEADS)
        probs = logits.masked_fill(~visible[:, None, None, :], -torch.inf).softmax(-1)
        values = (probs.to(v.dtype) @ v).transpose(1, 2).reshape(b, n, D)
        x = x + self.drop(self.out(values))
        return x + self.drop(self.down(F.relu(self.up(self.norm2(x)))))


class Policy(nn.Module):
    """History tokens precede the question. They enter attention through a recurrent state."""
    def __init__(self):
        super().__init__()
        self.project = nn.Linear(WIDTH, D)
        self.recur = nn.Linear(D + MEMORY, MEMORY)
        self.history = nn.Linear(MEMORY, D, bias=False)
        self.blocks = nn.ModuleList(Block() for _ in range(DEPTH))
        self.norm = nn.LayerNorm(D)
        self.score = nn.Linear(D, 1)

    def forward(self, tokens, history, valid):
        # The collator left-aligns the question after right-aligned history.
        x = self.project(torch.cat((tokens[..., :768] * 8, tokens[..., 768:]), dim=-1))
        n = history.size(1)
        h = x.new_zeros(x.size(0), MEMORY)
        for i in range(n):
            step = self.recur(torch.cat((x[:, i], h), dim=1)).tanh()
            h = torch.where(history[:, i, None], step, h)
        x = x[:, n:]
        x = torch.cat((x[:, :1] + self.history(h)[:, None], x[:, 1:]), dim=1)
        for block in self.blocks:
            x = block(x, valid)
        return self.score(self.norm(x)).squeeze(-1).float()

    def export(self, path, encoder, action, margin):
        name = encoder.encode()
        if not (0 < len(name) <= 4096 and math.isfinite(margin) and 0 <= margin <= 2):
            raise ValueError("invalid encoder or threshold")
        payload = bytearray(struct.pack("<8sBHf", b"S3ATTN01", ACTIONS[action], len(name), margin))
        payload.extend(name)
        for parameter in self.parameters():
            array = parameter.detach().cpu().numpy().astype("<f4", copy=False)
            if not np.isfinite(array).all() or np.max(np.abs(array)) > 100:
                raise ValueError("invalid weights")
            payload.extend(array.tobytes())
        payload.extend(hashlib.sha256(payload).digest())
        tmp = path.with_suffix(".partial")
        tmp.write_bytes(payload)
        tmp.replace(path)


def loss(scores, eligible, gains, weights):
    """Fit measured advantages, including a zero-gain option to defer to the planner."""
    scores = scores.masked_fill(~eligible, 0)
    mse = (scores - gains).square().masked_fill(~eligible, 0).sum(-1) / eligible.sum(-1)
    # A row is a choice among actions of ONE type plus delegation.
    predicted = F.pad(scores.masked_fill(~eligible, -100), (1, 0))
    target = F.pad(gains.masked_fill(~eligible, -100), (1, 0))
    ranking = F.cross_entropy(predicted / 0.1, (target / 0.1).softmax(-1), reduction="none")
    return ((mse + 0.05 * ranking) * weights).mean()
