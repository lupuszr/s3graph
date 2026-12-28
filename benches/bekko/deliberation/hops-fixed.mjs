// Keep both trained networks byte-for-byte equivalent after parsing. Only
// replace the calibrated threshold with the previous neural driver's value.
import {readFileSync as read,writeFileSync as write} from 'node:fs';
import {resolve} from 'node:path';
import assert from 'node:assert/strict';

export function fixed(model) {
  const previous = JSON.parse(read(new URL('../../../evidence/zipper-actor/model.json',import.meta.url),'utf8'));
  const before = JSON.parse(model);
  assert.equal(before.format,previous.format);
  const out = Buffer.from(JSON.stringify({...before, margin:previous.margin}));
  assert.deepEqual(JSON.parse(out),{...before,margin:previous.margin});
  return out;
}
export function masks(model) {
  const masked={};
  for(const [key,drop] of Object.entries({
    no_follow:[5],no_verify:[0],no_stop:[4],follow_only:[0,1,2,3,4]
  })) {
    const m=JSON.parse(model);
    for(const idx of drop){
      m.actor.head[idx].fill(0);
      m.actor.bias[idx]=-8;
    }
    masked[key]={bytes:Buffer.from(JSON.stringify(m)),drop};
  }
  return masked;
}
if (process.argv[2] === '--freeze') {
  const [dir,out]=process.argv.slice(3);
  for(const id of ['fit','guided']) {
    const model=fixed(read(resolve(dir,id,'model.json')));
    write(resolve(out,id+'-fixed.json'),model,{flag:'wx'});
    for(const [key,m] of Object.entries(masks(model))) {
      if(key!=='follow_only' && process.env.HOPS_ABLATE!=='1')continue;
      write(resolve(out,id+'-'+key+'_judge.json'),m.bytes,{flag:'wx'});
    }
  }
}
