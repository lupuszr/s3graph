import assert from "node:assert/strict";
import { action, vote, ordered } from "./examples.mjs";

// Compare only alternatives actually executed from this exact cursor state.
// Back up the best observed completion through each explicit move. Delegation
// is a separate terminal alternative. Flipped votes have different histories.
export function preferences(menu, runs) {
  const { prefix, input, outcomes } = menu;
  const returns = new Map(outcomes);
  for (const run of runs) {
    if (
      run.omit !== null ||
      run.script.length <= prefix.length ||
      !prefix.every((k, i) => run.script[i] === k)
    )
      continue;
    const move = run.script[prefix.length];
    assert(returns.has(move));
    returns.set(move, Math.max(returns.get(move), run.f1));
  }
  const { question, paths, context } = input;
  const criteria = paths.map((description, i) => ({
    id: "p" + i,
    description,
  }));
  criteria.push({ id: "none", description: "Defer to the search planner." });
  criteria.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const position = (i) =>
    criteria.findIndex((x) => x.id === (i === null ? "none" : "p" + i));
  const pairs = [];
  for (const [a, va] of returns)
    for (const [b, vb] of returns) {
      assert(Number.isFinite(va) && va >= 0 && va <= 1 && position(a) >= 0);
      if (va > vb) pairs.push([position(a), position(b)]);
    }
  return {
    task: "choice",
    state: ordered({ observations: context, question }),
    instruction: action,
    criteria,
    pairs,
  };
}

export function reviews(binary) {
  const examples = new Map();
  for (const { input, index, include, omit } of binary) {
    if (include === omit) continue;
    const { question, focus, facts } = input;
    const fact = facts[index];
    assert(
      typeof fact === "string" &&
        Number.isFinite(include) &&
        Number.isFinite(omit),
    );
    const identity = JSON.stringify([focus, fact]);
    const y = include > omit ? 0 : 1;
    if (examples.has(identity) && examples.get(identity)?.y !== y) {
      examples.set(identity, null);
      continue;
    }
    examples.set(identity, {
      task: "noul",
      state: { focus, question },
      instruction: vote + JSON.stringify(fact),
      criteria: [
        { id: "true", description: "Yes" },
        { id: "false", description: "No" },
      ],
      y,
    });
  }
  return Array.from(examples.values()).filter(Boolean);
}
export function parseWalks(file, heldOut) {
  const normalize = (s) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
  const blocked = new Set(heldOut.map((x) => normalize(x.text)));
  const training = [],
    validation = [],
    seen = new Set();
  const stats = {
    walks: 0,
    withBack: 0,
    withOmission: 0,
    multiple: 0,
    improvable: 0,
    withReward: 0,
    informative: 0,
    train: [],
    validation: [],
    choiceMenus: 0,
    votes: 0,
    positive: 0,
    backComparisons: 0,
  };
  for (const line of file.toString().trimEnd().split("\n")) {
    const { id, valid, menus, runs, binary, gold_size } = JSON.parse(line);
    assert(!seen.has(id) && typeof valid === "boolean" && runs.length);
    seen.add(id);
    stats.walks += runs.length;
    stats.withBack += runs.filter((x) => x.moves.returns > 0).length;
    stats.withOmission += runs.filter((x) => x.omit !== null).length;
    stats.multiple += Number(gold_size > 1);
    const best = Math.max(...runs.map((r) => r.f1));
    stats.withReward += Number(best > 0);
    stats.improvable += Number(best > runs[0].f1);
    const choices = menus
      .map((x) => preferences(x, runs))
      .filter((e) => e.pairs.length);
    const facts = reviews(binary);
    stats.choiceMenus += choices.length;
    stats.backComparisons += choices.reduce(
      (n, e) =>
        n +
        e.pairs.filter((p) =>
          p.some((i) => e.criteria[i].description.startsWith("Back to ")),
        ).length,
      0,
    );
    stats.votes += facts.length;
    stats.positive += facts.filter((f) => !f.y).length;
    const samples = [...choices, ...facts];
    for (const e of samples)
      assert(
        !blocked.has(normalize(e.state.question)),
        "evaluation question in training data",
      );
    stats.informative += Number(samples.length > 0);
    (valid ? validation : training).push({ valid, samples });
    (valid ? stats.validation : stats.train).push(id);
  }
  return { training, validation, stats };
}

// Match the training mass of A>B to B>A. A menu family with no
// counterexamples contributes no between-family supervision. Retain
// within-family pairs. The validation population remains unchanged.
export function matchOrders(rows) {
  const counts = new Map();
  const key = (a, b) => a + ">" + b;
  for (const {
    pair: [a, b],
  } of rows) {
    const k = key(a, b);
    counts.set(k, (counts.get(k) || 0) + 1);
  }
  let total = 0;
  for (const row of rows) {
    const [a, b] = row.pair;
    row.weight = Math.min(
      1,
      (counts.get(key(b, a)) || 0) / counts.get(key(a, b)),
    );
    total += row.weight;
  }
  assert(total > 0);
  for (const row of rows) row.weight *= rows.length / total;
  return { mass: total, counts: Object.fromEntries(counts) };
}
