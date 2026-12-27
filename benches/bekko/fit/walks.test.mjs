import test from "node:test";
import assert from "node:assert/strict";
import { preferences, reviews, parseWalks } from "./walks.mjs";

const input = {
  question: "Where is the station?",
  paths: ["Follow A", "Back to C", "Inspect via B", "Untried"],
  context: { turns_left: 3, recent: ["A"] },
};
const menu = {
  prefix: [3],
  input,
  outcomes: [
    [null, 0.5],
    [0, 0],
    [1, 0],
    [2, 0],
  ],
};
test("credit a return when it enables a later correct answer, exclude vote changes and other paths", () => {
  const r = preferences(menu, [
    { script: [3, 1, 0, 1], omit: null, f1: 1 },
    { script: [3, 0, 0], omit: 0, f1: 1 },
    { script: [0, 2, 0], omit: null, f1: 1 },
  ]);
  const ids = r.pairs
    .map((p) => p.map((i) => r.criteria[i].id).join(">"))
    .sort();
  assert.deepEqual(ids, ["none>p0", "none>p2", "p1>none", "p1>p0", "p1>p2"]);
  assert.deepEqual(r.state.observations.recent, ["A"]);
});
test("retain each useful member of an answer set and reject an extra fact", () => {
  const input = {
    question: "Who built it?",
    focus: "A",
    facts: ["A — builder → B", "A — builder → C", "A — builder → D"],
  };
  const rows = [0, 1, 2].map((index) => ({
    input,
    index,
    include: 0.8,
    omit: index === 2 ? 1 : 0.5,
  }));
  assert.deepEqual(
    reviews([...rows, rows[0]]).map((e) => e.y),
    [0, 0, 1],
  );
  assert.deepEqual(
    reviews([...rows, { ...rows[0], omit: 1 }]).map((e) => e.y),
    [0, 1],
  );
});
test("exclude duplicate records and reject held out inputs", () => {
  const l = JSON.stringify({
    id: "1",
    valid: false,
    menus: [menu],
    runs: [{ script: [], omit: null, moves: { returns: 0 }, f1: 0 }],
    binary: [],
    gold_size: 1,
  });
  assert.throws(
    () => parseWalks(l, [{ text: "Where IS the station!" }]),
    /evaluation/,
  );
  assert.throws(() => parseWalks(l + "\n" + l, []));
});

import { matchOrders } from "./walks.mjs";
test("match opposite orders using the training subset only", () => {
  const rows = ["A>B", "A>B", "B>A", "A>A", "A>C"].map((s) => ({
    pair: s.split(">"),
  }));
  const { mass } = matchOrders(rows);
  assert.equal(mass, 3);
  assert.equal(rows[0].weight + rows[1].weight, rows[2].weight);
  assert.equal(rows[3].weight, rows[2].weight);
  assert.equal(rows[4].weight, 0);
  assert.equal(
    rows.reduce((s, r) => s + r.weight, 0),
    rows.length,
  );
});
