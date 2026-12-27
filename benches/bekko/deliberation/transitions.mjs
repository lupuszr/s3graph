// Audit the same controls across opposite execution orders. Post-grading only.
import { strict as assert } from "node:assert";
import { readFileSync as read } from "node:fs";
import { resolve } from "node:path";
import { createHash } from "node:crypto";

const [forward,reverse,baseFit,imitationFit,...repeats] = process.argv.slice(2);
assert(imitationFit && repeats.length%2===0,
  "usage: node transitions.mjs FORWARD REVERSE PAIR_FIT IMITATION_FIT [FORWARD2 REVERSE2 ...]");
const json = f => JSON.parse(read(f,"utf8"));
const training = {native:json(baseFit),imitation:json(imitationFit)};
const sha = v => createHash("sha256").update(JSON.stringify(v)).digest("hex");
const keys = ["catalog","seeds","frontier","sections","weights","rustfs","max_bytes","max_gets",
  "max_probes","fanout","tools","arm","turns","branch_check","on_defer","seconds","explore",
  "routing","deliberation","predicates","policy_vector_bytes"];
const arms = {
  rules:"bekko",native:"native",imitation:"imitation",defer:"defer",
  ablated:"bekko",nativeBare:"native",imitationBare:"imitation",deferBare:"defer"
};
const checks = {bekko:"1a27d9ce0f44ddb8e3247aec245e3c05e2425996d5ff0def114a093c58c464de",
  defer:"defer",native:training.native.checkpoint,imitation:training.imitation.checkpoint};
assert.equal(training.native.demonstration_menus,0);
assert(training.imitation.demonstration_menus>0);
for (const key of ["split","seed","epochs","train","walks","decisions","questions","weights","encoder","route","fact"])
  assert.deepEqual(training.native[key],training.imitation[key]);
let common, ids;
function trial(path,name) {
  const file = f => resolve(path,name,f);
  const lines = f => read(file(f),"utf8").trim().split("\n").map(l=>JSON.parse(l));
  assert.equal(read(file("complete"),"utf8").trim(),"ok");
  const s=json(file("setup.json")), p=json(file("profile.json")), scores=lines("graded/scores.jsonl");
  const kind=arms[name];
  assert.equal(s.question_heuristics,!name.endsWith("Bare") && name!=="ablated");
  assert(!s.exact_mentions && s.decisions.live);
  assert.equal(p.startup.checkpoint,checks[kind]);
  assert.equal(s.decisions.model,kind==="bekko"?"bekko-v0:17m":checks[kind]);
  assert.equal(s.weights,training.native.weights);
  const conditions={...Object.fromEntries(keys.map(k=>[k,s[k]])),decisionOptions:s.decisions.options,
    cache:s.io.cache_limit_bytes,terms:s.entity.terms,postings:s.entity.postings};
  common??=conditions;
  assert.deepEqual(common,conditions);
  const rows=lines("rows.jsonl");
  const order=rows.map(q=>q.id);
  ids??=order;
  assert.equal(rows.length,150);
  assert.equal(new Set(order).size,150);
  assert.deepEqual(order,ids);
  assert.deepEqual(order,scores.map(q=>q.id));
  const questions=rows.map((q,i)=>{
    assert.equal(q.io.gets,q.cost.gets);
    assert(q.io.gets<=s.max_gets && q.cost.bytes<=s.max_bytes && q.cost.probes<=s.max_probes);
    assert(q.directions.inventory_reads+q.directions.page_reads<=s.routing.exploration_reads);
    assert(["Drained","Probes","Verified","Exploration"].includes(q.stop));
    return {id:q.id,exact:scores[i].local.exact,f1:scores[i].local.f1,stop:q.stop,
      answer:sha([...new Set(q.answers)].sort()),query:sha(q.query??q.candidate_query??null),
      trace:sha(q.exploration.events),review:q.review_used,reads:q.cost.http+q.cost.reads,gets:q.io.gets,bytes:q.io.bytes};
  });
  const sum = f => rows.reduce((n,q)=>n+Number(f(q)),0);
  const times=rows.map(r=>r.us).sort((a,b)=>a-b);
  const local=json(file("graded/summary.json")).local;
  assert.equal(local.exact,questions.filter(q=>q.exact).length);
  assert(Math.abs(local.macro_f1-questions.reduce((n,q)=>n+q.f1,0)*100/150)<1e-6);
  const metrics={totalMs:sum(r=>r.us)/1000,p50Ms:(times[74]+times[75])/2000,p95Ms:times[142]/1000,
    decisionMs:sum(r=>r.cost.model_us)/1000,clientKiB:p.rssKiB||null,workerKiB:p.stats.usage.maxRSS,
    openMs:s.us/1000,openGets:s.io.gets,openBytes:s.io.bytes,wallSeconds:p.wall};
  const costs={calls:p.stats.calls,votes:p.stats.votes,delegations:p.stats.handoffs,finishes:sum(q=>q.exploration.answers),
    reviewed:sum(q=>q.review_used),follows:sum(q=>q.exploration.follows),back:sum(q=>q.exploration.returns),
    gets:sum(q=>q.io.gets),reads:sum(q=>q.cost.reads),bytes:sum(q=>q.io.bytes),probes:sum(q=>q.cost.probes)};
  return {questions,metrics,costs,local};
}

const result={};
for (const name in arms) {
  const a=trial(forward,name);
  const runs=[a.metrics];
  for(const dir of [reverse,...repeats]) {
    const b=trial(dir,name);
    assert.deepEqual(a.questions,b.questions,name+" different answers, queries, navigation or I/O across runs");
    assert.deepEqual(a.costs,b.costs);
    runs.push(b.metrics);
  }
  result[name]={...a.local,costs:a.costs,runs,questions:a.questions};
}
function changes(x,y) {
  const a=result[x].questions,b=result[y].questions;
  const diff = f => a.filter((q,i)=>f(q,b[i])).map(q=>q.id);
  return {gains:diff((q,r)=>q.exact&&!r.exact),losses:diff((q,r)=>!q.exact&&r.exact),
    improved:diff((q,r)=>q.f1>r.f1),worsened:diff((q,r)=>q.f1<r.f1),
    changedAnswers:diff((q,r)=>q.answer!==r.answer),changedTrace:diff((q,r)=>q.trace!==r.trace).length};
}
const comparisons={};
for (const suffix of ["","Bare"]) {
  for (const kind of ["native","imitation"]) {
    for (const baseline of [suffix?"ablated":"rules","defer"+suffix]) {
      comparisons[kind+suffix+"-"+baseline]=changes(kind+suffix,baseline);
    }
  }
}
console.log(JSON.stringify({training,common,comparisons,result},null,2));
