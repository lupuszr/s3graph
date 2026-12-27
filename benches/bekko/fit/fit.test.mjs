import test from "node:test";
import assert from "node:assert/strict";
import { sha, split, examples } from "./examples.mjs";
import { evaluate, learn } from "./learn.mjs";
import { parse, size } from "./model.mjs";
function row(
  id,
  subject = "res:A" + id,
  predicate = "dbo:owner",
  object = "?x",
) {
  return {
    id,
    question: [{ language: "en", string: "Example " + id + "?" }],
    query: {
      sparql:
        "PREFIX res: <http://dbpedia.org/resource/> PREFIX dbo: <http://dbpedia.org/ontology/> SELECT DISTINCT ?x WHERE { " +
        subject +
        " " +
        predicate +
        " " +
        object +
        " . }",
    },
    answers: [
      {
        results: {
          bindings: [
            { x: { type: "uri", value: "http://dbpedia.org/resource/B" + id } },
          ],
        },
      },
    ],
  };
}
const source = Array.from({ length: 40 }, (_, i) =>
  row(i, "res:A" + i, "dbo:rel" + i),
);
test("exclude by normalized question and group by focus before sampling", () => {
  const { training, validation, stats } = split(
    [
      ...source,
      row(0),
      row(40, "res:A2"),
      row(41, "?x", "dbo:parent", "res:A2"),
      row(42, "res:A5", "dbo:a", "?x . ?x dbo:b ?z"),
    ],
    [{ text: " EXAMPLE 1!" }],
  );
  assert.equal(stats.excluded, 1);
  assert.equal(stats.duplicates, 1);
  assert.equal(stats.unsupported, 1);
  const seen = new Set(training.map((q) => q.focus));
  assert(validation.every((q) => !seen.has(q.focus)));
  assert(![...training, ...validation].some((q) => q.id === 1));
  const inverse = [...training, ...validation].find((q) => q.id === 41);
  const requests = examples(inverse, training);
  assert(requests[4].instruction.endsWith('"B41 — parent → A2"'));
  assert.equal(requests[4].y, 0);
  assert.equal(requests[5].y, 1);
  assert.deepEqual(
    requests.slice(0, 4).map((x) => x.criteria[x.y].description.split(" ")[0]),
    ["Inspect", "Finish", "Inspect", "Defer"],
  );
});
test("softmax gradient matches finite differences and fine-tuning is reproducible", () => {
  const vector = (x) => [x, ...Array(size - 1).fill(0)];
  const rows = [
    { y: 1, vectors: [vector(-1), vector(1)] },
    { y: 0, vectors: [vector(1), vector(-1), vector(0)] },
  ];
  const w = vector(-0.1),
    g = vector(0),
    eps = 1e-6;
  const r = evaluate(rows, w, g);
  const slope =
    (evaluate(rows, vector(w[0] + eps)).loss -
      evaluate(rows, vector(w[0] - eps)).loss) /
    (2 * eps);
  assert(Math.abs(slope - g[0]) < 1e-8);
  const a = learn(w, rows, rows);
  assert.deepEqual(a, learn(w, rows, rows));
  assert.equal(a.fitted.valid.correct, 2);
  assert(a.fitted.valid.loss < r.loss);
  assert.equal(w[0], -0.1);
});
test("reject an unknown model before graph decoding", () => {
  assert.equal(sha(Buffer.from("abc")).length, 64);
  assert.throws(
    () => parse(Buffer.from("not the pinned model")),
    assert.AssertionError,
  );
});
