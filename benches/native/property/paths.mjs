// Reduce checked HTTP runs. Node.js 22+, no network or npm packages.
import { strict as assert } from "node:assert";
import fs from "node:fs";
import path from "node:path";

const [source, out] = process.argv.slice(2);
assert(source && out, "Usage: node paths.mjs RUNS OUTPUT");
const read = file => fs.readFileSync(path.join(source, file), "utf8").trim().split("\n").map(JSON.parse);
const median = values => {
  const a = [...values].sort((a,b)=>a-b);
  return (a[(a.length-1)>>1]+a[a.length>>1])/2;
};
const round = n => Math.round(n*1000)/1000;
const phases = ["layered","hop1","hop5","hop10","hop20"];
const groups = {}, trials = [], reference = new Map();
let answers = 0, ids = 0;
for (const marker of fs.readdirSync(source).filter(x=>x.endsWith(".ok")).sort()) {
  const [variant, store, work, w, r] = marker.slice(0,-3).split("-");
  const width = Number(w), roundId = Number(r);
  assert(["rustfs","disk"].includes(store) && work === "path");
  assert(["original","a","b","c","d","abcd","acd"].includes(variant));
  assert([256,10000].includes(width) && Number.isInteger(roundId) && roundId > 0);
  const events = read(marker.slice(0,-3)+".jsonl");
  const cell = (groups[store+"-"+width]??={})[variant]??={runs:[]};
  const run = { round:roundId };
  const counters = events.filter(e=>e.counters);
  assert.deepEqual(counters.map(e=>e.counters),["before","after"]);
  const count = k=>{
    const field = "s3graph_"+k+"_total";
    const n = counters[1][field]-counters[0][field];
    assert(Number.isSafeInteger(n) && n>=0);
    return n;
  };
  assert.equal(count("queries"),24);
  assert.equal(count("query_timeouts"),0);
  assert.equal(count("result_rows"),24*width);
  const load = events.find(e=>e.write==="layered");
  assert.equal(load.clients,1);
  assert.equal(load.us.length,width===256 ? 5 : 200);
  const stages = events.filter(e=>e.phase);
  assert.deepEqual(stages.map(e=>e.phase),phases);
  for (const s of stages) {
    assert.equal(s.peak_bytes.length,store==="rustfs" ? 2 : 1);
    assert(s.hz>0 && s.wall_us>0);
    const row=run[s.phase]={
      dbMiB:round(s.peak_bytes[0]/1048576),
      totalMiB:round(s.combined_peak/1048576),
      dbCpuMs:round(s.ticks[0]*1000/s.hz),
      cpuMs:round(s.ticks.reduce((a,b)=>a+b)*1000/s.hz),
    };
    if (s.phase==="layered") {
      row.ms=round(s.wall_us/1000);
      continue;
    }
    const e=events.find(e=>e.read===s.phase);
    assert.equal(e.rows,width);
    assert.equal(e.us_bytes.length,6);
    const key=width+"-"+s.phase;
    const us=e.us_bytes.map(([duration,bytes])=>{
      assert(duration>0 && bytes>0);
      if(!reference.has(key)) reference.set(key,bytes);
      assert.equal(bytes,reference.get(key));
      return duration;
    });
    answers+=us.length;
    ids+=us.length*width;
    row.firstMs=round(us[0]/1000);
    row.ms=round(median(us.slice(1))/1000);
    row.minMs=round(Math.min(...us.slice(1))/1000);
    row.maxMs=round(Math.max(...us.slice(1))/1000);
  }
  run.io={gets:count("s3_gets"),storageBytes:count("storage_read_bytes"),
    rdfReads:count("rdf_reads"),rdfBytes:count("rdf_read_bytes"),
    allocatedBytes:events.at(-1).allocated_bytes,spills:count("workspace_spills")};
  assert(run.io.allocatedBytes>0);
  cell.runs.push(run);
  trials.push({variant,store,width,round:roundId,events});
}
for (const group of Object.values(groups)) for (const cell of Object.values(group)) {
  for (const phase of [...phases,"io"]) {
    const rows=cell.runs.map(run=>run[phase]);
    cell[phase]=Object.fromEntries(Object.keys(rows[0]).map(k=>[k,round(median(rows.map(row=>row[k])))]));
  }
}
assert(trials.length>0);
fs.mkdirSync(out,{recursive:true});
fs.writeFileSync(path.join(out,"trials.jsonl"),trials.map(t=>JSON.stringify(t)).join("\n")+"\n");
fs.writeFileSync(path.join(out,"summary.json"),JSON.stringify(groups,null,2)+"\n");
console.log({trials:trials.length,answers,ids});
for(const [name,group] of Object.entries(groups)) for (const [v,c] of Object.entries(group))
  console.log(name,v,c.runs.length,...phases.map(p=>c[p].ms),c.hop20.dbMiB,c.io.gets);
