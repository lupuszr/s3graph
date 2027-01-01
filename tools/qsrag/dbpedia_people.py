"""Publish isolated, immutable s3graph snapshots reusing the real DBpedia sections."""

import argparse
import bz2
import hashlib
import json
import os
import random
import subprocess
from pathlib import Path

LABEL = "http://www.w3.org/2000/01/rdf-schema#label"
FAMILY = "http://xmlns.com/foaf/0.1/familyName"
DBO = "http://dbpedia.org/ontology/"
DBR = "http://dbpedia.org/resource/"
EX = "https://example.org/"
PATTERNS = {
    "original": ("Csordas", "Kovacs"),
    "swapped": ("Kovacs", "Csordas"),
    "ambiguous": ("Csordas", "Csordas"),
    "absent": ("Kovacs", "Nagy"),
    "changed": ("Csordas", "Kovacs"),
    "missing": ("Csordas", "Kovacs"),
}
INDIRECT = ("indirect", "relocated", "unknown", "apart", "broken")
TWO_HOMES = ("first", "second", "reverse-first", "reverse-second", "neither")


def fixture(case):
    indirect = case in INDIRECT or case in TWO_HOMES
    names = PATTERNS["original" if indirect else case]
    rng = random.Random(2027)
    people = list(range(10000))
    first, second = rng.sample(people, 2)
    # Use unrelated opaque IDs for parents and households in the three-hop test.
    ids = random.Random(558)
    parents = ids.sample(range(10000, 20000), len(people))
    homes = ids.sample(range(40000, 50000), len(people))
    rows = []

    def fact(s, p, o):
        val = o if o.startswith('"') else f"<{o}>"
        rows.append(f"<{s}> <{p}> {val} .\n")

    for i in people:
        child = f"urn:fixture:person:{i:05}"
        parent = f"urn:fixture:person:{parents[i] if indirect else 10000 + i:05}"
        household = f"urn:fixture:household:{homes[i] if indirect else i:05}"
        country = rng.choice(
            [
                "Canada",
                "Belgium",
                "Hungary",
                "Italy",
                "Norway",
                "Greece",
                "Switzerland",
                "Serbia",
                "France",
                "Germany",
            ]
        )
        surname = f"Family{rng.randrange(3500):04}"
        cohabitant = parent if indirect else household
        if i == first:
            country = "Norway" if case in ("changed", "relocated") else "Switzerland"
            surname = names[0]
            fact(parent, LABEL, '"Robi"@en')
            fact(
                child,
                EX + "ageYears",
                '"3"^^<http://www.w3.org/2001/XMLSchema#integer>',
            )
            fact(child, EX + "likesPlayingWith", EX + "Dolls")
            fact(child, DBO + "birthPlace", DBR + "Austria")
            fact(parent, EX + "worksIn", DBR + "Germany")
            if case in TWO_HOMES:
                other_parent = f"urn:fixture:person:{ids.randrange(50000, 60000)}"
                other_family = f"urn:fixture:household:{ids.randrange(60000, 70000)}"
                alternative = "Norway"
                if case.startswith("reverse-"):
                    country, alternative = alternative, country
                if case.endswith("second"):
                    cohabitant = other_parent
                fact(child, DBO + "parent", other_parent)
                fact(other_parent, LABEL, '"Anna"@en')
                fact(other_parent, FAMILY, '"Varga"')
                fact(other_parent, EX + "hasFamily", other_family)
                fact(other_family, DBO + "residence", DBR + alternative)
        elif i == second:
            country = "Serbia"
            surname = names[1]
            fact(child, DBO + "occupation", DBR + "Researcher")
            fact(child, EX + "researches", DBR + "Artificial_intelligence")
            fact(child, EX + "worksOn", DBR + "Machine_learning")
            fact(child, DBO + "residence", DBR + country)
        else:
            fact(
                child,
                DBO + "birthPlace",
                DBR + rng.choice(["Spain", "Greece", "Italy"]),
            )
            if i % 2:
                fact(child, DBO + "residence", DBR + country)
            if i % 7 == 0:
                fact(child, EX + "researches", DBR + "Artificial_intelligence")
        fact(child, LABEL, '"Lena"@en')
        fact(child, DBO + "parent", parent)
        fact(parent, FAMILY, json.dumps(surname))
        if i != first or case != "broken":
            fact(parent, EX + "hasFamily", household)
        if i != first or case not in ("apart", "neither"):
            fact(child, EX + "livesWith", cohabitant)
        if i != first or case not in ("missing", "unknown"):
            fact(household, DBO + "residence", DBR + country)
        if i % 10 == 0:
            # Same surname on a different parent, with a child of a different name.
            unrelated = f"urn:fixture:person:{20000 + i:05}"
            other = f"urn:fixture:person:{30000 + i:05}"
            fact(unrelated, FAMILY, '"Csordas"')
            fact(other, LABEL, '"Eva"@en')
            fact(other, DBO + "parent", unrelated)
    rng.shuffle(rows)
    assert len(rows) == len(set(rows))
    return rows


def publish(root, case, binary, smoke):
    rows = fixture(case)
    work = root / (("smoke-" if smoke else "") + case)
    inputs = work / "inputs"
    inputs.mkdir(exist_ok=True, parents=True)
    checksums = ""
    if not smoke:
        # Unchanged sections keep their original sort order and scope numbers.
        base = root / "index"
        actual = json.loads((base / "data/coverage.json").read_text())
        for i, source in enumerate(actual["sources"]):
            original = base / str(i)
            target = work / str(i)
            target.mkdir(exist_ok=True)
            for path in original.iterdir():
                if not (target / path.name).exists():
                    os.link(path, target / path.name)
            name = source["name"]
            path = inputs / name
            if not path.exists():
                path.symlink_to((root / "inputs" / name).resolve())
            checksums += source["hash"] + "  " + name + "\n"
    patch = inputs / "zz_households_en.ttl.bz2"
    patch.write_bytes(bz2.compress("".join(rows).encode()))
    checksum = hashlib.sha256(patch.read_bytes()).hexdigest()
    checksums += checksum + "  " + patch.name + "\n"
    (inputs / "SHA256SUMS").write_text(checksums)
    subprocess.run(
        [
            binary,
            work,
            "full-build",
            inputs.resolve(),
            "--subset-files",
            str(len(checksums.splitlines())),
        ],
        check=True,
    )
    coverage = json.loads((work / "data/coverage.json").read_text())
    assert coverage["sources"][-1]["records"] == len(rows)
    assert coverage["sources"][-1]["rejected"] == 0
    print(case, len(rows), checksum, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument(
        "--binary", type=Path, default=Path("target/release/examples/public_kb")
    )
    args = parser.parse_args()
    for case in (*PATTERNS, *INDIRECT, *TWO_HOMES):
        publish(args.root, case, args.binary, args.smoke)
