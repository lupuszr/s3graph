import assert from "node:assert/strict";
import { action, ordered } from "./examples.mjs";

// The same training menus, continuations and fact scorer feed every arm.
// A unit is one Choice inference or a single binary fact inference.
export const prices = { decision: 0.001, probe: 0.0001 };
export const arms = {
  best: { realized: false, cost: false },
  actual: { realized: true, cost: false },
  cost: { realized: false, cost: true },
  joint: { realized: true, cost: true },
};
function price({ moves, probes }) {
  const { calls, voted } = moves;
  assert(
    [calls, voted, probes].every((n) => Number.isSafeInteger(n) && n >= 0),
  );
  return (calls + voted) * prices.decision + probes * prices.probe;
}
export function returns(trial, runs, mode) {
  const indices = mode.realized
    ? [trial.actual]
    : [trial.actual, ...trial.stops];
  return Math.max(
    ...indices.map((index) => {
      const r = runs[index];
      assert(Number.isFinite(r.f1) && r.f1 >= 0 && r.f1 <= 1);
      return r.f1 - (mode.cost ? price(r) : 0);
    }),
  );
}

// Only compare a change against the original move in that state. In
// particular, a longer branch doesn't get one vote per descendant.
export function comparisons(menu, runs) {
  const { input, depth, on_path, trials } = menu;
  const { question, paths, context } = input;
  assert(trials.length > 1 && Number.isInteger(depth) && depth >= 0);
  assert(context.turns_left === 4 - depth);
  const ref = on_path ? trials.find((t) => t.actual === 0) : trials[0];
  assert(ref);
  const prefix = runs[ref.actual].path.slice(0, depth);
  const seen = new Set();
  for (const t of trials) {
    const i = t.action;
    assert(i === null || (Number.isInteger(i) && i >= 0 && i < paths.length));
    assert(!seen.has(i));
    seen.add(i);
    for (const k of [t.actual, ...t.stops]) {
      assert(Number.isSafeInteger(k) && k >= 0 && k < runs.length);
      const path = runs[k].path;
      assert.deepEqual(path.slice(0, depth + 1), [...prefix, i]);
      if (k !== t.actual)
        assert(path.length === depth + 2, "stop did not terminate");
    }
  }
  const criteria = paths.map((description, i) => ({
    id: "p" + i,
    description,
  }));
  criteria.push({ id: "none", description: "Defer to the search planner." });
  criteria.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const position = (i) =>
    criteria.findIndex((x) => x.id === (i === null ? "none" : "p" + i));
  const pairs = [];
  for (const t of trials) {
    if (t === ref) continue;
    const deltas = {};
    for (const [name, mode] of Object.entries(arms)) {
      const delta = returns(t, runs, mode) - returns(ref, runs, mode);
      if (Math.abs(delta) > 1e-12) deltas[name] = delta;
    }
    if (Object.keys(deltas).length)
      pairs.push({
        indices: [position(t.action), position(ref.action)],
        deltas,
      });
  }
  return {
    example: {
      task: "choice",
      state: ordered({ observations: context, question }),
      instruction: action,
      criteria,
    },
    pairs,
  };
}
const normalize = (s) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
export function guards(heldOut, split) {
  const blocked = new Set(heldOut.map((q) => normalize(q.text)));
  const expected = new Map([
    ...split.train.map((id) => [id, false]),
    ...split.validation.map((id) => [id, true]),
  ]);
  assert.equal(expected.size, split.train.length + split.validation.length);
  const texts = new Set();
  return {
    add({ id, valid, menus, policy, runs }) {
      assert.equal(policy, "bekko-v0:17m");
      assert(
        expected.has(id) && expected.get(id) === valid,
        "unexpected split or duplicate",
      );
      expected.delete(id);
      assert(runs.length);
      if (!menus.length) return;
      const text = normalize(menus[0].input.question);
      assert(
        text && !blocked.has(text) && !texts.has(text),
        "duplicate or evaluation question",
      );
      assert(menus.every((m) => normalize(m.input.question) === text));
      texts.add(text);
    },
    finish() {
      assert.equal(expected.size, 0, "incomplete question set");
    },
  };
}
