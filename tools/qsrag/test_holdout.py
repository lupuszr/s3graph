"""Synthetic checks for the holdout protocol. No checkpoints or encoders required."""

import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import pyarrow as pa
import pyarrow.parquet as pq
from holdout import digest, split
from holdout_report import paired


class Holdout(unittest.TestCase):
    def test_split_excludes_question_and_graph_leakage_before_scoring(self):
        def row(key, question, topic, graph):
            return {
                "id": key,
                "question": question,
                "q_entity": [topic],
                "graph": graph,
                "a_entity": [],
            }

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            out = root / "result"
            out.mkdir()
            (root / "weights.json").write_text("{}")
            for name in ["train", "test"]:
                record = {
                    "id": name,
                    "question": f"Who is {name}?",
                    "topics": [name],
                    "graph": [[name, "a b", "C"]],
                }
                (root / f"{name}.jsonl").write_text(json.dumps(record) + "\n")
            graph = [["A", "p", "X"]]
            pq.write_table(
                pa.Table.from_pylist(
                    [
                        row("test", "different", "A", graph),
                        row("duplicate", "WHO IS    TRAIN!", "A", graph),
                        row("seen-topic", "topic", "test", graph),
                        row("seen-graph", "graph", "C", [["train", "a.b", "C"]]),
                        row("new", "new", "A", graph),
                    ]
                ),
                root / "first",
            )
            pq.write_table(
                pa.Table.from_pylist(
                    [
                        row("duplicate-text", "New?", "B", graph),
                        row("large", "large", "B", graph * 1501),
                        row("excluded", "excluded", "B", graph * 3001),
                    ]
                ),
                root / "second",
            )
            hashes = {name: digest(root / name) for name in ["first", "second"]}
            with patch("holdout.SHARDS", hashes):
                split(root, root, out)
            self.assertEqual(
                json.loads((out / "strict.json").read_text()),
                {"small": ["new"], "large": ["large"]},
            )
            plan = json.loads((out / "plan.json").read_text())
            self.assertEqual(
                plan["groups"]["small"]["ids"], ["seen-topic", "seen-graph", "new"]
            )
            self.assertEqual(plan["id_overlap"], 1)
            self.assertEqual(plan["text_overlap"], 2)
            self.assertEqual(plan["above_3000"], 1)
            self.assertEqual(plan["groups"]["large"]["triples"], 1)

    def test_bootstrap_keeps_questions_on_the_same_graph_together(self):
        rows = [
            {"graph": "g", "triples": 0, "paths": 1},
            {"graph": "g", "triples": 1, "paths": 0},
        ]
        stats = paired(rows, lambda r, m: r[m])
        self.assertEqual(
            stats, {"gain": 0, "better": 1, "worse": 1, "interval": [0, 0]}
        )


if __name__ == "__main__":
    unittest.main()
