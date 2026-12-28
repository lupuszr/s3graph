// Usage: node recall.mjs TRIAL TRAINING_RECEIPT POOL SEEDS [TIMING_JSONL]
// Only consume completed, paired runs. Anonymous answer digests keep equality
// checks reproducible without redistributing the RDF or the test questions.
import { strict as assert } from "node:assert";
import { createHash } from "node:crypto";
import { readFileSync as read, existsSync } from "node:fs";
import { resolve } from "node:path";

const [dir, receipt, pool, seeds, timing] = process.argv.slice(2);
assert(seeds, "expected trial directory, training receipt, pool and frozen seeds");
const json = p => JSON.parse(read(p, "utf8"));
const lines = p => read(p, "utf8").trim().split("\n").map(x=>JSON.parse(x));
const digest = b => createHash("sha256").update(b).digest("hex");
const sum = (a, fn) => a.reduce((n,x,i) => n+Number(fn(x,i)), 0);
const seedsIn = lines(seeds);
const wide = lines(pool);
const fit = json(receipt);
const poolHash = digest(read(pool));
const arms = ["baseline","keep","beam","pool","judge","combined"];
if (existsSync(resolve(dir, "repeat"))) arms.push("repeat");
const times = timing ? lines(timing) : [];
if (timing) assert.deepEqual(times.map(t=>t.arm),arms);
assert.equal(wide.length,150);
assert.equal(seedsIn.length,150);
assert.equal(new Set(wide.map(q=>q.id)).size,150);
for (const [i, q] of wide.entries()) {
  const seed = seedsIn[i];
  assert(q.hits.length <= 64 && seed.hits.length <= 10);
  for (const key of ["id","catalog","frontier","model"]) assert.equal(q[key],seed[key]);
  for (const [j,h] of seed.hits.entries()) {
    const hit = q.hits[j];
    for (const key of ["position","evidence","iri"]) assert.deepEqual(h[key],hit[key]);
    for (const key of ["score","cosine"]) assert(Math.abs(h[key]-hit[key]) < 1e-4);
  }
}
function resources(arm) {
  if (timing) return times.find(r=>r.arm===arm);
  const profile=read(resolve(dir,arm+".log"),"utf8");
  const gnu = profile.match(/^([\d.]+) ([\d.]+) ([\d.]+) (\d+)$/m);
  if (gnu) {
    const [,seconds,user,system,kib] = gnu.map(Number);
    return {seconds,user,system,rss:kib*1024};
  }
  const [,seconds,user,system]=profile.match(/([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys/).map(Number);
  const [,rss]=profile.match(/(\d+)\s+maximum resident set size/).map(Number);
  return {seconds,user,system,rss};
}
// Paired resampling of questions, matching the earlier predicate experiment.
function paired(rows, key) {
  let seed=27;
  const delta=rows.map((q,i)=>q[key]-result.baseline.cases[i][key]);
  const samples=Array.from({length:10000},()=>{
    let total=0;
    for(let j=0;j<delta.length;j++){
      seed^=seed<<13; seed^=seed>>>17; seed^=seed<<5;
      total+=delta[Math.floor((seed>>>0)/2**32*delta.length)];
    }
    return total*100/delta.length;
  }).sort((a,b)=>a-b);
  const ids=sign=>rows.filter((q,i)=>Math.sign(delta[i])===sign).map(q=>q.id);
  return {change:sum(delta,x=>x)*100/delta.length,interval:[samples[249],samples[9749]],better:ids(1),worse:ids(-1)};
}
let conditions;
const result={};
for(const arm of arms) {
  const file=name=>resolve(dir,arm,name);
  assert.equal(read(file("complete"),"utf8").trim(),"ok");
  const {io,us,recall,...common}=json(file("setup.json"));
  conditions??=common;
  assert.deepEqual(common,conditions);
  assert.equal(common.seeds,digest(read(seeds)));
  assert.equal(common.frontier,wide[0].frontier);
  assert.equal(common.catalog,wide[0].catalog);
  assert.equal(common.sections,common.rustfs ? 3080:151);
  assert.equal(common.max_probes,64);
  assert.equal(common.routing.exploration_reads,128);
  assert.equal(common.max_gets,8192);
  assert.equal(common.max_bytes,256*1024**2);
  assert.equal(common.seconds,90);
  assert.equal(io.cache_limit_bytes,64*1024**2);
  assert(common.predicate_sha256 && common.extension.mode==="All");
  const active=name=>arm===name||arm==="combined";
  if(arm==="baseline"||arm==="repeat")assert.equal(recall,undefined);
  else assert.deepEqual(recall,{beam:active("beam")?3:null,retain:active("keep"),pool:active("pool")?poolHash:null,answer_model:active("judge")?fit.model:null});
  const raw=lines(file("rows.jsonl"));
  const grades=lines(file("graded/scores.jsonl"));
  assert.equal(raw.length,150);
  assert.equal(grades.length,150);
  const cases=raw.map((q,i)=>{
    const g=grades[i];
    assert.equal(q.id,g.id);
    assert.equal(q.id,wide[i].id);
    assert(q.cost.probes<=64 && q.io.gets<=common.max_gets && q.io.bytes<=common.max_bytes);
    const d=q.directions;
    assert(d.page_reads+d.inventory_reads<=128);
    assert((d.beam_peak??0)<=(active("beam")?3:0));
    const a=q.recall;
    const count=active("pool")?Math.min(32,wide[i].hits.length):seedsIn[i].hits.length;
    if(recall)assert.equal(q.anchors,count);
    return {id:q.id,shape:g.shape,expected:g.answers,...g.local,answer:digest(JSON.stringify([...new Set(q.answers)].sort())),
      query:digest(JSON.stringify(q.query??q.candidate_query??null)),review:q.review_used,us:q.us,stop:q.stop,
      reads:q.io.reads,gets:q.io.gets,bytes:q.io.bytes,decoded:q.io.decoded,probes:q.cost.probes,
      anchors:count,kept:a?.kept??0,skipped:a?.skipped??0,supported:a?.supported??0,extra:a?.extra_checks??0,switched:a?.switched??false,
      rescored:a?.rescored??0,model:a?.model_checks??0,beam:d.beam_foci??0,peak:d.beam_peak??0,
      beamPages:d.beam_pages??0,walkFollows:q.navigation.followed,modelFollows:q.exploration.follows,returns:q.exploration.returns,
      explorationReads:d.page_reads+d.inventory_reads};
  });
  const info=json(file("graded/summary.json")).local;
  for (const [k,v] of [["precision","p"],["recall","r"],["macro_f1","f1"]]) assert(Math.abs(sum(cases,x=>x[v])/1.5-info[k])<1e-8);
  assert.equal(info.exact,sum(cases,q=>q.exact));
  assert.equal(info.any,sum(cases,q=>q.hits>0));
  const fields=["us","reads","gets","bytes","decoded","probes","n","hits","review","anchors","kept",
    "skipped","supported","extra","rescored","switched","model","beam","beamPages","walkFollows",
    "modelFollows","returns","explorationReads"];
  const totals=Object.fromEntries(fields.map(k=>[k,sum(cases,q=>q[k])]));
  assert.equal(!!totals.kept,active("keep"));
  assert.equal(!!totals.model,active("judge"));
  assert.equal(!!totals.beam,active("beam"));
  const ids=fn=>cases.filter((q,i)=>fn(q,result.baseline.cases[i])).map(q=>q.id);
  const pairedScores=arm==="baseline"?null:{f1:paired(cases,"f1"),recall:paired(cases,"r"),
    gainedExact:ids((q,b)=>q.exact&&!b.exact),lostExact:ids((q,b)=>!q.exact&&b.exact),
    changed:ids((q,b)=>q.answer!==b.answer),queries:ids((q,b)=>q.query!==b.query),
    changedIO:ids((q,b)=>q.gets!==b.gets||q.bytes!==b.bytes||q.reads!==b.reads)};
  const durations=cases.map(q=>q.us).sort((a,b)=>a-b);
  const counts=Object.create(null);
  for (const q of cases) counts[q.stop]=(counts[q.stop]??0)+1;
  const metrics={median_us:(durations[74]+durations[75])/2,p95_us:durations[142],wideBeam:cases.filter(q=>q.peak>=2).length,atLimit:cases.filter(q=>q.explorationReads>=128).length};
  result[arm]={...info,metrics,totals,stops:counts,setup:{us,gets:io.gets,bytes:io.bytes},process:resources(arm),paired:pairedScores,cases};
}
const retrieval={pool:poolHash,seeds:digest(read(seeds)),model:wide[0].model,hits:sum(wide,q=>q.hits.length),passages:sum(wide,q=>q.passages),rank_us:sum(wide,q=>q.us)};
// Offline only. Each metric gets its own best arm using the reference labels.
// This gives a ceiling for selecting one existing answer set per question.
const singles=["baseline","keep","beam","pool","judge"];
const maximum=key=>sum(result.baseline.cases,(_,i)=>Math.max(...singles.map(k=>result[k].cases[i][key])));
const posthoc={singles,maximumRecall:maximum("r")/1.5,maximumF1:maximum("f1")/1.5,maximumExact:maximum("exact")};
console.log(JSON.stringify({conditions,fit,retrieval,result,posthoc},null,2));
