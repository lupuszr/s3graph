// node hops-audit.mjs [FIT_ROOT] or node hops-audit.mjs --check
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {gunzipSync} from 'node:zlib';
import {createHash} from 'node:crypto';
import {fileURLToPath} from 'node:url';

const check=process.argv[2]==='--check';
const dir=check ? fileURLToPath(new URL('../../../evidence/zipper-hops/',import.meta.url)) : process.argv[2];
const read=name=>readFileSync(resolve(dir,name));
const rows=(name,hash)=>{
  const data=check?gunzipSync(read(name+'.gz')):read(name);
  if(hash)assert.equal(createHash('sha256').update(data).digest('hex'),hash);
  return data.toString().trimEnd().split('\n').map(line=>JSON.parse(line));
};
const count=(xs,f)=>xs.filter(f).length;
const unique=xs=>new Set(xs.map(x=>x.id)).size;
const key=r=>[r.id,r.turn,r.slot??r.choice].join('/');
const fit=JSON.parse(read('fit/fit.json'));
const train=rows('fit/rewards.jsonl',fit.rewards).filter(r=>r.on_route);
const paths=rows('fit/paths.jsonl',fit.two_hop.paths);
const route=new Map(paths.map(({task,route})=>[task.id,route]));
assert.equal(route.size,fit.two_hop.questions);
assert.equal(new Set(paths.map(x=>x.task.text)).size,route.size);
const runs={regular:new Map(),more:new Map(),noBack:new Map()};
for(const r of rows('diagnostic/audit.jsonl')){
  const mode=r.backtrack ? r.limit===64?'regular':'more' : 'noBack';
  assert.equal(r.limit,mode==='more'?128:64);
  assert(!runs[mode].has(key(r)));
  runs[mode].set(key(r),r);
}
const compare=r=>r.outcome[0].f1-r.base[0].f1;
const both=(q,side)=>{
  const {first,second}=route.get(q.id);
  return [first,second].every(p=>q[side][1].query?.includes(p.replace(/^\^/,'')));
};
const result={
  paths:paths.length,
  roots:new Set(paths.map(r=>r.task.root)).size,
  pairs:new Set(paths.map(r=>[r.route.first,r.route.second].join(' '))).size,
  directions:Object.fromEntries(['ff','fi','if','ii'].map(d=>[d,count(paths,r=>[r.route.first,r.route.second].map(p=>p.startsWith('^')?'i':'f').join('')===d)])),
  cases:train.length, questions:unique(train)
};
const lost=train.filter(r=>r.outcome.f1<r.base.f1);
for(const [mode,map] of Object.entries(runs)){
  assert.equal(map.size,train.length);
  const rows=train.map(r=>{
    const v=map.get(key(r));
    assert(v);
    if(mode==='regular'){
      assert.deepEqual(r.base,v.base[0]);
      assert.deepEqual(r.outcome,v.outcome[0]);
    }
    if(mode==='noBack'){
      assert.deepEqual(r.base,v.base[0]);
      assert.equal(v.outcome[1].returns,0);
    }
    return v;
  });
  const worse=rows.filter(r=>compare(r)<0);
  const originalLoss=lost.map(r=>map.get(key(r)));
  result[mode]={
    better:count(rows,r=>compare(r)>0), worse:worse.length, tie:count(rows,r=>compare(r)===0),
    worseQuestions:unique(worse),
    fullBeforeLoss:count(worse,r=>r.base[0].f1===1),
    returnedOnLoss:count(worse,r=>r.outcome[1].returns>0),
    baseContainsBothOnLoss:count(worse,r=>both(r,'base')),
    containsBothOnLoss:count(worse,r=>both(r,'outcome')),
    exhaustedOnLoss:count(worse,r=>r.outcome[0].probes===r.limit && r.base[0].probes===r.limit),
    originallyWorseStillWorse:count(originalLoss,r=>compare(r)<0),
    restoredExact:count(originalLoss,r=>r.outcome[0].f1===1),
    restoredQuestions:unique(originalLoss.filter(r=>r.outcome[0].f1===1)),
  };
}
if(check){
  assert.deepEqual(JSON.parse(read('diagnostic/summary.json')),result);
  console.log('Verified',train.length,'paired decisions per setting');
}else console.log(JSON.stringify(result,null,2));
