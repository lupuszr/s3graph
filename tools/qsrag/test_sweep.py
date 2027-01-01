"""Check the compact full-split representation and scoring contracts."""

import io
import unittest

import torch
from evaluate import metrics
from full_graphs import Graph
from model import Retriever, prepare, shortest_paths
from sweep_eval import choose, measure
from sweep_report import in_graph_recall
from sweep_train import prepare_case


class SweepTests(unittest.TestCase):
    def setUp(self):
        self.row = {
            "id": "case",
            "question": "where?",
            "topics": ["a"],
            "answers": ["z", "x", "y"],
            "graph": [("a", "r", "b"), ("z", "s", "b"), ("a", "r", "c")],
        }
        self.ids = {
            t: i for i, t in enumerate(("a", "b", "c", "z", "r", "s", "where?"))
        }
        self.graph = Graph.build(self.row, self.ids)

    def test_missing_answers_preserve_denominator(self):
        g = self.graph
        positive = shortest_paths(
            self.row["graph"], self.row["topics"], self.row["answers"]
        )
        for selection in ([], [1], [0, 1], [0, 1, 2]):
            expected = metrics(self.row, positive, selection)
            actual = measure(g, selection)
            self.assertEqual(actual["connected"], expected["connected_recall"])
            self.assertEqual(actual["answer"], expected["answer_recall"])
            self.assertEqual(actual["path"], expected["path_recall"])
        self.assertEqual(measure(g, [0, 1])["connected"], 1 / 3)
        with self.assertRaises(ValueError):
            measure(g, [-1])
        with self.assertRaises(ValueError):
            measure(g, [0, 0])

    def test_empty_graph(self):
        g = Graph.build(dict(self.row, graph=[], topics=[]), self.ids)
        buffer = io.BytesIO()
        self.assertEqual(g.write(buffer)["counts"], [0, 0, 0, 0, 0, 3])
        self.assertEqual(measure(g, [])["answer"], 0)

    def test_training_equivalence(self):
        torch.manual_seed(42)
        table = torch.randn(len(self.ids), 12)
        original = prepare(self.row, self.ids)
        compact, y = prepare_case(self.graph)
        for x1, x2 in zip(original, compact):
            if isinstance(x1, int):
                self.assertEqual(x1, x2)
            else:
                torch.testing.assert_close(
                    x1, x2.long() if x1.dtype == torch.long else x2
                )
        self.assertEqual(y.tolist(), [1.0, 1.0, 0.0])
        model = Retriever(12, heads=2, width=4, dropout=0)

        def gradients(case, factored):
            model.zero_grad()
            logits = model(table, case, factored=factored)
            logits.sum().backward()
            return [logits.detach()] + [p.grad.clone() for p in model.parameters()]

        for a, b in zip(gradients(original, False), gradients(compact, True)):
            torch.testing.assert_close(a, b, atol=1e-5, rtol=1e-5)

    def test_available_endpoints_only(self):
        scores = measure(self.graph, [1])
        self.assertEqual(scores["answer"], 1 / 3)
        self.assertEqual(scores["connected"], 0)
        row = {
            "references": 3,
            "available": 1,
            "results": {"test": {"metrics": {"fixed": {"paths": scores}}}},
        }
        self.assertEqual(in_graph_recall(row, "test", "fixed", "paths"), 1)

    def test_validation_tie(self):
        def value(recall, connected):
            return {
                "scores": {
                    "fixed": {"paths": {"answer": recall}},
                    "small": {"paths": {"connected": connected}},
                }
            }

        candidates = {
            "A-2": value(0.7, 0.9),
            "B-8": value(0.8, 0.3),
            "B-4": value(0.8, 0.3),
            "C-2": value(0.8, 0.2),
        }
        self.assertEqual(choose(candidates), "B-4")


if __name__ == "__main__":
    unittest.main()
