"""Small analytic tests for the shortest-path supervision."""

import unittest

from model import shortest_paths


class Paths(unittest.TestCase):
    def test_diamond(self):
        edges = [
            ("a", "r", "b"),
            ("c", "r", "a"),
            ("b", "p", "z"),
            ("z", "p", "c"),
            ("a", "p", "a"),
            ("b", "s", "a"),
            ("x", "r", "c"),
        ]
        self.assertEqual(shortest_paths(edges, ["a"], ["z"]), {0, 1, 2, 3, 5})
        self.assertFalse(shortest_paths(edges, ["a"], ["a", "missing"]))
        self.assertEqual(shortest_paths(edges, ["b", "c"], ["z"]), {2, 3})
        self.assertEqual(shortest_paths(edges, ["a"], ["b", "x"]), {0, 1, 5, 6})


if __name__ == "__main__":
    unittest.main()
