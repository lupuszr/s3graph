import { strict as assert } from "node:assert";
import fs from "node:fs";
import path from "node:path";

const [dir,out] = process.argv.slice(2);
assert(dir && out, "Usage: node path-plans.mjs RUNS OUTPUT");
const load = file => fs.readFileSync(path.join(dir,file),"utf8").trim();
const plans = [];
function check(variant,width) {
  const dataBytes=load(variant+"-"+width+".diag").split("\n").map(JSON.parse).find(entry=>entry.data_bytes).data_bytes;
  for (const style of ["slash","explicit"]) {
    const {answer,metrics} = JSON.parse(load(variant+"-"+width+"-"+style+".plan"));
    assert.deepEqual(answer.Select.vars,["id"]);
    assert.deepEqual(answer.Select.rows.map(([v])=>v).sort(),
      Array.from({length:width},(_,i)=>"<urn:v:"+(5_000_001+i)+">"));
    assert.equal(metrics.planner_requested,"hypergraph");
    assert.equal(metrics.executor_used==="batch-path",variant.includes("d"));
    console.log(width,variant,style,metrics.planner_used,metrics.executor_used,metrics.fallback_reason??"-",
      metrics.unprofiled_leaves,metrics.calls,dataBytes);
    plans.push({variant,style,width,depth:5,verified:width,dataBytes,metrics});
  }
}
for (const v of ["original","a","b","c","ab","ac","d","abcd"]) check(v,256);
for (const v of ["original","abcd"]) check(v,10000);
fs.mkdirSync(out,{recursive:true});
fs.writeFileSync(path.join(out,"plans.jsonl"),plans.map(p=>JSON.stringify(p)).join("\n")+"\n");
