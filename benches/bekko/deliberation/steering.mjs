// node steering.mjs [--neural] TRIAL MODEL_DIR [WAIT4_JSONL] or steering.mjs [--neural] --check
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync as read } from 'node:fs';
import { resolve } from 'node:path';
import { gunzipSync } from 'node:zlib';
import { paired, resources } from './paired.mjs';

const neural=process.argv[2]==='--neural';
const [trial, model, timing] = process.argv.slice(neural?3:2);
const linearDir = new URL('../../../evidence/zipper-steering/', import.meta.url);
const dir = neural?new URL('../zipper-actor/',linearDir):linearDir;
const input = file => model ? resolve(model, file) : new URL(file, dir);
const json = path => JSON.parse(read(path, 'utf8'));
const lines = text => text.trim().split('\n').map(line => JSON.parse(line));
const digest = data => createHash('sha256').update(data).digest('hex');
const total = (items, fn) => items.reduce((s,x) => s+Number(fn(x)), 0);
const near = (a,b) => assert(Math.abs(a-b)<1e-8, `${a} vs ${b}`);
const kinds = ['Verify','Page','Focus','Back','Stop','Follow'];
const groups = ['all','separate','shared','unanchored'];
const fit = json(input('fit.json'));
const profile = digest(read(new URL('../zipper-recall/answer.json',dir)));
assert.equal(fit.weights, digest(read(input('model.json'))));
assert.equal(fit.margins[fit.selected], json(input('model.json')).margin);
const linear=json(new URL('fit.json',linearDir));
if(neural){
  for(const k of ['inputs','policy','transition','agent','fit','holdout','states','samples','changed','rewards','names','margins']){
    assert.deepEqual(fit[k],linear[k],k);
  }
  const m=json(input('model.json'));
  assert.equal(m.format,'s3graph-cursor-ac-1');
  assert.equal(fit.context.question,fit.states);
  assert(fit.context.memory>0 && fit.context.neighborhood>0 && fit.context.offered_vectors>0);
  for(const net of [m.actor,m.critic]){
    assert.equal(net.input.length,24*131);
    assert.equal(net.head.length,6);
    assert(net.head.every(v=>v.length===24));
  }
  assert.equal(fit.validation_sums[fit.selected].reward,Math.max(...fit.validation_sums.map(r=>r.reward)));
}
const audit = json(new URL('overlap.json',linearDir));
assert.equal(audit.same_text,0);
const split = new Map(audit.rows.map(q=>{
  assert(q.parsed);
  return [q.id,q.fit||q.calibration?'shared':q.resources?'separate':'unanchored'];
}));
const modes = ['baseline','judge',...(neural?['linear','linear_judge']:[]),'steer','both'];
const linearReference=k=>k==='steer'?'linear':'linear_judge';
const summary = (cases) => {
  const n=cases.length;
  const sum = key=>total(cases,c=>c[key]);
  const avg = key=>sum(key)*100/n;
  return {n,macro_f1:avg('f1'),recall:avg('r'),precision:avg('p'),exact:sum('exact'),
    any:total(cases,c=>c.hits>0),empty:total(cases,c=>c.n===0)};
};
function summarize(cases,base) {
  const stats={};
  for (const g of groups) {
    const select=q=>g==='all'||split.get(q.id)===g;
    const sub=cases.filter(select), vs=base.filter(select);
    stats[g]={...summary(sub),f1:paired(sub,vs,'f1'),recallDelta:paired(sub,vs,'r')};
  }
  const us=cases.map(q=>q.us).sort((a,b)=>a-b);
  const counters=['gets','bytes','reads','us','probes','n','hits'];
  const totals=Object.fromEntries(counters.map(k=>[k,total(cases,q=>q[k])]));
  const actions=cases.flatMap(q=>q.steps);
  const moves=Object.fromEntries(kinds.map((k,i)=>[k,{offered:total(cases,q=>q.offered[i]),chosen:actions.filter(a=>a===k).length}]));
  return {...summary(cases),stats,totals,moves,delegated:actions.filter(a=>a===null).length,
    active:total(cases,q=>q.steps.some(Boolean)),p50:(us[74]+us[75])/2,p90:us[134],p95:us[142],
    changed:cases.filter((q,i)=>q.answer!==base[i].answer).map(q=>q.id)};
}
function verify(report) {
  assert.equal(report.model,fit.weights);
  const {conditions,result}=report;
  assert.equal(conditions.weights,fit.policy);
  assert.equal(conditions.sections,conditions.rustfs?3080:151);
  assert.equal(conditions.max_probes,64);
  assert.equal(conditions.routing.exploration_reads,128);
  assert.equal(conditions.max_gets,8192);
  assert.equal(conditions.max_bytes,256<<20);
  assert.equal(conditions.seconds,90);
  const base=result.baseline.cases;
  assert.equal(new Set(base.map(c=>c.id)).size,150);
  for (const k of modes) {
    const {cases,process,setup,vsJudge,vsLinear,...saved}=result[k];
    assert.equal(cases.length,150);
    for(const [i,q] of cases.entries()){
      assert.equal(q.id,base[i].id);
      assert.equal(q.expected,base[i].expected);
      assert(split.has(q.id) && q.hits<=Math.min(q.n,q.expected));
      near(q.f1,2*q.hits/(q.expected+q.n));
      near(q.r,q.hits/q.expected);
      near(q.p,q.hits/Math.max(1,q.n));
      assert.equal(q.exact,q.hits===q.n&&q.hits===q.expected);
      assert(q.probes<=64 && q.exploration<=128 && q.gets<=8192 && q.bytes<=268435456);
      assert(q.steps.length<=12 && q.steps.every(a=>a===null||kinds.includes(a)));
      assert.equal(q.offered.length,kinds.length);
      for(const [j,a] of kinds.entries()) assert(q.offered[j]>=q.steps.filter(s=>s===a).length);
      if(q.steps.includes('Stop'))assert.equal(q.stop,'Verified');
    }
    assert.deepEqual(saved,summarize(cases,base));
    assert.deepEqual(vsJudge,paired(cases,result.judge.cases,'f1'));
    if(neural && ['steer','both'].includes(k)){
      assert.deepEqual(vsLinear,paired(cases,result[linearReference(k)].cases,'f1'));
    }
    assert(process.rss>0 && setup.bytes>0);
  }
}
function verifyHeads(control) {
  const heads=json(input('heads.json'));
  const base=control.result.baseline.cases;
  for(const keep of ['stop','movement']){
    const masked=json(input('model.json'));
    for(const [index,weights] of masked.weights.entries()){
      if((kinds[index]==='Stop')!==(keep==='stop'))weights.fill(0);
    }
    assert.equal(heads[keep].digest,digest(JSON.stringify(masked)));
    for(const k of ['steer','both']){
      const arm=heads[keep][k];
      assert.equal(arm.cases.length,base.length);
      const cases=arm.cases.map(([id,f1,reads,answer],i)=>{
        assert.equal(id,base[i].id);
        assert(f1>=0 && f1<=1 && Number.isSafeInteger(reads) && reads>=0);
        assert.match(answer,/^[0-9a-f]{64}$/);
        return {id,f1,reads};
      });
      near(arm.macro_f1,total(cases,q=>q.f1)*100/cases.length);
      assert.equal(arm.reads,total(cases,q=>q.reads));
      assert.deepEqual(arm.f1,paired(cases,base,'f1'));
      for(const kind of kinds){
        const move=arm.moves[kind];
        assert(move.chosen<=move.offered);
        if((kind==='Stop')!==(keep==='stop'))assert.equal(move.chosen,0);
      }
    }
  }
}
// Select slow questions in the candidate run, then compare those exact
// questions in its reference run. Never compare unrelated slow subsets.
function latencyTail(candidate,reference) {
  const slow=candidate.cases.map((q,i)=>({q,ref:reference.cases[i]}))
    .sort((a,b)=>b.q.us-a.q.us).slice(0,15);
  const sum=(key,side)=>total(slow,pair=>pair[side][key]);
  return {
    questions:slow.map(pair=>pair.q.id),
    percentOfTime:100*sum('us','q')/candidate.totals.us,
    gets:sum('gets','q'),referenceGets:sum('gets','ref'),
    verify:total(slow,({q})=>q.steps.filter(s=>s==='Verify').length),
    better:total(slow,({q,ref})=>q.f1>ref.f1),
    worse:total(slow,({q,ref})=>q.f1<ref.f1)
  };
}
function verifyActorControls(control){
  const diagnostics=json(input('diagnostics.json'));
  const order=control.result.baseline.cases;
  for(const key of ['no_stop','stop_only','no_embeddings','no_memory']){
    const item=diagnostics[key];
    assert.match(item.model,/^[0-9a-f]{64}$/);
    assert.notEqual(item.model,fit.weights);
    for(const k of ['steer','both']){
      const a=item[k];
      assert.equal(a.cases.length,order.length);
      for(const [i,[id,f1,reads,answer]] of a.cases.entries()){
        assert.equal(id,order[i].id);
        assert(f1>=0 && f1<=1 && Number.isSafeInteger(reads) && reads>=0);
        assert.match(answer,/^[0-9a-f]{64}$/);
      }
      near(total(a.cases,q=>q[1])*100/order.length,a.f1);
      assert.equal(total(a.cases,q=>q[1]===1),a.exact);
      assert.equal(total(a.cases,q=>q[2]),a.reads);
      if(key==='no_stop')assert.equal(a.moves.Stop.chosen,0);
      if(key==='stop_only')for(const kind of kinds)if(kind!=='Stop')assert.equal(a.moves[kind].chosen,0);
    }
  }
}
function build(){
  let conditions;
  const result={};
  const raw=timing?lines(read(timing,'utf8')):[];
  for (const k of modes) {
    const file=f=>resolve(trial,k,f);
    assert.equal(read(file('complete'),'utf8').trim(),'ok');
    const {recall,io,us,...config}=json(file('setup.json'));
    conditions??=config;
    assert.deepEqual(config,conditions);
    assert.equal(io.cache_limit_bytes,67108864);
    const steered=k==='steer'||k==='both'||k.startsWith('linear');
    assert.equal(recall?.steering,k.startsWith('linear')?linear.weights:steered?fit.weights:undefined);
    assert.equal(recall?.answer_model??null,k==='judge'||k==='both'||k==='linear_judge'?profile:null);
    assert(!recall?.pool && !recall?.beam && !recall?.retain && !recall?.selector);
    const grades=lines(read(file('graded/scores.jsonl'),'utf8'));
    const cases=lines(read(file('rows.jsonl'),'utf8')).map((q,i)=>{
      const g=grades[i];
      assert.equal(q.id,g.id);
      assert.equal(Boolean(q.steering),steered);
      return {id:q.id,expected:g.answers,...g.local,
        answer:digest(JSON.stringify([...new Set(q.answers)].sort())),query:digest(JSON.stringify(q.query??q.candidate_query??null)),
        stop:q.stop,reads:q.io.reads,gets:q.io.gets,bytes:q.io.bytes,probes:q.cost.probes,
        exploration:q.directions.inventory_reads+q.directions.page_reads,us:q.us,
        offered:q.steering?.offered??kinds.map(()=>0),steps:q.steering?.steps??[]};
    });
    const record=summarize(cases,result.baseline?.cases??cases);
    const scored=json(file('graded/summary.json')).local;
    for(const key of ['macro_f1','precision','recall','exact','any'])near(record[key],scored[key]);
    result[k]={...record,cases,setup:{us,gets:io.gets,bytes:io.bytes},process:resources(trial,k,raw)};
  }
  for(const k of modes)result[k].vsJudge=paired(result[k].cases,result.judge.cases,'f1');
  if(neural)for(const k of ['steer','both'])result[k].vsLinear=paired(result[k].cases,result[linearReference(k)].cases,'f1');
  return {model:fit.weights,conditions,result};
}
if(trial==='--check'){
  const rewards=gunzipSync(read(new URL('rewards.jsonl.gz',linearDir)));
  assert.equal(digest(rewards),fit.rewards);
  const rows=lines(rewards.toString());
  assert.equal(rows.length,fit.samples);
  assert.equal(total(rows,r=>r.base.f1!==r.outcome.f1),fit.changed);
  for(const r of rows)for(const c of [r.base,r.outcome]){
    near(c.reward,c.f1-0.03*Math.min(1,c.probes/64)-0.02*Math.min(1,c.reads/128));
  }
  for(const name of ['control','full']){
    const report=json(input(name+'.json'));
    verify(report);
    if(name==='control'){
      if(neural)verifyActorControls(report);
      else verifyHeads(report);
    }
    const previous=json(new URL((neural?'../zipper-steering/':'../zipper-selector/')+name+'.json',dir));
    for(const mode of modes.slice(0,neural?4:2)){
      for(const [i,r] of report.result[mode].cases.entries()){
        const prev=previous.result[({linear:'steer',linear_judge:'both'})[mode]??mode].cases[i];
        for(const key of ['id','answer','query','gets','reads','bytes'])assert.equal(r[key],prev[key],r.id+' '+key);
      }
    }
    console.log(name,'verified',modes.length*150,'answers and reference walks');
    if(name==='full')for(const [k,ref] of [['steer','baseline'],['both','judge']]){
      console.log(k,'slowest 10%',JSON.stringify(latencyTail(report.result[k],report.result[ref])));
    }
  }
}else{
  const report=build();
  verify(report);
  console.log(JSON.stringify(report));
}
