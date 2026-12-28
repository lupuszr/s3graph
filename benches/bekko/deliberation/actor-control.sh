#!/usr/bin/env bash
# Post-fit diagnostics on the small local control only. Keep the fitted
# thresholds and the full-index checkpoint unchanged.
set -euo pipefail
umask 077
root=$PWD
out=${OUT:-$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/actor-control.XXXXXXXX")}
mkdir -p "$out"
export DISK_CONTROL=1 STEERING="$root/evidence/zipper-steering"
for mask in no_stop stop_only no_embeddings no_memory; do
  dst="$out/$mask"
  mkdir "$dst"
  node - "$root/evidence/zipper-actor" "$dst" "$mask" <<'JS'
const [src,dst,mask]=process.argv.slice(2);
const fs=require('node:fs'),crypto=require('node:crypto');
const m=require(src+'/model.json'),fit=require(src+'/fit.json');
if(m.format!=='s3graph-cursor-ac-1'||m.actor.input.length!==24*131)throw Error('wrong architecture');
if(mask==='no_stop'||mask==='stop_only'){
  m.actor.head.forEach((row,i)=>{
    if((i===4)===(mask==='no_stop')){
      row.fill(0);
      m.actor.bias[i]=-8;
    }
  });
}else{
  // Raw scalar features stay intact, including any cosine similarities.
  for(let h=0;h<24;h++){
    const r=h*131;
    if(mask==='no_embeddings')m.actor.input.fill(0,r+24,r+120).fill(0,r+128,r+131);
    if(mask==='no_memory')m.actor.input.fill(0,r+120,r+128);
  }
}
const bytes=JSON.stringify(m);
fit.weights=crypto.createHash('sha256').update(bytes).digest('hex');
fs.writeFileSync(dst+'/model.json',bytes);
fs.writeFileSync(dst+'/fit.json',JSON.stringify(fit));
JS
  OUT="$dst" ACTOR_CRITIC="$dst" bash benches/bekko/deliberation/recall.sh > "$dst/trace.log"
done
node - "$root/evidence/zipper-actor/control.json" "$out" <<'JS'
const [path,dir]=process.argv.slice(2);
const ref=require(path),assert=require('node:assert/strict');
const out={};
for(const mask of ['no_stop','stop_only','no_embeddings','no_memory']){
  const m=require(dir+'/'+mask+'/report.json');
  assert.deepEqual(m.conditions,ref.conditions);
  for(const k of ['baseline','judge','linear','linear_judge']){
    for(const [i,c] of m.result[k].cases.entries()){
      const old=ref.result[k].cases[i];
      assert.deepEqual([c.id,c.reads,c.answer],[old.id,old.reads,old.answer]);
    }
  }
  const item=out[mask]={model:m.model};
  for(const k of ['steer','both']){
    const r=m.result[k];
    const cases=r.cases.map(({id,f1,reads,answer})=>[id,f1,reads,answer]);
    item[k]={cases,moves:r.moves,f1:r.macro_f1,exact:r.exact,reads:r.totals.reads};
    console.log(mask,k,r.macro_f1.toFixed(3),r.exact,r.totals.reads,r.moves.Stop.chosen);
  }
}
require('node:fs').writeFileSync(dir+'/diagnostics.json',JSON.stringify(out));
JS
