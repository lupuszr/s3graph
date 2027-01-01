"""Check that the indirect test changes only the intended RDF evidence."""

import unittest

from answer_retrieved import validate_path
from dbpedia_people import DBO, EX, FAMILY, LABEL, fixture
from follow_evidence import follow


def graph(case):
    return {tuple(row.removesuffix(" .\n").split(" ", 2)) for row in fixture(case)}


class Indirect(unittest.TestCase):
    def test_path_checks_follow_the_supplied_ids(self):
        rows = {1: ["a", "p", "b"], 2: ["b", "q", "c"], 3: ["c", "r", "a"]}
        self.assertEqual(validate_path("[1,2]", "a", rows)["terminal"], "c")
        for ids, status in [
            ("[2]", "disconnected"),
            ("[1,2,3]", "disconnected"),
            ("[1,4]", "invalid"),
            ("[true]", "invalid"),
            ("no", "invalid"),
            ("[]", "abstained"),
        ]:
            self.assertEqual(validate_path(ids, "a", rows), {"status": status})

    def test_two_countries_stay_in_the_graph(self):
        first, second, neither = map(graph, ("first", "second", "neither"))
        self.assertEqual(first & second, neither)
        for variant in (first, second):
            (only,) = variant - neither
            self.assertEqual(only[1], f"<{EX}livesWith>")
        for key, base in [("reverse-first", first), ("reverse-second", second)]:
            reversed_case = graph(key)
            before, after = base - reversed_case, reversed_case - base
            self.assertEqual(len(before), 2)
            self.assertEqual({p for _, p, _ in before | after}, {f"<{DBO}residence>"})
            self.assertEqual(
                sorted(o for _, _, o in before), sorted(o for _, _, o in after)
            )
            self.assertEqual({s for s, _, _ in before}, {s for s, _, _ in after})

    def test_follow_bounds_and_cycles(self):
        rows = {
            "<start>": [("p", "<a>"), ("r", "<hub>")],
            "<hub>": [("x", '"x"'), ("y", '"y"'), ("z", '"z"')],
            "<a>": [("q", "<start>"), ("s", "<b>")],
            "<b>": [("t", '"result"')],
        }
        result, stopped, truncated = follow("<start>", rows.__getitem__, 3, 5, 2)
        self.assertEqual((stopped, truncated), (["<hub>"], False))
        self.assertEqual(result[-1]["object"], '"result"')
        self.assertEqual(len(result), 5)
        self.assertTrue(follow("<start>", rows.__getitem__, 3, 4, 2)[2])
        ranked, stopped, _ = follow(
            "<start>", rows.__getitem__, 2, 5, 2, [("p", "<a>")]
        )
        self.assertEqual((len(ranked), stopped), (3, []))
        self.assertFalse(any(t["subject"] == "<b>" for t in ranked))

    def test_only_one_indirect_household(self):
        rows = graph("indirect")
        children = {s for s, p, o in rows if p == f"<{LABEL}>" and o == '"Lena"@en'}
        parents = {s for s, p, o in rows if p == f"<{FAMILY}>" and o == '"Csordas"'}
        self.assertEqual((len(children), len(parents)), (10000, 1001))
        pairs = [
            (s, o)
            for s, p, o in rows
            if p == f"<{DBO}parent>" and s in children and o in parents
        ]
        self.assertEqual(len(pairs), 1)
        child, father = pairs[0]
        (family,) = [o for s, p, o in rows if s == father and p == f"<{EX}hasFamily>"]
        self.assertNotIn(family, {o for s, p, o in rows if s == child})
        self.assertFalse(
            any(s in (child, father) and p == f"<{DBO}residence>" for s, p, o in rows)
        )
        self.assertTrue(
            any(
                p == f"<{EX}researches>" and s in children and s != child
                for s, p, o in rows
            )
        )
        controls = {
            "apart": (child, f"<{EX}livesWith>", father),
            "broken": (father, f"<{EX}hasFamily>", family),
            "unknown": (
                family,
                f"<{DBO}residence>",
                "<http://dbpedia.org/resource/Switzerland>",
            ),
        }
        for case, edge in controls.items():
            edited = graph(case)
            self.assertEqual(len(rows.symmetric_difference(edited)), 1)
            self.assertIn(edge, rows - edited)
        moved = graph("relocated")
        self.assertEqual(rows - moved, {controls["unknown"]})
        self.assertEqual(
            moved - rows,
            {(family, f"<{DBO}residence>", "<http://dbpedia.org/resource/Norway>")},
        )


if __name__ == "__main__":
    unittest.main()
