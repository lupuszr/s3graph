// Cross-check archived paired measurements without re-running inference.
import { strict as assert } from "node:assert";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const [dir, earlier] = process.argv.slice(2);
assert(dir, "usage: node check-transitions.mjs REPORT_DIR [EARLIER_CONTROL]");
const read = name => readFileSync(resolve(dir, name));
const disk = JSON.parse(read("disk.json"));
const s3 = JSON.parse(read("rustfs.json"));
const prior = earlier && JSON.parse(readFileSync(earlier)).report;
assert.deepEqual(disk.training,s3.training);
assert.equal(s3.common.rustfs,true);
assert.deepEqual(disk.common,{...s3.common,rustfs:false});
assert.deepEqual(disk.comparisons,s3.comparisons);
for(const [file,kind] of [["pairwise","native"],["imitation","imitation"]]) {
  const hash=createHash("sha256").update(read(file+".json")).digest("hex");
  assert.equal(hash,s3.training[kind].checkpoint);
}
const a=JSON.parse(read("pairwise.json")), b=JSON.parse(read("imitation.json"));
assert.deepEqual(a.route,b.route);
assert.deepEqual(a.fact,b.fact);
assert.notDeepEqual(a.action,b.action);
let checked=0, previous=0;
const arms=["rules","native","imitation","defer","ablated","nativeBare","imitationBare","deferBare"];
for(const k of arms) {
  const s=s3.result[k], d=disk.result[k];
  assert.equal(s.questions.length,150);
  assert.equal(d.questions.length,150);
  assert.equal(s.costs.reads,s.costs.gets);
  assert.deepEqual(d.costs,{...s.costs,gets:0});
  for(const [i,q] of s.questions.entries()) {
    assert.equal(q.gets,q.reads);
    assert.deepEqual(d.questions[i],{...q,gets:0},k+" "+q.id);
    if(prior && ["rules","ablated"].includes(k)) {
      const old=prior[k].questions[i];
      assert.equal(old.id,q.id);
      assert.equal(old.answerSha256,q.answer);
      assert.equal(old.querySha256,q.query);
      previous++;
    }
    checked++;
  }
}
console.log({checked,previous});
