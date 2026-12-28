// Check archived, anonymized reports without any DBpedia files or model runtime.
import { strict as assert } from "node:assert";
import { readFileSync as read } from "node:fs";
import { createHash } from "node:crypto";

const root = new URL("../../../evidence/", import.meta.url);
const load = name => read(new URL(name, root));
const json = name => JSON.parse(load(name));
const sum = (rows, fn) => rows.reduce((s, r) => s + Number(fn(r)), 0);
const close = (a,b) => assert(Math.abs(a-b) < 1e-8, `${a} != ${b}`);
const fit = json("zipper-recall/training.json");
const model = load("zipper-recall/answer.json");
assert.equal(createHash("sha256").update(model).digest("hex"), fit.model);
assert.equal(model.length, fit.bytes);
assert.equal(fit.fit, 268);
assert.equal(fit.direction_labels, 199);
const groups = process.argv.slice(2);
for (const group of groups.length ? groups : ["control", "full"]) {
  assert(["control", "full"].includes(group));
  const { conditions, retrieval, result, fit: trained, posthoc } = json(`zipper-recall/${group}.json`);
  const previous = json(`zipper-predicates/${group}.json`).result.index.cases;
  assert.deepEqual(trained, fit);
  assert.equal(conditions.rustfs, group === "full");
  assert.equal(conditions.sections, group === "full" ? 3080 : 151);
  assert.equal(retrieval.seeds, conditions.seeds);
  assert.equal(retrieval.model, JSON.parse(model).encoder);
  assert.deepEqual(Object.keys(result), ["baseline","keep","beam","pool","judge","combined","repeat"]);
  assert.equal(new Set(result.baseline.cases.map(x=>x.id)).size,150);
  for (const [name, arm] of Object.entries(result)) {
    const enabled = key => name === key || name === "combined";
    const cases = arm.cases;
    assert.equal(arm.questions,150);
    assert.equal(cases.length,150);
    for (const [i,q] of cases.entries()) {
      assert.equal(q.id,previous[i].id);
      if (["baseline","repeat"].includes(name)) {
        assert.equal(q.answer,previous[i].answer);
        assert.equal(q.query,previous[i].query);
      }
      assert(q.anchors <= (enabled("pool") ? 32 : 10));
      assert(q.peak <= (enabled("beam") ? 3 : 0));
      assert(q.probes <= 64 && q.explorationReads <= 128 && q.gets <= 8192);
      assert(q.bytes <= 268435456);
      assert(q.hits <= Math.min(q.expected,q.n));
      close(q.r,q.hits/(q.expected || 1));
      close(q.p,q.hits/(q.n || 1));
      close(q.f1,2*q.hits/(q.n + q.expected || 1));
    }
    for (const [k,v] of Object.entries(arm.totals)) assert.equal(v,sum(cases,q=>q[k]));
    for (const [k,v] of [["precision","p"],["recall","r"],["macro_f1","f1"]]) {
      close(arm[k],sum(cases,q=>q[v])/1.5);
    }
    assert.equal(arm.exact,sum(cases,q=>q.exact));
    assert.equal(arm.any,sum(cases,q=>q.hits>0));
    assert.equal(!!arm.totals.kept,enabled("keep"));
    assert.equal(!!arm.totals.beam,enabled("beam"));
    assert.equal(!!arm.totals.model,enabled("judge"));
    assert.equal(arm.totals.anchors > result.baseline.totals.anchors,enabled("pool"));
    if (arm.paired) {
      close(arm.paired.recall.change,arm.recall-result.baseline.recall);
      close(arm.paired.f1.change,arm.macro_f1-result.baseline.macro_f1);
    }
  }
  assert.deepEqual(posthoc.singles, ["baseline","keep","beam","pool","judge"]);
  for (const [key, metric, scale] of [["r","maximumRecall",1.5],["f1","maximumF1",1.5],["exact","maximumExact",1]]) {
    const best = previous.map((_,i) => Math.max(...posthoc.singles.map(k => Number(result[k].cases[i][key]))));
    close(posthoc[metric],sum(best,x=>x)/scale);
  }
  console.log(group, "verified", 7*150, "graded questions");
}
