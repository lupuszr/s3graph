"""Training pipeline checks, all on CPU, with no optimizer steps."""
import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import numpy as np
import torch
from torch.utils.data import DataLoader

from data import Scenes, HEADER, LABEL, collate
from model import Policy, WIDTH, loss
from train import evaluate, train


def sample(directory, bad_root=False, bad_width=False):
    data = bytearray(b"S3SCENE1")
    for j, h in enumerate((0, 3, 1, 2)):
        group = bytes([0, 0, 0, int(not bad_root), j % 2]) + bytes(27)
        n = h + 5 + j
        data += HEADER.pack(group, h, n, 3, j // 2)
        data += np.array([(5, -.5, -.5), (0, .4, .39), (2, 0., 0.)], dtype=LABEL).tobytes()
        x = np.zeros((n, WIDTH), "<f4")
        x[-3, 804] = x[-2, 799] = x[-1, 801] = 1.
        x[:, 0] = np.arange(n)
        data += x.tobytes()
    name = "states-00000.bin"
    (directory / name).write_bytes(data)
    meta = dict(format="S3SCENE1", encoder="test", width=WIDTH + int(bad_width),
                states=4, follow=4, verify=4, shards=[
                    dict(file=name, end=4, sha256=hashlib.sha256(data).hexdigest())])
    (directory / "manifest.json").write_text(json.dumps(meta))


class Pipeline(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name)
        sample(self.path)
        torch.set_num_threads(2)
        torch.manual_seed(27)

    def test_split(self):
        s = Scenes(self.path)
        self.assertEqual(s.roots, [1, 1])
        self.assertEqual(len(s.split("verify", True)), 2)
        for split in (True, False):
            a = s.split("follow", split)
            self.assertEqual(list(a[0][2]), [True, False, False])
            self.assertEqual(list(s.split("verify", split)[0][2]), [False, True, False])
            self.assertEqual([a[i][4] for i in range(2)], [1., 1.])

    def test_preflight(self):
        with (self.path / "states-00000.bin").open("ab") as f:
            f.write(b"x")
        with self.assertRaisesRegex(ValueError, "corrupt"):
            Scenes(self.path)
        sample(self.path, bad_root=True)
        with self.assertRaisesRegex(ValueError, "calibration"):
            Scenes(self.path)
        sample(self.path, bad_width=True)
        with self.assertRaisesRegex(ValueError, "format"):
            Scenes(self.path)

    def test_prefix_and_padding(self):
        fit = Scenes(self.path).split("verify", True)
        net = Policy().eval()
        self.assertEqual(sum(p.numel() for p in net.parameters()), 2400385)
        padded = collate([fit[0], fit[1]])
        scores = net(*padded[:3])
        for i in (0, 1):
            single = net(*collate([fit[i]])[:3])[0]
            torch.testing.assert_close(scores[i, :len(single)], single, rtol=1e-4, atol=1e-5)
        copy = padded[4].clone()
        copy[~padded[3]] = 1e6
        torch.testing.assert_close(loss(scores, *padded[3:6]), loss(scores, padded[3], copy, padded[5]))

    def test_threshold_selection(self):
        s = Scenes(self.path)
        net = Policy().eval()
        with torch.no_grad():
            net.score.weight.zero_()
            net.score.bias.fill_(0.25)
        def results(action):
            rows = DataLoader(s.split(action, True), batch_size=2, collate_fn=collate)
            return evaluate(net, rows, "cpu")
        self.assertEqual(results("follow"), (0., 2., 0, 0.))
        gain, margin, k, delta = results("verify")
        self.assertAlmostEqual(gain, 0.39)
        self.assertAlmostEqual(delta, 0.4)
        self.assertEqual((margin, k), (.2, 2))

    @patch("torch.optim.AdamW.step", return_value=None)
    def test_checkpoint_and_resume_with_updates_disabled(self, mocked_step):
        # Exercise epoch I/O with synthetic records. All weights must stay identical.
        s = Scenes(self.path)
        args = SimpleNamespace(device="cpu", batch=2, epochs=1, seed=27, lr=1e-4,
                               out=self.path / "check", resume=False)
        torch.manual_seed(123)
        initial = Policy().state_dict()
        torch.manual_seed(123)
        train(s, "follow", args)
        args.resume = True
        args.epochs = 2
        train(s, "follow", args)
        self.assertEqual(mocked_step.call_count, 2)
        last = torch.load(args.out / "follow/last.pt", weights_only=True)
        self.assertEqual(last["epoch"], 2)
        for name, p in initial.items():
            self.assertTrue(torch.equal(p, last["model"][name]))
        args.lr *= 2
        with self.assertRaisesRegex(ValueError, "incompatible"):
            train(s, "follow", args)

    def test_export(self):
        net = Policy()
        path = self.path / "policy.s3att"
        net.export(path, "test", "follow", .1)
        data = path.read_bytes()
        self.assertEqual(data[:9], b"S3ATTN01\x05")
        self.assertEqual(hashlib.sha256(data[:-32]).digest(), data[-32:])
        with torch.no_grad():
            net.score.bias.fill_(float("nan"))
        with self.assertRaisesRegex(ValueError, "invalid weights"):
            net.export(path, "test", "verify", .1)
        self.assertEqual(data, path.read_bytes())


if __name__ == "__main__":
    unittest.main()
