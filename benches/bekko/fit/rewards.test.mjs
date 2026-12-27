import test from "node:test";
import assert from "node:assert/strict";
import { comparisons, guards, arms, returns } from "./rewards.mjs";
const row = (path, f1, voted = 0) => ({
  path,
  f1,
  probes: 8,
  moves: { calls: path.length, voted },
});
const trials = [
  { action: null, actual: 0, stops: [] },
  { action: 0, actual: 1, stops: [2] },
];
const menu = {
  depth: 0,
  input: {
    question: "Who?",
    paths: ["Inspect A", "Follow B"],
    context: { turns_left: 4 },
  },
  on_path: true,
  trials,
};
test("prefer the answer the model actually returns, even when a shortcut would be perfect", () => {
  const runs = [row([null], 0.5), row([0, 1, null], 0, 2), row([0, 0], 1, 2)];
  const { example, pairs } = comparisons(menu, runs);
  assert.equal(pairs.length, 1);
  const { indices, deltas } = pairs[0];
  assert.deepEqual(
    indices.map((i) => example.criteria[i].id),
    ["p0", "none"],
  );
  assert.equal(deltas.best, 0.5);
  assert.equal(deltas.actual, -0.5);
  assert(deltas.joint < deltas.actual);
  assert(deltas.cost > 0 && deltas.cost < deltas.best);
  assert(!JSON.stringify(example).includes("f1"));
});
test("equal answer sets prefer less work only when cost is enabled", () => {
  const runs = [row([null], 1), row([0, 1, null], 1, 2), row([0, 0], 1, 2)];
  const { pairs } = comparisons(menu, runs);
  assert.deepEqual(Object.keys(pairs[0].deltas), ["cost", "joint"]);
  assert(Math.abs(pairs[0].deltas.joint + 0.004) < 1e-12);
  assert(Math.abs(pairs[0].deltas.cost + 0.003) < 1e-12);
  const price = returns(trials[1], runs, arms.joint);
  runs[1].probes += 10;
  assert(
    Math.abs(returns(trials[1], runs, arms.joint) - price + 0.001) < 1e-12,
  );
});
test("reject divergent paths, incomplete traces and malformed costs", () => {
  const runs = [row([null], 1), row([0, 1, null], 1), row([1, 0], 1)];
  assert.throws(() => comparisons(menu, runs));
  runs[2] = row([0, 0, 1], 0);
  assert.throws(() => comparisons(menu, runs));
  runs[2] = row([0, 0], 0);
  runs[1].moves.voted = -1;
  assert.throws(() => comparisons(menu, runs));
});
test("keep training and validation identities fixed, exclude evaluation prompts", () => {
  const split = { train: ["x"], validation: ["y"] };
  const q = {
    id: "x",
    valid: false,
    menus: [menu],
    runs: [{}],
    policy: "bekko-v0:17m",
  };
  assert.throws(() => guards([{ text: "WHO" }], split).add(q), /evaluation/);
  assert.throws(() => guards([], split).add({ ...q, valid: true }), /split/);
  const gate = guards([], split);
  gate.add(q);
  assert.throws(() => gate.finish(), /incomplete/);
  assert.throws(() => gate.add(q), /duplicate/);
  gate.add({ ...q, id: "y", valid: true, menus: [] });
  gate.finish();
});
