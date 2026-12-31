// Run with Node.js 22+ and no dependencies. Include failed runs, but never score them.
import { strict as assert } from "node:assert";
import fs from "node:fs";
import path from "node:path";

const [source, output] = process.argv.slice(2);
if (!source || !output) throw Error("Usage: node summarize.mjs RESULTS OUTPUT");
const read = name => fs.readFileSync(path.join(source, name), "utf8").trim().split("\n").filter(Boolean).map(JSON.parse);
const median = xs => {
  const sorted = [...xs].sort((a,b)=>a-b);
  return (sorted[(sorted.length-1)>>1] + sorted[sorted.length>>1])/2;
};
const round = n => Math.round(n*1000)/1000;
const mb = bytes => bytes / 1048576;
const trials = [], table = {};
const markers = fs.readdirSync(source).filter(f => /\.(ok|fail)$/.test(f)).sort();
assert(markers.length > 0);
const seen = new Set();
for (const marker of markers) {
  const [stem, result] = marker.split(".");
  assert(!seen.has(stem));
  seen.add(stem);
  const [work, w, engine, store, mode, itr] = stem.split("-");
  const width = Number(w);
  const sync = engine === "memgraph" && Number(itr) > 3;
  const engineKey = sync ? "memgraph_sync" : engine + (store === "rustfs" ? "_s3" : "");
  const key = work === "write" ? "changes" : "edges" + width*20;
  const events = read(stem+".jsonl");
  const valid = result === "ok";
  const queryMs = engine === "sg" ? width === 10000 ? 90000 : 30000 : undefined;
  trials.push({engine, store, mode:engine === "sg" ? mode : undefined, queryMs,
    syncEach:engine === "memgraph" ? sync : undefined, work, width,
    round:Number(itr)-(sync?3:0), valid, events});
  if (!valid) continue;
  const bytes = events.at(-1).allocated_bytes;
  assert(bytes > 0, stem);
  if (work === "write") {
    assert.deepEqual(events.filter(e=>e.verified_edges).map(e=>e.verified_edges),[524,524]);
  } else if (engine === "hydra") {
    assert.equal(events.find(e=>e.indexed_edges)?.indexed_edges, width*20);
  }
  const phases = events.filter(e=>e.phase);
  assert.deepEqual(phases.map(e=>e.phase),work === "write"
    ? ["first12","seq256","parallel256","mixed256"] : ["layered","hop1","hop5","hop10","hop20"]);
  for (const p of phases) {
    const name = p.phase;
    const [client, ...other] = events.filter(e => e.read === name || e.write === name);
    assert(client && !other.length && p.hz > 0 && p.wall_us > 0);
    const us = client.us ?? client.us_bytes.map(([duration])=>duration);
    const count = client.read ? 6 : name === "first12" ? 12 : name === "layered" ? (width === 256 ? 5 : 200) : 256;
    assert.equal(us.length, count, stem);
    if (client.read) assert.equal(client.rows, width);
    else assert.equal(client.clients, name === "parallel256" ? 8 : 1);
    assert(us.every(n => Number.isFinite(n) && n>=0));
    assert.equal(p.peak_bytes.length,store === "rustfs" ? 2 : 1);
    const fields = {
      ms:(client.read ? median(us.slice(1)) : p.wall_us)/1000,
      ...(client.read ? {firstMs:us[0]/1000} :
        {p95Ms:[...us].sort((a,b)=>a-b)[Math.ceil(count*.95)-1]/1000,rate:count*1e6/p.wall_us}),
      dbMiB:mb(p.peak_bytes[0]), totalMiB:mb(p.combined_peak),
      dbCpuMs:p.ticks[0]*1000/p.hz, cpuMs:p.ticks.reduce((a,b)=>a+b)*1000/p.hz,
      storeMiB:mb(bytes),
    };
    const columns = (table[key]??={})[name]??={};
    const cell = columns[engineKey]??={runs:[]};
    cell.runs.push(Object.fromEntries(Object.entries(fields).map(([k,v])=>[k,round(v)])));
  }
}
for (const rows of Object.values(table)) for (const columns of Object.values(rows)) {
  for (const cell of Object.values(columns)) {
    for (const k of Object.keys(cell.runs[0])) cell[k] = round(median(cell.runs.map(run=>run[k])));
    const times = cell.runs.map(run=>run.ms);
    cell.range = [Math.min(...times), Math.max(...times)];
  }
}
fs.mkdirSync(output,{recursive:true});
fs.writeFileSync(path.join(output,"summary.json"),JSON.stringify(table,null,2)+"\n");
fs.writeFileSync(path.join(output,"trials.jsonl"),trials.map(t=>JSON.stringify(t)).join("\n")+"\n");
console.log(trials.length+" trials, "+trials.filter(t=>!t.valid).length+" incomplete");
if (trials.some(t=>!t.valid)) process.exitCode=1;
