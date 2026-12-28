// node hops.mjs TRIAL_DIR FIT_ROOT [WAIT4_JSONL] or node hops.mjs --check
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync as read } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';
import { gunzipSync } from 'node:zlib';
import { paired, resources } from './paired.mjs';
import { fixed, masks } from './hops-fixed.mjs';

const [trial, root, timing] = process.argv.slice(2);
const check = trial === '--check';
const archive = fileURLToPath(new URL('../../../evidence/', import.meta.url));
const dir = check ? resolve(archive, 'zipper-hops') : root;
const sha = data => createHash('sha256').update(data).digest('hex');
const json = path => JSON.parse(read(path, 'utf8'));
const rows = data => data.trimEnd().split('\n').map(line => JSON.parse(line));
const sum = (xs, f) => xs.reduce((s,x) => s + Number(f(x)), 0);
const near = (a,b) => assert(Math.abs(a-b)<1e-8, a+' vs '+b);
const profiles = ['fit','guided'];
const actions = ['Verify','Page','Focus','Back','Stop','Follow'];
const arms = {previous:'previous',linear_judge:'linear',previous_judge:'previous',
  steer:'fit',both:'fit',guided:'guided',guided_judge:'guided',
  fixed:'fixed',fixed_judge:'fixed',teacher:'teacher',teacher_judge:'teacher',
  'fit-follow_only_judge':'fit_follow', 'guided-follow_only_judge':'guided_follow'};
const judged = key => key==='both' || key.endsWith('_judge');
const judge = sha(read(resolve(archive,'zipper-recall/answer.json')));
const old = json(resolve(archive,'zipper-actor/fit.json'));
const overlap = new Map(json(resolve(archive,'zipper-steering/overlap.json')).rows
  .map(q=>[q.id, q.fit||q.calibration ? 'shared' : q.resources ? 'separate':'unanchored']));
const weights = {previous:old.weights,linear:json(resolve(archive,'zipper-steering/fit.json')).weights};
const fit = {};
for (const key of profiles) {
  const f = fit[key] = json(resolve(dir,key,'fit.json'));
  for (const field of ['inputs','holdout','margins','policy','transition','agent','names']) {
    assert.deepEqual(f[field],old[field]);
  }
  assert.equal(f.fit,old.fit+f.two_hop.questions);
  assert.equal(f.two_hop.guided,key==='guided');
  const model = read(resolve(dir,key,'model.json'));
  assert.equal(f.weights,sha(model));
  assert.equal(f.margins[f.selected],JSON.parse(model).margin);
  assert.equal(f.validation_sums[f.selected].reward,Math.max(...f.validation_sums.map(x=>x.reward)));
  weights[key]=f.weights;
  weights[key==='fit'?'fixed':'teacher']=sha(fixed(model));
  weights[key+'_follow']=sha(masks(fixed(model)).follow_only.bytes);
}
for (const field of ['questions','paths','vectors','reachable_questions']) {
  assert.equal(fit.fit.two_hop[field],fit.guided.two_hop[field]);
}

function training() {
  const logs=profiles.map(key=>{
    const raw=check ? gunzipSync(read(resolve(dir,key,'rewards.jsonl.gz'))) :
      read(resolve(dir,key,'rewards.jsonl'));
    assert.equal(sha(raw),fit[key].rewards);
    const data=raw.toString();
    const first=data.split('\n',old.samples).join('\n')+'\n';
    assert.equal(sha(first),old.rewards);
    const samples=rows(data);
    assert.equal(samples.length,fit[key].samples);
    assert.equal(sum(samples,s=>s.outcome.f1!==s.base.f1),fit[key].changed);
    return samples;
  });
  const [a,b]=logs;
  assert.equal(a.length,b.length);
  for(const [i,r] of a.entries()){
    const {gain,...trial}=r;
    const {gain:teacher,...other}=b[i];
    assert.deepEqual(trial,other);
    if (r.on_route) assert.equal(r.move.action,'Follow');
    if(gain!==undefined){
      near(gain, r.outcome.reward-r.base.reward);
      const bonus=r.on_route && r.outcome.f1>=r.base.f1 ? (1-r.outcome.f1)/2 : 0;
      near(teacher,gain+bonus);
    }
  }
  const follow=xs=>{
    const f=xs.filter(q=>q.move.action==='Follow');
    const onRoute=f.filter(q=>q.on_route);
    return {samples:f.length,questions:new Set(f.map(q=>q.id)).size,
      improves:sum(f,q=>q.outcome.f1>q.base.f1),worse:sum(f,q=>q.outcome.f1<q.base.f1),
      reachable:onRoute.length, reachedBetter:sum(onRoute,q=>q.outcome.f1>q.base.f1),
      reachedWorse:sum(onRoute,q=>q.outcome.f1<q.base.f1),
      reachableQuestions:new Set(f.filter(q=>q.on_route).map(q=>q.id)).size};
  };
  const extra=a.slice(old.samples);
  assert(extra.every(q=>q.id.startsWith('hop-')));
  const credited=sum(b,(r)=>r.on_route && r.outcome.f1>=r.base.f1 && r.outcome.f1<1 ? 1 : 0);
  assert.equal(credited,fit.guided.two_hop.credited_moves);
  assert.equal(follow(extra).reachableQuestions,fit.fit.two_hop.reachable_questions);
  return {original:follow(a.slice(0,old.samples)),added:follow(extra),credited};
}

function summarize(cases,base,delegated) {
  assert.equal(cases.length,150);
  const p=cases.map(q=>q.us).sort((a,b)=>a-b);
  const totals=Object.fromEntries(['gets','bytes','reads','us','probes'].map(k=>[k,sum(cases,q=>q[k])]));
  const moves=Object.fromEntries(actions.map((key,i)=>[key,{
    offered:sum(cases,q=>q.offered[i]),chosen:sum(cases,q=>q.steps.filter(x=>x===key).length),
    questions:sum(cases,q=>q.steps.includes(key))
  }]));
  const avg=key=>sum(cases,q=>q[key])*100/cases.length;
  const split=Object.fromEntries(['single_pattern','other_select','ask','shared','separate','unanchored'].map(k=>{
    const group=cases.filter(q=>q.shape===k || overlap.get(q.id)===k);
    assert(group.length);
    return [k,{n:group.length,f1:sum(group,q=>q.f1)*100/group.length,
      exact:sum(group,q=>q.exact), follow:sum(group,q=>q.steps.includes('Follow'))}];
  }));
  return {macro_f1:avg('f1'),precision:avg('p'),recall:avg('r'),exact:sum(cases,q=>q.exact),
    any:sum(cases,q=>q.hits>0),empty:sum(cases,q=>q.n===0),totals,moves,split,
    p50:(p[74]+p[75])/2,p90:p[134],p95:p[142],
    changed:cases.filter((q,i)=>q.answer!==base[i].answer).map(q=>q.id),
    delta:paired(cases,base,'f1'),recallDelta:paired(cases,base,'r'),
    vsDelegation:paired(cases,delegated,'f1'),
    // An earlier intervention can change the reader cache for later questions.
    changesWhileDelegating:cases.filter((q,i)=>q.steps.every(a=>a===null)
      && q.answer!==delegated[i].answer).map(q=>q.id)};
}

function evaluate() {
  const times=timing ? rows(read(timing,'utf8')) : [];
  let conditions;
  const result={};
  for(const [key,policy] of Object.entries(arms)){
    const file=f=>resolve(trial,key,f);
    assert.equal(read(file('complete'),'utf8').trim(),'ok');
    const {recall,us,io,...cfg}=json(file('setup.json'));
    conditions??=cfg;
    assert.deepEqual(cfg,conditions);
    assert.equal(io.cache_limit_bytes,67108864);
    assert.equal(recall.steering,weights[policy]);
    assert.equal(recall.answer_model??null,judged(key)?judge:null);
    assert(!recall.pool && !recall.beam && !recall.retain && !recall.selector);
    const grades=rows(read(file('graded/scores.jsonl'),'utf8'));
    assert.equal(grades.length,150);
    const cases=rows(read(file('rows.jsonl'),'utf8')).map((q,i)=>{
      const grade=grades[i];
      assert.equal(q.id,grade.id);
      const query=q.query??q.candidate_query??null;
      const changed=key.includes('follow_only') && grade.local.f1!==result.both.cases[i].f1;
      return {id:q.id,shape:grade.shape,expected:grade.answers,...grade.local,
        answer:sha(JSON.stringify([...new Set(q.answers)].sort())),
        query:sha(JSON.stringify(query)),...(changed?{selectedQuery:query}:{}),stop:q.stop,
        gets:q.io.gets,bytes:q.io.bytes,reads:q.io.reads,us:q.us,probes:q.cost.probes,
        offered:q.steering.offered,steps:q.steering.steps};
    });
    result[key]={cases,process:resources(trial,key,times),setup:{us,gets:io.gets,bytes:io.bytes}};
  }
  for(const [key,r] of Object.entries(result)){
    Object.assign(r,summarize(r.cases, result[judged(key)?'previous_judge':'previous'].cases,
      result[judged(key)?'both':'steer'].cases));
    const scored=json(resolve(trial,key,'graded/summary.json')).local;
    for(const field of ['macro_f1','precision','recall','exact','any'])near(r[field],scored[field]);
  }
  return {conditions,weights,judge,training:training(),result};
}

function verify(report) {
  assert.deepEqual(report.weights,weights);
  assert.equal(report.judge,judge);
  const ref=json(resolve(archive,'zipper-actor',report.conditions.rustfs?'full.json':'control.json'));
  assert.deepEqual(report.conditions,ref.conditions);
  assert.equal(report.conditions.sections,report.conditions.rustfs?3080:151);
  const control = {previous:'steer',previous_judge:'both',linear_judge:'linear_judge'};
  for (const key of Object.keys(arms)) {
    const {cases,process,setup,...summary}=report.result[key];
    const base=report.result[judged(key)?'previous_judge':'previous'].cases;
    const delegated=report.result[judged(key)?'both':'steer'].cases;
    assert.deepEqual(summary,summarize(cases,base,delegated));
    assert(process.rss>0 && process.seconds>0 && setup.bytes>0);
    for(const [i,q] of cases.entries()){
      const r=ref.result[control[key]??'steer'].cases[i];
      assert.equal(q.id,r.id);
      assert.equal(q.shape,report.result.previous.cases[i].shape);
      assert.equal(q.expected,r.expected);
      if(['steer','both','guided','guided_judge'].includes(key)){
        assert(q.steps.every(a=>a===null));
        const planner=ref.result[judged(key)?'judge':'baseline'].cases[i];
        for(const field of ['answer','query','f1','gets','bytes'])assert.equal(q[field],planner[field]);
      }
      if(control[key]){
        for(const field of ['answer','query','gets','reads','bytes','f1','steps','offered']) {
          assert.deepEqual(q[field],r[field],q.id+' '+field);
        }
      }
      assert.equal(q.exact,q.hits===q.n && q.hits===q.expected);
      assert(q.hits<=Math.min(q.n,q.expected));
      near(q.f1,2*q.hits/(q.n+q.expected));
      near(q.r,q.hits/q.expected);
      near(q.p,q.hits/Math.max(q.n,1));
      assert(q.gets<=8192 && q.bytes<=268435456 && q.probes<=64);
      assert(q.steps.length<=12 && q.steps.every(a=>a===null||actions.includes(a)));
      if (key.includes('follow_only')) {
        assert(q.steps.every(a=>a===null||a==='Follow'));
        if (q.f1!==delegated[i].f1) assert.equal(sha(JSON.stringify(q.selectedQuery)),q.query);
      }
      for(const [j,a] of actions.entries()) assert(q.offered[j]>=q.steps.filter(s=>s===a).length);
    }
  }
}
if(check) {
  const summary=training();
  for(const file of ['full.json','control.json']){
    const report=json(resolve(dir,file));
    assert.deepEqual(report.training,summary);
    verify(report);
    console.log(file, 'verified all',Object.keys(arms).length*150,'walks and both training traces');
  }
} else {
  const report=evaluate();
  verify(report);
  console.log(JSON.stringify(report));
}
