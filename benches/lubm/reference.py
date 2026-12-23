"""Independent multiset oracle for the 14 pinned basic graph patterns."""
import hashlib
import json
from pathlib import Path
import re
import sqlite3


def digest(names, rows):
    payload = json.dumps([names, sorted(rows)], separators=(",", ":"))
    return hashlib.sha256(payload.encode()).hexdigest()


def reference(db, path):
    text = path.read_text()
    # The pinned fixture contains only SELECT and single-line triple patterns.
    prefixes = dict(re.findall(r"^PREFIX (\w+): <(.*?)>$", text, re.M))
    lines = [line.strip() for line in text.splitlines()
             if line.strip() and not line.startswith(("#", "PREFIX"))]
    header = lines[0].split()
    assert header[0] == "SELECT" and header[-2:] == ["WHERE", "{"] and lines[-1] == "}"
    columns = header[1:-2]
    terms, tables, checks, params = {}, [], [], []
    for i, line in enumerate(lines[1:-1]):
        words = line.split()
        assert len(words) == 4 and words[-1] == "."
        tables.append(f"triples AS t{i}")
        for name, atom in zip("spo", words):
            slot = f"t{i}.{name}"
            if atom.startswith("?"):
                if atom in terms:
                    checks.append(f"{slot} = {terms[atom]}")
                else:
                    terms[atom] = slot
            else:
                if not atom.startswith("<"):
                    prefix, local = atom.split(":")
                    atom = f"<{prefixes[prefix]}{local}>"
                checks.append(f"{slot} = ?")
                params.append(atom)
    sql = ("SELECT " + ",".join(terms[c] for c in columns)
           + " FROM " + ",".join(tables) + " WHERE " + " AND ".join(checks))
    rows = list(db.execute(sql, params))
    names = [c[1:] for c in columns]
    return dict(columns=names, rows=len(rows), sha256=digest(names, rows))


def triples():
    with open("common.nt") as stream:
        for line in stream:
            assert line.startswith("<") and line.endswith(" .\n")
            yield line[:-3].split(" ", 2)


if __name__ == "__main__":
    source = json.loads(Path("input.json").read_bytes())
    scale = source.get("universities", 1)
    db = sqlite3.connect("reference.db")
    db.execute("CREATE TABLE triples (s TEXT,p TEXT,o TEXT, PRIMARY KEY (s,p,o)) WITHOUT ROWID")
    db.executemany("INSERT INTO triples VALUES (?,?,?)", triples())
    db.execute("CREATE INDEX pos ON triples(p,o,s)")
    db.execute("CREATE INDEX osp ON triples(o,s,p)")
    db.execute("ANALYZE")
    db.commit()
    assert db.execute("SELECT count(*) FROM triples").fetchone()[0] == source["triples"]
    expected = {}
    for line in Path("queries/expected-rows.tsv").read_text().splitlines():
        if line and not line.startswith("#"):
            name, count, _ = line.split()
            expected[name] = int(count)
    assert len(expected) == 14
    results = {}
    for name in sorted(expected):
        result = reference(db, Path(f"queries/{name}.rq"))
        if scale == 1:
            assert result["rows"] == expected[name], (name, result["rows"], expected[name])
            result["published"] = expected[name]
        print(name, result["rows"], flush=True)
        results[name] = result
    Path("answers.json").write_text(json.dumps(results, indent=2) + "\n")
