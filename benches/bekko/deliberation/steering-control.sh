#!/usr/bin/env bash
# Post-fit diagnostic. Disable heads without changing the trained threshold.
set -euo pipefail
umask 077
root=$PWD
out=${OUT:-$(mktemp -d "${CARGO_TARGET_DIR:-$PWD/target}/head-control.XXXXXXXX")}
mkdir -p "$out"
export DISK_CONTROL=1
for keep in stop movement; do
  dst="$out/$keep"
  mkdir "$dst"
  node - "$root/evidence/zipper-steering" "$dst" "$keep" <<'JS'
const [src,dst,keep]=process.argv.slice(2);
const fs=require('node:fs'), crypto=require('node:crypto');
const model=require(src+'/model.json'), receipt=require(src+'/fit.json');
const stop=4;
for (const [i,row] of model.weights.entries()) {
  if ((keep==='stop')!==(i===stop)) row.fill(0);
}
const bytes=JSON.stringify(model);
receipt.weights=crypto.createHash('sha256').update(bytes).digest('hex');
receipt.active=keep;
fs.writeFileSync(dst+'/model.json',bytes);
fs.writeFileSync(dst+'/fit.json',JSON.stringify(receipt));
JS
  OUT="$dst" STEERING="$dst" bash benches/bekko/deliberation/recall.sh
done
node - "$root/evidence/zipper-steering" "$out" <<'JS'
const [src,dir]=process.argv.slice(2);
const assert=require('node:assert/strict');
const reference=require(src+'/control.json');
const out={};
for (const keep of ['stop','movement']) {
  const r=require(dir+'/'+keep+'/report.json');
  assert.deepEqual(r.conditions,reference.conditions);
  for(const k of ['baseline','judge']) {
    const prev=reference.result[k].cases;
    for (const [i,q] of r.result[k].cases.entries()){
      assert.equal(q.answer,prev[i].answer);
      assert.equal(q.reads,prev[i].reads);
    }
  }
  out[keep]={digest:r.model};
  for (const k of ['steer','both']){
    const a=r.result[k];
    for(const [name,m] of Object.entries(a.moves)){
      if ((name==='Stop')!==(keep==='stop')) assert.equal(m.chosen,0);
    }
    out[keep][k]={...a.stats.all,reads:a.totals.reads,moves:a.moves,
      cases:a.cases.map(q=>[q.id,q.f1,q.reads,q.answer])};
  }
}
require('node:fs').writeFileSync(dir+'/heads.json',JSON.stringify(out));
JS
