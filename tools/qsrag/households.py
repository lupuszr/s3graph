"""A synthetic RDF retrieval fixture. The questions are not training data."""

import json
import random
import sys
from pathlib import Path


def generate(out):
    rng = random.Random(42)
    countries = [
        "Austria",
        "Germany",
        "Italy",
        "Spain",
        "Hungary",
        "Belgium",
        "Switzerland",
        "France",
        "Serbia",
        "Croatia",
        "Canada",
        "Finland",
        "Greece",
        "Ireland",
        "Poland",
        "Norway",
    ]
    size, focus = 5000, 2027
    children = [f"Child{i:04d}" for i in range(size)]
    fathers = [f"Parent{i:04d}" for i in range(size)]
    households = [f"Family{i:04d}" for i in range(size)]
    children[focus], fathers[focus], households[focus] = "Léna", "Robi", "RobisFamily"
    facts = []
    for index, (child, parent, family) in enumerate(zip(children, fathers, households)):
        other = (index + 71) % size
        born, works, lives, visited, origin, vacation = rng.sample(countries, 6)
        if index == focus:
            born, works, lives, visited, origin, vacation = (
                "Austria",
                "Germany",
                "Switzerland",
                "Italy",
                "Hungary",
                "Greece",
            )
        facts.extend(
            [
                (child, "name", f'"{child}"'),
                (child, "father", "ex:" + parent),
                (child, "ageYears", str(3 if index == focus else rng.randint(2, 6))),
                (
                    child,
                    "likesPlayingWith",
                    "ex:"
                    + (
                        "Dolls"
                        if index == focus
                        else rng.choice(["Dolls", "Trains", "Blocks", "Cars"])
                    ),
                ),
                (child, "livesWith", "ex:" + family),
                (child, "bornIn", "ex:" + born),
                (child, "visited", "ex:" + visited),
                (child, "enrolledIn", "ex:DaycareNetwork"),
                (child, "friend", "ex:" + children[other]),
                (parent, "hasFamily", "ex:" + family),
                (parent, "registeredAt", "ex:DaycareNetwork"),
                (parent, "worksIn", "ex:" + works),
                (parent, "nationality", "ex:" + origin),
                (parent, "knows", "ex:" + fathers[other]),
                (
                    parent,
                    "occupation",
                    "ex:" + rng.choice(["Teacher", "Driver", "Dentist", "Artist"]),
                ),
                (family, "memberOf", "ex:DaycareNetwork"),
                (family, "livesIn", "ex:" + lives),
                (family, "vacationsIn", "ex:" + vacation),
                (family, "visited", "ex:" + visited),
                (family, "knows", "ex:" + households[other]),
            ]
        )
    rng.shuffle(facts)
    assert len(facts) == len(set(facts)) == 100000
    out.mkdir(exist_ok=True, parents=True)
    prefix = "PREFIX ex: <https://example.org/>\n"
    with (out / "load.ru").open("w") as stream:
        stream.write(prefix + "INSERT DATA { GRAPH ex:people {\n")
        for s, p, o in facts:
            stream.write(f"ex:{s} ex:{p} {o} .\n")
        stream.write("} }\n")
    (out / "remove.ru").write_text(
        prefix
        + "DELETE DATA { GRAPH ex:people { ex:Léna ex:livesWith ex:RobisFamily } } ;\n"
        "INSERT DATA { GRAPH ex:people { ex:Léna ex:likesColor ex:Green } }\n"
    )
    (out / "change.ru").write_text(
        prefix
        + "DELETE DATA { GRAPH ex:people { ex:Léna ex:likesColor ex:Green . ex:RobisFamily ex:livesIn ex:Switzerland } } ;\n"
        "INSERT DATA { GRAPH ex:people { ex:Léna ex:livesWith ex:RobisFamily . ex:RobisFamily ex:livesIn ex:Norway } }\n"
    )
    (out / "count.rq").write_text(
        prefix + "SELECT (COUNT(*) AS ?count) WHERE { GRAPH ex:people { ?s ?p ?o } }\n"
    )
    question = "Where does Léna live?"
    values = " ".join(
        json.dumps(t, ensure_ascii=False) for t in question.rstrip("?").split()
    )
    (out / "topics.rq").write_text(
        prefix
        + f"SELECT DISTINCT ?s WHERE {{ VALUES ?token {{ {values} }} GRAPH ex:people {{ ?s ex:name ?token }} }}\n"
    )


if __name__ == "__main__":
    generate(Path(sys.argv[1]))
