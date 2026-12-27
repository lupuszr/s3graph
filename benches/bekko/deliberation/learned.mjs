// Grade-paired comparison of the six frozen Rust walk policies. No model runs here.
import { strict as assert } from "node:assert";
import { readFileSync as read } from "node:fs";
import { resolve } from "node:path";
import { createHash } from "node:crypto";

const [dir, weights, manifest, repeat] = process.argv.slice(2);
assert(manifest, "usage: node learned.mjs TRIAL WEIGHTS ROUTES_MANIFEST [REVERSED_TRIAL]");
const arms = ["base", "context", "memory", "value", "online", "all"];
const json = path => JSON.parse(read(path, "utf8"));
const lines = path => read(path, "utf8").trim().split("\n").map(x => JSON.parse(x));
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const hash = value => sha(JSON.stringify(value));
const fit = json(resolve(weights, "fit.json"));
const routes = json(manifest);
const sum = (rows, f) => rows.reduce((n, q) => n + Number(f(q)), 0);
const ids = rows => rows.map(q => q.id);
const local = routes.catalog === "40f669e9e4e5c5b476a7267406ebc688ac018f31ca8b6846eda69a48af994b89";
const catalog = local ? routes.catalog : "3e303c263a8e327c7996580ab6694609d4c056ea5056c2b790f3f0443fbbc111";
const labels = local ? "0481ba5c07dac9a4f473f761702698e8d0ff9987bd2942335b88ce123e40a23b"
  : "26f3534230f15481c1ae5938b2bdfff7724e80c2956ce82fd15fea1934701fdc";
assert.equal(routes.catalog, catalog);
assert.equal(routes.terms, local ? 1150 : 1169);
assert.equal(routes.postings, local ? 2353 : 299340);
assert.notEqual(fit.catalog, catalog);
assert.equal(fit.training, 268);
assert.equal(fit.validation_excluded, 78);
assert.equal(fit.initial_walks, 1072);
for (const arm of arms.slice(1)) {
  const path = resolve(weights, arm + ".json");
  assert.equal(sha(read(path)), fit[arm].sha256);
  const w = json(path);
  assert.equal(w.mode.toLowerCase(), arm);
  assert.equal(w.base, fit.base);
  assert.equal(w.version, "s3graph-walk-1");
}
let conditions, questions;
function trial(path, reverse) {
  const order = lines(resolve(path, "arms.jsonl"));
  assert.deepEqual(order.map(r => r.arm), reverse ? [...arms].reverse() : arms);
  const result = {};
  for (const [i, run] of order.entries()) {
    const arm = run.arm, file = name => resolve(path, arm, name);
    assert.equal(run.labels, labels);
    assert.equal(read(file("complete"), "utf8").trim(), "ok");
    const { us, shared_setup, extension, io, ...common } = json(file("setup.json"));
    assert.equal(shared_setup, i > 0);
    conditions ??= common;
    assert.deepEqual(common, conditions);
    assert.equal(common.seeds, routes.seeds);
    assert.equal(common.frontier, routes.frontier);
    assert.equal(common.catalog, catalog);
    for (const key of ["postings", "terms", "retained_bytes"]) assert.equal(common.entity[key], routes[key]);
    assert.equal(common.entity.prepared, routes.digest);
    assert.equal(common.rustfs, !local);
    assert.equal(common.sections, local ? 151 : 3080);
    assert.equal(common.decisions.model, fit.base);
    assert.equal(common.weights, fit.path_policy);
    assert(common.decisions.live && common.question_heuristics && common.predicates);
    assert.equal(io.cache_limit_bytes, 64 * 1024 * 1024);
    assert.equal(io.cache_bytes, 0);
    assert.deepEqual([common.max_gets, common.max_bytes, common.max_probes, common.seconds],
      [8192, 256 * 1024 * 1024, 64, 90]);
    assert.deepEqual(common.routing, {batch_expansion:true, choose_first:true, direct_first:true,
      exploration_reads:128, verified_exit:true});
    if (arm === "base") assert.equal(extension, null);
    else {
      assert.equal(extension.digest, fit[arm].sha256);
      assert.equal(extension.mode.toLowerCase(), arm);
      assert.equal(extension.vector_bytes > 0, ["context", "all"].includes(arm));
    }
    const rows = lines(file("rows.jsonl")), scores = lines(file("graded/scores.jsonl"));
    const grade = json(file("graded/summary.json"));
    assert.equal(rows.length, 150);
    assert.equal(new Set(ids(rows)).size, 150);
    questions ??= ids(rows);
    assert.deepEqual(ids(rows), questions);
    assert.deepEqual(ids(scores), questions);
    const stops = {};
    const cases = rows.map((q, k) => {
      const {f1, exact} = scores[k].local;
      assert(f1 >= 0 && f1 <= 1 && typeof exact === "boolean");
      assert.equal(q.io.gets, q.cost.gets);
      assert(q.io.gets <= common.max_gets && q.cost.bytes <= common.max_bytes);
      assert(q.cost.probes <= common.max_probes);
      assert(q.directions.inventory_reads + q.directions.page_reads <= common.routing.exploration_reads);
      assert.equal(q.learned === undefined, arm === "base");
      assert(q.stop && Array.isArray(q.answers));
      stops[q.stop] = (stops[q.stop] ?? 0) + 1;
      return { id:q.id, exact, f1, stop:q.stop, review:q.review_used,
        answer:hash([...new Set(q.answers)].sort()), trace:hash(q.exploration.events),
        query:hash(q.query ?? q.candidate_query ?? null), size:q.answers.length, learned:q.learned,
        probes:q.cost.probes, reads:q.io.reads, gets:q.io.gets, bytes:q.io.bytes,
        decoded:q.io.decoded, us:q.us, modelUs:q.cost.model_us, rss:q.rss };
    });
    const totals = Object.fromEntries(["probes","gets","reads","bytes","decoded","modelUs","review"]
      .map(key => [key, sum(cases, q => q[key])]));
    const calls = Array.from({length:6}, (_, k) => sum(cases, q => q.learned?.[k] ?? 0));
    for (const [k, name] of ["context","memory","value","online"].entries())
      assert.equal(calls[k+1] > 0, arm === name || arm === "all");
    const ms = cases.map(q => q.us / 1000).sort((a,b) => a-b);
    const metrics = {seconds:sum(cases,q => q.us) / 1e6, p50Ms:(ms[74]+ms[75])/2, p95Ms:ms[142],
      sampledRss:Math.max(...cases.map(q => q.rss)) || null, wallSeconds:run.seconds,
      sharedSetup:shared_setup, openMs:us/1000, openGets:io.gets, openBytes:io.bytes};
    assert.equal(grade.local.questions, 150);
    assert.equal(grade.local.exact, sum(cases,q => q.exact));
    assert(Math.abs(grade.local.macro_f1 - sum(cases,q => q.f1)*100/150) < 1e-7);
    result[arm] = { ...grade.local, planned:grade.planned, stops, totals, calls, extension, metrics, cases };
  }
  return result;
}
// Paired resampling of question IDs estimates sensitivity to this small test set.
function interval(deltas) {
  let s = 27;
  const draw = () => {
    s ^= s << 13;
    s ^= s >>> 17;
    s ^= s << 5;
    return Math.floor((s >>> 0) / 2 ** 32 * deltas.length);
  };
  const diffs = Array.from({length:10000}, () =>
    sum(deltas, () => deltas[draw()]) * 100 / deltas.length).sort((a,b) => a-b);
  return [diffs[249], diffs[9749]];
}
const result = trial(dir, false);
if (repeat) {
  const check = trial(repeat, true);
  const deterministic = arm => arm.cases.map(({us, modelUs, rss, ...q}) => q);
  for (const name of arms) {
    assert.deepEqual(deterministic(result[name]), deterministic(check[name]));
    result[name].reverse = check[name].metrics;
  }
}
const paired = {};
for (const name of arms.slice(1)) {
  const r = result[name], b = result.base;
  const changed = f => ids(r.cases.filter((q, k) => f(q, b.cases[k])));
  const d = r.cases.map((q, k) => q.f1 - b.cases[k].f1);
  paired[name] = { f1Points:r.macro_f1-b.macro_f1, interval:interval(d),
    gained:changed((q,p) => q.exact && !p.exact), lost:changed((q,p) => !q.exact && p.exact),
    improved:changed((q,p) => q.f1 > p.f1), declined:changed((q,p) => q.f1 < p.f1),
    answers:changed((q,p) => q.answer !== p.answer), traces:changed((q,p) => q.trace !== p.trace),
    plans:changed((q,p) => q.query !== p.query), reviews:changed((q,p) => q.review !== p.review),
    requests:r.totals.gets-b.totals.gets, seconds:r.metrics.seconds-b.metrics.seconds };
}
console.log(JSON.stringify({labels, conditions, setup:{seconds:routes.seconds, bytes:routes.bytes,
  reads:routes.mirror.reads, readBytes:routes.mirror.bytes}, result, paired}, null, 2));
