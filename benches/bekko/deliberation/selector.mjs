// node selector.mjs TRIAL MODEL [WAIT4_JSONL] or selector.mjs --check
import { paired, resources } from "./paired.mjs";
import { strict as assert } from "node:assert";
import { createHash } from "node:crypto";
import { readFileSync as read } from "node:fs";
import { resolve } from "node:path";

const [trial, model, timing] = process.argv.slice(2);
const json = f => JSON.parse(read(f,"utf8"));
const lines = f => read(f,"utf8").trim().split("\n").map(line => JSON.parse(line));
const sha = b => createHash("sha256").update(b).digest("hex");
const total = (a,f) => a.reduce((s,q,i)=>s+Number(f(q,i)),0);
const near = (a,b) => assert(Math.abs(a-b)<1e-8,`${a} vs ${b}`);
const members = {two:["baseline","judge"],five:["baseline","judge","keep","beam","pool"]};
const arms = [...members.five,"single","two","five"];
const checkpoint = trial==="--check" ? new URL("../../../evidence/zipper-selector/",import.meta.url) : model;
const input = f => checkpoint instanceof URL ? new URL(f,checkpoint) : resolve(checkpoint,f);
const fit = json(input("fit.json"));
assert.equal(sha(read(input("selector.json"))),fit.selector);
assert.equal(sha(read(input("answer.json"))),fit.profile);
assert.equal(fit.folds.reduce((x,y)=>x+y),fit.fit.groups);
assert.equal(fit.fit.groups+fit.fit.calibration_groups,fit.training.covered);

function check(report) {
  const {conditions,result} = report;
  assert.deepEqual(Object.keys(result),arms);
  assert.equal(report.selector,fit.selector);
  assert.equal(conditions.sections,conditions.rustfs ? 3080 : 151);
  assert.equal(conditions.weights,fit.path_policy);
  assert.equal(conditions.max_probes,64);
  assert.equal(conditions.routing.exploration_reads,128);
  assert.equal(conditions.max_gets,8192);
  assert.equal(conditions.max_bytes,268435456);
  assert.equal(conditions.seconds,90);
  const baseline = result.baseline.cases;
  assert.equal(new Set(baseline.map(q=>q.id)).size,150);
  for(const name of arms) {
    const r=result[name];
    assert.equal(r.cases.length,150);
    for(const [i,q] of r.cases.entries()) {
      const b=baseline[i];
      assert.equal(b.id,q.id);
      assert.equal(b.expected,q.expected);
      near(q.r,q.hits/q.expected);
      near(q.p,q.hits/Math.max(1,q.n));
      near(q.f1,2*q.hits/(q.expected+q.n));
      if(members[name]){
        const inputs=members[name].map(arm=>result[arm].cases[i]);
        const winner=inputs[q.choice];
        assert.equal(q.answer,winner.answer);
        assert.equal(q.query,winner.query);
        for(const k of ["gets","bytes","reads","us"]){
          assert.equal(q[k],total(inputs,x=>x[k])+(k==="us"?q.selectUs:0));
        }
      }else{
        assert(q.probes<=64 && q.exploration<=128);
        assert(q.gets<=8192 && q.bytes<=268435456);
      }
      if(name==="single"){
        assert.equal(q.extra,0);
        if(!q.switched) assert.equal(q.answer,b.answer);
      }
    }
    for(const [k,f] of [["macro_f1","f1"],["recall","r"],["precision","p"]]){
      near(r[k],total(r.cases,q=>q[f])/1.5);
    }
    assert.equal(r.exact,total(r.cases,q=>q.exact));
    assert.equal(r.any,total(r.cases,q=>q.hits>0));
    for(const [k,n] of Object.entries(r.totals))assert.equal(n,total(r.cases,q=>q[k]));
    if(r.paired){
      near(r.paired.f1.change,r.macro_f1-result.baseline.macro_f1);
      near(r.paired.recall.change,r.recall-result.baseline.recall);
    }
    if(name==="single" || members[name]){
      assert.deepEqual(r.vsJudge,paired(r.cases,result.judge.cases,"f1"));
    }
    if(members[name]){
      near(r.bestAvailableF1,total(r.cases,(_,i)=>Math.max(...members[name].map(k=>result[k].cases[i].f1)))/1.5);
    }
  }
}

function report(){
  let conditions;
  const result={};
  const times=timing?lines(timing):[];
  const hashes={};
  for(const name of arms){
    const file=x=>resolve(trial,name,x);
    assert.equal(read(file("complete"),"utf8").trim(),"ok");
    const settings=json(file("setup.json"));
    const {recall,io,us,...common}=settings;
    conditions??=common;
    if(!members[name]){
      assert.deepEqual(common,conditions);
      assert.equal(io.cache_limit_bytes,67108864);
      if(name==="baseline")assert.equal(recall,undefined);
      else {
        assert.equal(recall.beam,name==="beam"?3:null);
        assert.equal(recall.retain,name==="keep");
        assert.equal(!!recall.pool,name==="pool");
        assert.equal(recall.answer_model,name==="judge"?fit.profile:null);
        assert.equal(recall.selector,name==="single"?fit.selector:undefined);
      }
    }else{
      for(const k of ["catalog","seeds","frontier"])assert.equal(common[k],conditions[k]);
      assert.equal(common.selector,fit.selector);
      assert.deepEqual(common.sources.map(s=>s.rows),members[name].map(k=>hashes[k]));
    }
    hashes[name]=sha(read(file("rows.jsonl")));
    const grades=lines(file("graded/scores.jsonl"));
    assert.equal(grades.length,150);
    const cases=lines(file("rows.jsonl")).map((q,i)=>{
      const g=grades[i]; assert.equal(g.id,q.id);
      const answer=sha(JSON.stringify([...new Set(q.answers)].sort()));
      const query=sha(JSON.stringify(q.query??q.candidate_query??null));
      const row={id:q.id,expected:g.answers,...g.local,answer,query,gets:q.io.gets,
        reads:q.io.reads,bytes:q.io.bytes,us:q.us,selectUs:q.select_us??0};
      if(members[name])return {...row,choice:q.choice.index,switched:q.choice.index!==0};
      return {...row,probes:q.cost.probes,exploration:q.directions.page_reads+q.directions.inventory_reads,
        kept:q.recall?.kept??0,extra:q.recall?.extra_checks??0,switched:q.selected_alternative??false};
    });
    const totals=Object.fromEntries(["gets","reads","bytes","us","selectUs","hits","n","switched"].map(k=>[k,total(cases,q=>q[k])]));
    const sorted=cases.map(q=>q.us).sort((x,y)=>x-y);
    const raw=resources(trial,name,times);
    const base=result.baseline?.cases;
    const changes=fn=>cases.filter((q,i)=>fn(q,base[i])).map(q=>q.id);
    const summary=json(file("graded/summary.json")).local;
    result[name]={...summary,totals,process:raw,p50:(sorted[74]+sorted[75])/2,p95:sorted[142],
      setup:io?{us,gets:io.gets,bytes:io.bytes}:null,
      paired:base?{recall:paired(cases,base,"r"),f1:paired(cases,base,"f1"),
        changed:changes((q,b)=>q.answer!==b.answer),gained:changes((q,b)=>q.exact&&!b.exact),
        lost:changes((q,b)=>!q.exact&&b.exact),changedIO:changes((q,b)=>q.gets!==b.gets||q.bytes!==b.bytes)}:null,cases};
    if(name==="single" || members[name]){
      result[name].vsJudge=paired(cases,result.judge.cases,"f1");
    }
    // A post-hoc diagnostic only. The selector never receives these grades.
    if(members[name]){
      result[name].bestAvailableF1=total(cases,(_,i)=>Math.max(...members[name].map(k=>result[k].cases[i].f1)))/1.5;
    }
  }
  return {selector:fit.selector,conditions,hashes,result};
}
if(trial==="--check"){
  for(const group of ["control","full"]){
    const r=json(input(group+".json"));
    check(r);
    const prev=json(input("../zipper-recall/"+group+".json"));
    for(const [i,q] of r.result.single.cases.entries()){
      const b=r.result.baseline.cases[i];
      for(const key of ["probes","reads","gets","bytes"])assert.equal(q[key],b[key],q.id+" "+key);
    }
    for(const k of members.five){
      for(const [i,q] of r.result[k].cases.entries()){
        assert.equal(q.id,prev.result[k].cases[i].id);
        assert.equal(q.answer,prev.result[k].cases[i].answer);
      }
    }
    console.log(group, "verified", 8*150, "answers and all candidate costs");
  }
}else{
  const r=report();
  check(r);
  console.log(JSON.stringify(r));
}
