// Recompute paired grades, fitted-policy invariants and training rewards offline.
import { strict as assert } from "node:assert";
import { readFileSync as read } from "node:fs";
import { resolve } from "node:path";
import { createHash } from "node:crypto";
import { gunzipSync } from "node:zlib";

const root = process.argv[2] ?? "evidence/zipper-learning";
const path = f => resolve(root, f);
const load = f => JSON.parse(read(path(f), "utf8"));
const sha = f => createHash("sha256").update(read(path(f))).digest("hex");
const fit = load("fit.json");
const approx = (a, b) => assert(Math.abs(a-b) < 1e-6, `${a} vs ${b}`);
const sum = (rows, f) => rows.reduce((s,q) => s+Number(f(q)),0);
const models = ["context","memory","value","online","all"];
const order = ["base", ...models];
assert.equal(sha("../zipper-transitions/imitation.json"), fit.base);
const ref = load("context.json");
assert.equal(fit.training, 268);
assert.equal(fit.validation_excluded, 78);
assert.equal(fit.route_menus, fit.training);
let trajectoryIds;
for (const name of models) {
  const w = load(name+".json");
  assert.equal(sha(name+".json"), fit[name].sha256);
  assert.equal(w.mode.toLowerCase(), name);
  assert.equal(w.base, fit.base);
  for (const k of ["memory","critic","neighborhood"]) assert.deepEqual(w[k],ref[k]);
  if (!["online","all"].includes(name)) {
    assert(w.actor.flat().every(v => v === 0));
    continue;
  }
  assert(w.actor.flat().some(v => v !== 0));
  const file = gunzipSync(read(path(name+".jsonl.gz"))).toString("utf8");
  const walks = file.trim().split("\n").map(x => JSON.parse(x));
  assert.equal(walks.length,fit[name].walks);
  assert.equal(walks.length,fit.training*fit.epochs*fit.samples);
  const ids = walks.map(w => [w.epoch,w.id]);
  trajectoryIds ??= ids;
  assert.deepEqual(trajectoryIds, ids);
  let differentF1 = 0, differentReward = 0;
  const groups = new Set();
  for (let i=0; i<walks.length; i+=fit.samples) {
    const b = walks.slice(i, i+fit.samples);
    const key = x => x.epoch+"/"+x.id;
    assert(b.every(w => key(w) === key(b[0])));
    groups.add(key(b[0]));
    differentF1 += Number(new Set(b.map(w => w.f1)).size > 1);
    differentReward += Number(new Set(b.map(w => w.reward)).size > 1);
    for (const w of b)
      approx(w.reward,w.f1-0.03*Math.min(1,w.probes/64)-0.02*Math.min(1,w.reads/128));
  }
  assert.equal(groups.size,fit.training*fit.epochs);
  assert.equal(differentF1,fit[name].f1_batches);
  assert.equal(differentReward,fit[name].reward_batches);
  approx(fit[name].mean_reward,sum(walks,w=>w.reward)/walks.length);
}
const control = load("control.json");
const baseline = load("../zipper-transitions/disk.json").result.imitation.questions;
const ids = baseline.map(q => q.id);
for (const [i,q] of baseline.entries()) {
  for (const key of ["answer","query","trace","f1","stop","reads","id","bytes"])
    assert.equal(q[key],control.result.base.cases[i][key]);
}
function audit(report, rustfs) {
  const {conditions:c, result:r, paired} = report;
  assert.equal(c.rustfs, rustfs);
  assert.equal(c.sections,rustfs?3080:151);
  assert.equal(c.entity.postings,rustfs?299340:2353);
  assert.equal(c.decisions.model,fit.base);
  assert.equal(c.weights,fit.path_policy);
  assert.equal(c.routing.exploration_reads,128);
  for (const name of order) {
    const arm = r[name], rows = arm.cases;
    assert.equal(rows.length,150);
    assert.deepEqual(rows.map(q=>q.id),ids);
    assert.equal(sum(rows,q=>q.exact),arm.exact);
    approx(sum(rows,q=>q.f1)*100/rows.length,arm.macro_f1);
    approx(sum(rows,q=>q.us)/1e6, arm.metrics.seconds);
    for (const key of ["reads","gets","bytes","decoded","modelUs","probes","review"])
      assert.equal(sum(rows,q=>q[key]),arm.totals[key]);
    assert.equal(arm.totals.gets,rustfs?arm.totals.reads:0);
    if (name === "base") continue;
    assert.equal(arm.extension.digest,fit[name].sha256);
    for (const [index, active] of models.slice(0,4).entries()) {
      assert.equal(sum(rows,q=>q.learned[index+1]),arm.calls[index+1]);
      assert.equal(arm.calls[index+1]>0,name===active||name==="all");
    }
    const diff = f => rows.filter((q,i)=>f(q,r.base.cases[i])).map(q=>q.id);
    const d = paired[name];
    assert.deepEqual(d.gained,diff((q,b)=>q.exact&&!b.exact));
    assert.deepEqual(d.lost,diff((q,b)=>!q.exact&&b.exact));
    assert.deepEqual(d.improved,diff((q,b)=>q.f1>b.f1));
    assert.deepEqual(d.declined,diff((q,b)=>q.f1<b.f1));
    assert.deepEqual(d.answers,diff((q,b)=>q.answer!==b.answer));
    assert.deepEqual(d.traces,diff((q,b)=>q.trace!==b.trace));
    approx(d.f1Points,arm.macro_f1-r.base.macro_f1);
  }
  console.log(c.sections, "sections verified,", order.length*ids.length, "graded question runs");
}
audit(control,false);
if (!process.argv.includes("--control-only")) audit(load("full.json"),true);
