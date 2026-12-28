// Local inference ablations at the old threshold. No training or calibration.
import {createHash} from 'node:crypto';
import {readFileSync as read} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {resolve} from 'node:path';
import assert from 'node:assert/strict';
import {fixed,masks} from './hops-fixed.mjs';
import {paired} from './paired.mjs';
const [trial,root]=process.argv.slice(2);
const check=trial==='--check';
const archive=fileURLToPath(new URL('../../../evidence/zipper-hops/',import.meta.url));
const json=p=>JSON.parse(read(p));
const lines=p=>read(p,'utf8').trim().split('\n').map(s=>JSON.parse(s));
const sha=b=>createHash('sha256').update(b).digest('hex');
const control=json(resolve(archive,'control.json'));
const results=check?json(resolve(archive,'masks.json')):{};
const order=['Verify','Page','Focus','Back','Stop','Follow'];
for(const key of ['fit','guided']){
  const model=fixed(read(resolve(check?archive:root,key,'model.json')));
  const ref=control.result[key==='fit'?'fixed_judge':'teacher_judge'].cases;
  for(const [kind,{bytes,drop}] of Object.entries(masks(model))){
    const name=key+'-'+kind+'_judge';
    let cases;
    if(check) {
      cases=results[name].cases;
    } else {
      const file=p=>resolve(trial,name,p);
      assert.equal(read(file('complete'),'utf8').trim(),'ok');
      const {io,us,recall,...conditions}=json(file('setup.json'));
      assert.deepEqual(conditions,control.conditions);
      assert.equal(conditions.rustfs,false);
      assert.equal(recall.steering,sha(bytes));
      assert.equal(recall.answer_model,control.judge);
      const scores=lines(file('graded/scores.jsonl'));
      cases=lines(file('rows.jsonl')).map((q,i)=>{
        assert.equal(q.id,scores[i].id);
        return {id:q.id,f1:scores[i].local.f1,steps:q.steering.steps.filter(Boolean)};
      });
    }
    assert.equal(cases.length,150);
    for(const [i,q] of cases.entries()){
      assert.equal(q.id,ref[i].id);
      assert(q.f1>=0 && q.f1<=1);
      assert(q.steps.every(a=>order.includes(a)&&!drop.includes(order.indexOf(a))));
    }
    const record={model:sha(bytes),f1:cases.reduce((s,q)=>s+q.f1,0)/1.5,
      exact:cases.filter(q=>q.f1===1).length,delta:paired(cases,ref,'f1'),cases};
    if(check) assert.deepEqual(results[name],record);
    else results[name]=record;
  }
}
if(check) console.log('Verified 1,200 local head ablations');
else console.log(JSON.stringify(results));
