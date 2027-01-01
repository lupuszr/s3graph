"""Check the synthetic experiment without a model download."""

import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from household_search import identify, resolve_path, search

NS = "https://example.org/"
FIXTURES = Path(__file__).resolve().parents[2] / "evidence" / "qsrag" / "households"


class Households(unittest.TestCase):
    def test_name(self):
        args = SimpleNamespace(namespace=NS)
        relative = ["<urn:a>", '"Ali"', None, "<urn:mother>", "<urn:m>", '"Smith"']
        direct = ["<urn:b>", '"Ali"', '"Smith"', None, None, None]
        other = ["<urn:c>", '"Ali"', None, "<urn:parent>", "<urn:d>", '"Smith"']

        def link(rows, surname="SMITH"):
            return identify(lambda *_: rows, args, "<urn:g>", [surname, "Ali"])

        self.assertEqual(link([relative])[1]["basis"], "parent_hint")
        self.assertEqual(link([relative, direct])[0], "<urn:b>")
        self.assertIsNone(link([relative, other])[0])
        self.assertIsNone(link([relative], "Jones")[0])
        self.assertIsNone(link([[*relative[:2], '"Jones"', *relative[3:]]])[0])

    def test_unique_suffix(self):
        single = [("household", "location")]
        self.assertIsNone(resolve_path(single, ["location"], False))
        self.assertEqual(resolve_path(single, ["location"], True), single[0])
        self.assertIsNone(
            resolve_path(single + [("work", "location")], ["location"], True)
        )
        self.assertIsNone(resolve_path(single, [], True))
        self.assertEqual(
            resolve_path(single + [("location",)], ["location"], True), ("location",)
        )

    def test_snapshot_and_evidence(self):
        # Replay the model's recorded choice. All graph reads still use the actual Rust CLI.
        import os

        if "HOUSEHOLD_DB" not in os.environ:
            self.skipTest("set HOUSEHOLD_DB to the six-snapshot fixture")
        db = Path(os.environ["HOUSEHOLD_DB"])
        for name in ("original", "swapped", "both", "other", "incomplete"):
            ref = json.loads((FIXTURES / f"resolved-{name}.json").read_text())
            args = SimpleNamespace(
                namespace=NS,
                graph=NS + "people",
                version=ref["version"],
                question=ref["question"],
                bin=Path("target/release/s3graph"),
                db=db,
                gguf=None,
                translate=False,
                family_hint=True,
                unique_suffix=True,
            )
            with (
                self.subTest(case=name),
                tempfile.TemporaryDirectory() as tmp,
                patch(
                    "household_search.choose", return_value=ref.get("model_output")
                ) as choose,
            ):
                observed = search(args, Path(tmp))
                self.assertEqual(choose.call_count, int("model_output" in ref))
                for k in (
                    "version",
                    "identity",
                    "answers",
                    "triples",
                    "available_paths",
                    "status",
                ):
                    self.assertEqual(
                        json.loads(json.dumps(observed.get(k))), ref.get(k)
                    )
                if choose.called:
                    self.assertNotIn("Switzerland", str(choose.call_args))
                    self.assertNotIn("Serbia", str(choose.call_args))


if __name__ == "__main__":
    unittest.main()
