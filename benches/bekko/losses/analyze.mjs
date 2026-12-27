// Offline only. Never supply gold, answer membership or reference results to retrieval.
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { createHash } from "node:crypto";
import { gzipSync, gunzipSync } from "node:zlib";
import { join } from "node:path";
import assert from "node:assert/strict";

const [bench, trace, archive, dest] = process.argv.slice(2);
const modes = ["base", "matched", "best", "actual", "cost", "joint"];
const read = (f) => readFileSync(join(bench, f), "utf8");
const lines = (f) =>
  read(f)
    .trim()
    .split("\n")
    .map((s) => JSON.parse(s));
const index = (rows) => new Map(rows.map((r) => [r.id, r]));
const signature = (v) =>
  createHash("sha256").update(JSON.stringify(v)).digest("hex");
const compact = (values) => [...new Set(values)].sort();
function key(v) {
  if (!v.startsWith('"')) return v;
  const term = /^"(?:[^"\\]|\\.)*"/u.exec(v);
  assert(term, v);
  return "literal:" + JSON.parse(term[0]);
}
const csv = gunzipSync(readFileSync(archive)).toString().trim().split(/\r?\n/);
const header = csv.shift().split(",");
const recorded = new Map();
for (const line of csv) {
  const row = line.split(",");
  assert.equal(row.length, header.length);
  const c = Object.fromEntries(header.map((k, i) => [k, row[i]]));
  recorded.set(c.run + "/" + c.id, c);
}
const refs = lines("reference.jsonl");
assert.equal(index(refs).size, 150);
assert.equal(refs.length, 150);
const plans = new Map(lines("plans.jsonl").map((r) => [r.query, r.answers]));
const graph = new Map();
function add(focus, p, inverse, target) {
  if (!graph.has(focus)) graph.set(focus, new Map());
  const edges = graph.get(focus);
  const direction = JSON.stringify([p, inverse]);
  if (!edges.has(direction)) edges.set(direction, []);
  edges.get(direction).push(key(target));
}
const triples = JSON.parse(read("triples.json"));
assert.equal(triples.length, 51551);
for (const [s, p, o] of triples) {
  add(s, p, false, o);
  add(o, p, true, s);
}
const events = new Map();
let group, ordinal;
for (const line of readFileSync(trace, "utf8").split("\n")) {
  if (!line.startsWith("AUDIT ")) continue;
  const e = JSON.parse(line.slice(6));
  if (e.event === "question") {
    const id = e.run.split("/").pop() + "/" + e.id;
    assert(!events.has(id));
    events.set(id, (group = {}));
    ordinal = 0;
  } else (group[e.event] ??= []).push({ ...e, at: ++ordinal });
}
assert.equal(events.size, 900);
let checked = 0;
function parity(mode, r, score) {
  const digests = {
    answer_sha: signature(r.answers.slice().sort()),
    query_sha: signature(r.query ?? null),
    candidate_sha: signature(r.candidate_query || r.query || null),
    vote_sha: signature([[], r.exploration?.events ?? []]),
  };
  for (let i = 0; i < 3; i++) {
    const row = recorded.get(mode + "_" + i + "-17-plain/" + r.id);
    for (const k of Object.keys(digests))
      assert.equal(digests[k], row[k], [mode, r.id, k].join(" "));
    assert.equal(+row.exact, +score.exact);
    assert(Math.abs(+row.f1 - score.f1) < 1e-10);
    assert.equal(+row.used, +r.review_used);
    checked++;
  }
}
function audit(q, mode, r, score) {
  parity(mode, r, score);
  const gold = new Set(q.gold);
  const hits = (values) => new Set(values.filter((v) => gold.has(v))).size;
  const exact = (values) =>
    values !== undefined &&
    hits(values) === gold.size &&
    new Set(values).size === gold.size;
  const contains = (values) => hits(values) === gold.size;
  const {
    end,
    inventory = [],
    page = [],
    menu = [],
    vote = [],
    propose = [],
    queued = [],
    verified = [],
  } = events.get(mode + "/" + q.id);
  const options = menu.flatMap((m) => m.choices);
  const inspect = options.filter((c) => c.kind === "inspect");
  const finish = options.filter((c) => c.kind === "finish");
  const selected = finish.filter((c) => c.selected);
  const usable = (c) =>
    c.depth === 0 && c.complete && c.query?.startsWith("SELECT");
  const kept = (c) => c.values.filter((v) => v[1]).map((v) => v[0]);
  const projected = (c) =>
    c.query?.startsWith("SELECT (COUNT")
      ? ["literal:" + new Set(kept(c)).size]
      : kept(c).map(key);
  const match = (c) => usable(c) && exact(projected(c));
  const ends = (c) => c.values.map((v) => key(v[0]));
  const planExact = (e) => e.query != null && exact(plans.get(e.query));
  const planAny = (e) => e.query != null && hits(plans.get(e.query)) > 0;
  const matches = propose.filter(planExact);
  const candidate = r.candidate_query || r.query;
  const final = exact(r.answers.map(key));
  const used = r.review_used;
  assert.equal(final, score.exact);
  assert.equal(selected.length, r.exploration.answers);
  assert.equal(vote.length, r.exploration.review_calls);
  assert.equal(verified.length, r.navigation.verified);
  assert.equal(queued.length, r.navigation.proposed);
  assert.equal(
    vote.reduce((n, v) => n + v.values.length, 0),
    r.exploration.voted,
  );
  if (used) {
    assert.equal(selected.length, 1);
    assert(usable(selected[0]));
    assert.equal(selected[0].query, candidate);
    assert.deepEqual(
      compact(projected(selected[0])),
      compact(r.answers.map(key)),
    );
  }
  const checkedExact = verified.some(
    (v) => v.eligible && exact(v.values.map(key)),
  );
  const chosenExact = selected.some(match);
  const won = !!candidate && exact(plans.get(candidate));
  for (const item of verified) {
    const independent = plans.get(item.query);
    assert(independent);
    if (item.eligible)
      assert.deepEqual(
        compact(item.values.map(key)),
        compact(independent),
        item.query,
      );
  }
  const inQueue = queued.some(planExact);
  if (checkedExact) assert(inQueue);
  if (inQueue) assert(matches.length);
  if (won) assert(checkedExact);
  if (final) assert(won || used);
  const first = menu[0]?.focus;
  const choicesAt = (f) => graph.get(f)?.values() ?? [];
  const canAnswer = (f) => Array.from(choicesAt(f)).some(exact);
  const sample = inspect.map((c) => key(c.example));
  const reviewed = vote.flatMap(ends);
  const accepted = vote.flatMap((c) => kept(c).map(key));
  const opened = page.flatMap((p) => p.values.map(key));
  const completeReview = inspect.some(
    (c) =>
      usable(c) && c.query.startsWith("SELECT DISTINCT") && contains(ends(c)),
  );
  const exactMenu = inspect.some(planExact);
  const stage = final
    ? "correct"
    : chosenExact
      ? "chosen_review_lost"
      : checkedExact
        ? "verified_lost"
        : inQueue
          ? "queued_not_verified"
          : matches.length
            ? "not_queued"
            : finish.some(match)
              ? "unused_review"
              : q.reference.slice.exact
                ? "reference_only"
                : "unresolved";
  assert.equal(end.length, 1);
  const { winner, queue, beam } = end[0];
  assert.equal(winner?.[0] ?? null, candidate ?? null);
  const remaining = queue.filter(([query]) => planExact({ query }));
  const rank = remaining.length
    ? queue.findIndex(([query]) => planExact({ query })) + 2
    : null;
  const potential = matches.filter((m) =>
    m.query.startsWith("SELECT DISTINCT"),
  );
  const failed = !final && matches.length > 0;
  const lostUnverified = failed && !checkedExact;
  const data = {
    rankedSecond: lostUnverified && rank === 2,
    rankedToFour: lostUnverified && rank !== null && rank <= 4,
    evicted: lostUnverified && !remaining.length,
    belowWinner:
      lostUnverified && remaining.length > 0 && remaining[0][1] <= winner[1],
    beamFull: lostUnverified && verified.length >= beam,
    countOnly: !!matches.length && !potential.length,
    missedCountOnly: failed && !potential.length,
    missingIRI:
      q.gold.every((x) => x.startsWith("<")) && q.mentions.slice === 0,
    incompleteIRI:
      q.gold.every((x) => x.startsWith("<")) &&
      q.mentions.slice < q.gold.length,
    hidden: !final && !matches.length && !q.reference.slice.exact,
    ...(failed
      ? {
          retainedRank: rank,
          stop: r.stop,
          beam,
          winnerScore: winner[1],
          bestPendingScore: remaining[0]?.[1] ?? null,
        }
      : {}),
    stage,
    final,
    any: score.hits > 0,
    menu: !!menu.length,
    rootExact: q.roots.some(canAnswer),
    firstExact: canAnswer(first),
    focusExact: menu.some((m) => canAnswer(m.focus)),
    pageAny: hits(opened) > 0,
    pageAll: contains(opened),
    menuAny: inspect.some(planAny),
    menuExact: exactMenu,
    sampleAny: hits(sample) > 0,
    sampleAll: contains(sample),
    filterable: completeReview,
    inspectExact: inspect.some((c) => c.selected && planExact(c)),
    reviewAny: hits(reviewed) > 0,
    reviewAll: contains(reviewed),
    acceptedAny: hits(accepted) > 0,
    acceptedAll: contains(accepted),
    finishOffered: !!finish.length,
    finishExact: finish.some(match),
    finished: !!selected.length,
    chosenExact,
    used,
    usedExact: used && final,
    chosenUnused: chosenExact && !used,
    chosenLost: chosenExact && !final,
    proposalAny: propose.some(planAny),
    proposed: !!matches.length,
    queued: inQueue,
    verified: checkedExact,
    rawWinner: won,
    reviewedGain: used && final && !won,
    reviewedLoss: used && !final && won,
    lostRaw: !!matches.length && !final,
    missedReview: finish.some(match) && !final,
    menuMiss: exactMenu && !final,
    possible: !!matches.length || final || finish.some(match),
    possibleFilter:
      !!matches.length || final || finish.some(match) || completeReview,
    referenceLost: q.reference.slice.exact && !final,
    correctOutsideReference: !q.reference.slice.exact && final,
  };
  if (q.direct) {
    const [s, p, o] = q.direct;
    const inv = s.startsWith("?"),
      node = inv ? o : s;
    const direction = (c) =>
      c.focus === node && c.predicate === p && c.inverse === inv;
    const offered = inspect.filter(direction);
    const firstRead = page.find(direction)?.at;
    const lastMenu = menu.at(-1)?.at;
    const afterMenu =
      lastMenu !== undefined && firstRead !== undefined && firstRead > lastMenu;
    Object.assign(data, {
      afterMenu,
      lateMiss: afterMenu && !final,
      missNotOffered: !final && !offered.length,
      firstPageEvent: firstRead ?? null,
      lastMenuEvent: lastMenu ?? null,
    });
    const body = [s, p, o]
      .map((t) => (t.startsWith("?") ? "?item" : t))
      .join(" ");
    const sameEdge = (c) =>
      c.query?.includes("GRAPH <urn:dbpedia:facts> { " + body + " . }");
    const sameSelect = (c) =>
      sameEdge(c) && c.query.startsWith("SELECT DISTINCT");
    Object.assign(data, {
      proposedDirection: propose.some(sameEdge),
      proposedDirectSelect: propose.some(sameSelect),
      checkedDirectSelect: verified.some(sameSelect),
      rawDirectSelect: !!candidate && sameSelect({ query: candidate }),
      directRank: !q.reference.slice.exact
        ? null
        : sameSelect({ query: candidate })
          ? 1
          : queue.some(([query]) => sameSelect({ query }))
            ? queue.findIndex(([query]) => sameSelect({ query })) + 2
            : null,
      directPending:
        !final &&
        q.reference.slice.exact &&
        queue.some(([query]) => sameSelect({ query })),
      directTop4:
        !final &&
        q.reference.slice.exact &&
        queue.slice(0, 3).some(([query]) => sameSelect({ query })),
      wrongOperator:
        q.reference.slice.exact &&
        propose.some(sameEdge) &&
        !propose.some(sameSelect),
    });
    Object.assign(data, {
      anchor: q.roots.includes(node),
      focus: first === node,
      everFocused: menu.some((m) => m.focus === node),
      inventoried: inventory.some(
        (m) =>
          m.focus === node &&
          m.predicates.some(([pred, inverse]) => pred === p && inverse === inv),
      ),
      read: page.some(direction),
      offered: !!offered.length,
      exampleHit: offered.some((c) => gold.has(key(c.example))),
      inspected: vote.some(direction),
      votedGold: vote.some((c) => direction(c) && hits(ends(c)) > 0),
      acceptedGold: vote.some(
        (c) => direction(c) && hits(kept(c).map(key)) > 0,
      ),
      selectedDirection: selected.some(direction),
      appliedDirection: used && selected.some(direction),
    });
  }
  const example = remaining[0]?.[0] ?? matches[0]?.query;
  return {
    ...data,
    verifiedCount: verified.length,
    distinctProposals: new Set(propose.map((c) => c.query)).size,
    ...(!final && example ? { example } : {}),
    ...(!final && (example || q.reference.slice.exact)
      ? { winner: candidate ?? null }
      : {}),
    ...(!final && finish.some(match)
      ? { correctReview: finish.find(match).query }
      : {}),
  };
}
const details = refs.map((q) => ({
  id: q.id,
  type: q.ask ? "ask" : q.direct ? "single" : "other",
  iri: q.gold.every((a) => a.startsWith("<")),
  expected: q.gold.length,
  repaired: q.repaired,
  reference: q.reference,
  mentions: q.mentions,
}));
for (const mode of modes) {
  const dir = "observed/" + mode + "/";
  const setup = JSON.parse(read(dir + "setup.json"));
  const baseline = JSON.parse(read("observed/base/setup.json"));
  for (const k of [
    "catalog",
    "frontier",
    "seeds",
    "weights",
    "max_probes",
    "explore",
    "on_defer",
    "tools",
  ])
    assert.equal(setup[k], baseline[k]);
  assert.equal(setup.rustfs, false);
  const rows = index(lines(dir + "rows.jsonl"));
  const scores = index(lines(dir + "graded/scores.jsonl"));
  assert.equal(rows.size, 150);
  for (const [i, q] of refs.entries())
    details[i][mode] = audit(q, mode, rows.get(q.id), scores.get(q.id).local);
}
function aggregate(group) {
  const count = (fn) => group.filter(fn).length;
  const sum = (fn) => group.reduce((n, r) => n + fn(r), 0);
  const reference = {};
  for (const s of ["candidates", "anchors", "one", "two", "slice"]) {
    reference[s] = {
      exact: count((r) => r.reference[s].exact),
      any: count((r) => r.reference[s].hits > 0),
      mentioned: count((r) => r.mentions[s] > 0),
      allMentioned: count((r) => r.mentions[s] === r.expected),
    };
  }
  const out = { questions: group.length, reference };
  for (const m of modes) {
    const stages = {};
    const flags = {};
    for (const r of group) {
      const v = r[m];
      stages[v.stage] = (stages[v.stage] ?? 0) + 1;
      for (const [k, b] of Object.entries(v))
        if (typeof b === "boolean") flags[k] = (flags[k] ?? 0) + Number(b);
    }
    const pendingWithin = {};
    for (const k of [2, 4, 8, 16, 32])
      pendingWithin[k] = count(
        (r) => r[m].retainedRank != null && r[m].retainedRank <= k,
      );
    out[m] = {
      stages,
      ...flags,
      pendingWithin,
      proposals: sum((r) => r[m].distinctProposals),
      checks: sum((r) => r[m].verifiedCount),
    };
  }
  return out;
}
const { catalog, frontier, seeds, weights } = JSON.parse(
  read("observed/base/setup.json"),
);
const summary = {
  inputs: {
    catalog,
    frontier,
    seeds,
    weights,
    questions: refs.length,
    triples: triples.length,
    anchors: refs.reduce((n, q) => n + q.anchors, 0),
    repaired: refs.filter((q) => q.repaired).length,
    distinctSparql: plans.size,
    verifiedLiveRows: checked,
  },
  all: aggregate(details),
};
for (const type of ["single", "other", "ask"])
  summary[type] = aggregate(details.filter((r) => r.type === type));
summary.iri = aggregate(details.filter((r) => r.iri));
summary.singleReproducible = aggregate(
  details.filter((r) => r.type === "single" && r.reference.slice.exact),
);
mkdirSync(dest, { recursive: true });
writeFileSync(
  join(dest, "summary.json"),
  JSON.stringify(summary, null, 2) + "\n",
);
writeFileSync(
  join(dest, "questions.jsonl.gz"),
  gzipSync(details.map((r) => JSON.stringify(r) + "\n").join(""), { level: 9 }),
);
console.log(summary.inputs);
for (const m of modes) console.log(m, summary.all[m].stages);
