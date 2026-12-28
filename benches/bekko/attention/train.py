"""Offline training and parity checks. Only the explicit train command updates weights."""
import argparse
import json
import math
from pathlib import Path

import torch
from torch.utils.data import DataLoader

from data import Scenes, collate
from model import ACTIONS, Policy, loss

MARGINS = (0., .01, .02, .05, .1, .2, .5, 2.)


def batch_on(batch, device):
    return [v.to(device, non_blocking=True) for v in batch]


def forward(net, batch, amp):
    with torch.autocast("cuda", dtype=torch.float16, enabled=amp):
        return net(*batch[:3])


def decision(scores, eligible, gains):
    best, slot = scores.masked_fill(~eligible, -torch.inf).max(1)
    if not torch.isfinite(best).all():
        raise ValueError("non-finite prediction")
    return best.clamp(-2, 2), gains.gather(1, slot[:, None]).flatten(), slot


@torch.no_grad()
def evaluate(net, loader, device):
    """Held-out one-step advantage. Always include full delegation."""
    net.eval()
    thresholds = torch.tensor(MARGINS, device=device)
    sums = torch.zeros_like(thresholds)
    counts = torch.zeros_like(thresholds)
    f1 = torch.zeros_like(thresholds)
    for batch in loader:
        b = batch_on(batch, device)
        best, gain, slot = decision(forward(net, b, False), b[3], b[4])
        take = best[:, None] > thresholds
        counts += take.sum(0)
        changes = b[6].gather(1, slot[:, None]).flatten()
        f1 += (take * (changes * b[5])[:, None]).sum(0)
        sums += (take * (gain * b[5])[:, None]).sum(0)
    # Prefer a more conservative threshold on ties.
    size = len(loader.dataset)
    return max((total / size, margin, int(k), change / size)
               for total, margin, k, change in zip(sums.tolist(), MARGINS, counts.tolist(), f1.tolist()))


def smoke(scenes, action, out, device):
    valid = scenes.split(action, True)
    rows = [valid[i] for i in range(min(64, len(valid)))]
    first = max(rows, key=lambda r: (r[1] > 0, len(r[2]), r[1]))
    batch = batch_on(collate([first, min(rows, key=lambda r: r[1]), *rows[:4]]), device)
    net = Policy().to(device)
    scaler = torch.amp.GradScaler("cuda", enabled=device == "cuda", init_scale=128)
    value = loss(forward(net, batch, device == "cuda"), *batch[3:6])
    scaler.scale(value).backward()
    if not torch.isfinite(value) or any(p.grad is None or not torch.isfinite(p.grad).all()
                                       for p in net.parameters()):
        raise ValueError("failed gradient check")
    net.eval()
    with torch.no_grad():
        x, h, eligible, *_ = first
        scores = forward(net, batch_on(collate([first]), device), False)[0]
        padded = forward(net, batch, False)[0, :len(scores)]
        torch.testing.assert_close(scores, padded, rtol=2e-4, atol=2e-4)
    net.export(out / (action + ".s3att"), scenes.meta["encoder"], action, 0.)
    print(f"{action} smoke passed, {sum(p.numel() for p in net.parameters())} parameters")
    return dict(action=action, history=h, tokens=x.tolist(), moves=len(eligible),
                scores=scores[-len(eligible):].tolist())


def train(scenes, action, args):
    device = args.device
    amp = device == "cuda"
    fit = DataLoader(scenes.split(action, False), batch_size=args.batch, shuffle=True,
                     collate_fn=collate, pin_memory=amp)
    valid = DataLoader(scenes.split(action, True), batch_size=args.batch,
                       collate_fn=collate, pin_memory=amp)
    out = args.out / action
    out.mkdir(parents=True, exist_ok=args.resume)
    last = out / "last.pt"
    signature = dict(data=scenes.digest, action=action, seed=args.seed, batch=args.batch,
                     lr=args.lr, version=1, device=device, torch=str(torch.__version__))
    net = Policy().to(device)
    optimizer = torch.optim.AdamW(net.parameters(), lr=args.lr, weight_decay=.01)
    scaler = torch.amp.GradScaler("cuda", enabled=amp, init_scale=1024)
    best, start = -math.inf, 1
    if args.resume and last.exists():
        ckpt = torch.load(last, map_location="cpu", weights_only=True)
        if signature != ckpt["signature"]:
            raise ValueError("incompatible checkpoint configuration or training data")
        net.load_state_dict(ckpt["model"])
        optimizer.load_state_dict(ckpt["optimizer"])
        scaler.load_state_dict(ckpt["scaler"])
        best, start = ckpt["best"], ckpt["epoch"] + 1
        winner, margin = ckpt["best_model"], ckpt["margin"]
    for epoch in range(start, args.epochs + 1):
        torch.manual_seed(args.seed + epoch)
        net.train()
        total = torch.zeros((), device=device)
        for batch in fit:
            b = batch_on(batch, device)
            optimizer.zero_grad(set_to_none=True)
            value = loss(forward(net, b, amp), *b[3:6])
            scaler.scale(value).backward()
            scaler.unscale_(optimizer)
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            scaler.step(optimizer)
            scaler.update()
            total += value.detach() * len(b[0])
        if not torch.isfinite(total):
            raise ValueError("non-finite training loss")
        gain, threshold, selected, f1 = evaluate(net, valid, device)
        if gain > best:
            best, margin = gain, threshold
            winner = {k: v.detach().cpu().clone() for k, v in net.state_dict().items()}
        report = dict(action=action, epoch=epoch, loss=float(total) / len(fit.dataset),
                      validation_gain=gain, validation_f1_delta=f1, cost_saving=gain-f1,
                      selected=selected, margin=threshold, best_gain=best)
        print(json.dumps(report), flush=True)
        tmp = last.with_suffix(".partial")
        torch.save(dict(signature=signature, epoch=epoch, model=net.state_dict(),
                        optimizer=optimizer.state_dict(), scaler=scaler.state_dict(),
                        best=best, margin=margin, best_model=winner, metrics=report), tmp)
        tmp.replace(last)
        with (out / "metrics.jsonl").open("a") as f:
            print(json.dumps(report), file=f)
    net.load_state_dict(winner)
    net.export(out / "best.s3att", scenes.meta["encoder"], action, margin)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    commands = p.add_subparsers(dest="mode", required=True)
    for mode in ("inspect", "smoke", "train"):
        sub = commands.add_parser(mode)
        sub.add_argument("--data", required=True, type=Path)
        if mode == "inspect":
            continue
        sub.add_argument("--out", type=Path, required=True)
        sub.add_argument("--device", choices=["cuda", "cpu"], default="cuda")
        sub.add_argument("--seed", type=int, default=27)
        if mode == "train":
            sub.add_argument("--action", choices=[*ACTIONS, "both"], default="both")
            sub.add_argument("--epochs", type=int, default=10)
            sub.add_argument("--batch", type=int, default=64)
            sub.add_argument("--lr", type=float, default=1e-4)
            sub.add_argument("--resume", action="store_true")
    args = p.parse_args()
    torch.set_num_threads(4)
    scenes = Scenes(args.data)
    if args.mode == "inspect":
        print(json.dumps(dict(metadata=scenes.meta, manifest=scenes.digest, roots=scenes.roots,
                              splits={a: {k: scenes.stats[a, v] for k, v in
                                          (("fit", False), ("validation", True))}
                                      for a in ACTIONS}), indent=2))
        return
    if args.device == "cuda":
        if not torch.cuda.is_available():
            p.error("CUDA unavailable. Check the driver and PyTorch CUDA build.")
        print(torch.__version__, torch.version.cuda, torch.cuda.get_device_name(),
              torch.cuda.get_device_capability(), flush=True)
    if args.mode == "smoke":
        args.out.mkdir(parents=True)
        torch.manual_seed(args.seed)
        fixtures = [smoke(scenes, a, args.out, args.device) for a in ACTIONS]
        (args.out / "parity.json").write_text(json.dumps(fixtures, allow_nan=False))
    else:
        if min(args.batch, args.epochs) < 1 or not (0 < args.lr < 1):
            p.error("invalid training parameters")
        for action in ACTIONS if args.action == "both" else [args.action]:
            torch.manual_seed(args.seed + ACTIONS[action])
            train(scenes, action, args)


if __name__ == "__main__":
    main()
