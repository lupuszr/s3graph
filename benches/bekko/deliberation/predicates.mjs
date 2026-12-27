// Paired, question-level checks of directed predicate routing on the frozen All model.
// Each directory contains five fresh processes, plus either ../timing.jsonl
// (Linux wait4, RSS in bytes) or one GNU or macOS time profile per arm.
import { strict as assert } from "node:assert";
import { readFileSync as read, existsSync } from "node:fs";
import { resolve } from "node:path";
import { createHash } from "node:crypto";

const [dir, build, previous, repeat] = process.argv.slice(2);
assert(previous, "usage: node predicates.mjs TRIAL BUILD_JSON LEARNING_JSON [REVERSED_CONTROL_OR_REPEAT_BASELINE]");
const json = path => JSON.parse(read(path, "utf8"));
const lines = path => read(path, "utf8").trim().split("\n").map(x => JSON.parse(x));
const hash = value => createHash("sha256").update(JSON.stringify(value)).digest("hex");
const arms = ["baseline", "index", "cosine", "cap", "combined"];
const prior = json(previous);
const {conditions} = prior;
const model = prior.result.all.extension;
const {io: cost, ...prep} = json(build);
assert.equal(prep.catalog, conditions.catalog);
assert.equal(prep.routes, conditions.entity.prepared);
assert.equal(prep.entities, conditions.entity.terms);
assert.equal(prep.postings, conditions.entity.postings);
assert.match(prep.digest, /^[0-9a-f]{64}$/);
assert.equal(model.mode, "All");
assert.equal(conditions.sections, conditions.rustfs ? 3080 : 151);
assert.equal(conditions.routing.exploration_reads, 128);
assert.equal(conditions.max_probes, 64);
assert.equal(cost.gets, 0);
const inputs = prior.result.all.cases;
assert.equal(inputs.length, 150);
assert.equal(new Set(inputs.map(q => q.id)).size, 150);
const sum = (rows, field) => rows.reduce((n, q) => n + Number(q[field]), 0);
const pick = (row, keys) => Object.fromEntries(keys.map(k => [k,row[k]]));
const counters = ["reads","gets","bytes","decoded","relation_inventories","relation_hits","relation_skips"];
const directions = ["inventory_reads","page_reads","partial_inventories","relation_stops","predicates",
  "anchor_scores","semantic_scores","semantic_reorders","pages"];
const totals = ["us","review","probes", ...counters,...directions];
// Use the same paired question resampling and seed as learned.mjs.
function interval(deltas) {
  let seed = 27;
  const samples = Array.from({length:10000}, () => {
    let total = 0;
    for (let i=0; i<deltas.length; i++) {
      seed ^= seed << 13;
      seed ^= seed >>> 17;
      seed ^= seed << 5;
      total += deltas[Math.floor((seed >>> 0) / 2**32 * deltas.length)];
    }
    return total * 100 / deltas.length;
  }).sort((a,b)=>a-b);
  return [samples[249], samples[9749]];
}
function compare(base, cases) {
  const changes = test => cases.filter((row, i) => test(row, base[i])).map(q => q.id);
  return {
    f1Change: (sum(cases,"f1")-sum(base,"f1"))*100/base.length,
    interval: interval(cases.map((q,i) => q.f1-base[i].f1)),
    gainedExact: changes((q,b) => q.exact && !b.exact),
    lostExact: changes((q,b) => !q.exact && b.exact),
    answers: changes((q,b) => q.answer !== b.answer),
    queries: changes((q,b) => q.query !== b.query),
    traces: changes((q,b) => q.trace !== b.trace),
    improved: changes((q,b) => q.f1 > b.f1),
    lost: changes((q,b) => q.f1 < b.f1),
  };
}
function resources(path, names) {
  const timing = resolve(path, names.length === 1 ? "timing.jsonl" : "../timing.jsonl");
  if (existsSync(timing)) {
    const runs = lines(timing);
    assert.deepEqual(runs.map(q => q.arm),names);
    return Object.fromEntries(runs.map(({arm, ...r}) => [arm,r]));
  }
  return Object.fromEntries(names.map(arm => {
    const text = read(resolve(path,arm+".profile"), "utf8");
    const gnu = text.match(/^([\d.]+) ([\d.]+) ([\d.]+) (\d+)$/m);
    if (gnu) {
      const [,seconds,user,system,kib] = gnu.map(Number);
      return [arm,{seconds,user,system,rss:kib*1024}];
    }
    const [,wall,user,system] = text.match(/([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys/);
    const [,rss] = text.match(/(\d+)\s+maximum resident set size/);
    return [arm,{seconds:+wall,user:+user,system:+system,rss:+rss}];
  }));
}
function trial(path, names) {
  const measurements = resources(path, names);
  const results = {};
  for (const arm of names) {
    const file = name => resolve(path,arm,name);
    const index = arm === "index" || arm === "combined";
    const cosine = arm === "cosine" || arm === "combined";
    const cap = arm === "cap" || arm === "combined";
    const {io, us, extension, shared_setup, entity, rank_predicates, relation_reads, predicate_sha256,
        ...common} = json(file("setup.json"));
    const {entity: prevEntity, ...prevCommon} = conditions;
    assert.deepEqual(common,prevCommon);
    assert.deepEqual(extension,model);
    assert.equal(shared_setup,false);
    assert.equal(io.cache_bytes,0);
    assert.equal(io.cache_limit_bytes,64*1024*1024);
    assert.equal(predicate_sha256,index ? prep.digest : null);
    assert.equal(rank_predicates,cosine);
    assert.equal(relation_reads,cap ? 16 : null);
    assert.deepEqual({...entity, retained_bytes:prevEntity.retained_bytes},prevEntity);
    assert(index ? entity.retained_bytes > prevEntity.retained_bytes :
      entity.retained_bytes === prevEntity.retained_bytes);
    assert(measurements[arm].rss > 0 && measurements[arm].seconds > 0);
    assert.equal(read(file("complete"),"utf8").trim(),"ok");
    const scores = lines(file("graded/scores.jsonl"));
    const grade = json(file("graded/summary.json"));
    const rows = lines(file("rows.jsonl"));
    for (const data of [scores,rows]) assert.deepEqual(data.map(q=>q.id),inputs.map(q=>q.id));
    const stops = {};
    const cases = rows.map((row,i) => {
      const {id,io,directions:d,cost,us,stop} = row;
      const {exact,f1} = scores[i].local;
      assert(typeof exact === "boolean" && f1>=0 && f1<=1);
      assert(Array.isArray(row.answers) && stop && row.learned);
      assert(io.gets===cost.gets && io.gets <= conditions.max_gets && cost.bytes<=conditions.max_bytes);
      assert(cost.probes <= conditions.max_probes);
      assert.equal(io.gets,conditions.rustfs ? io.reads : 0);
      assert(d.inventory_reads+d.page_reads<=conditions.routing.exploration_reads);
      assert(d.max_relation_reads<=(cap ? 16 : 0));
      if (!index) assert.equal(io.relation_inventories + io.relation_skips + io.relation_hits,0);
      if (!cosine) assert.equal(d.semantic_scores + d.anchor_scores + d.semantic_reorders,0);
      if (!cap) assert.equal(d.relation_stops,0);
      stops[stop]=(stops[stop]??0)+1;
      const q = {id, exact,f1,stop,us,review:row.review_used,probes:cost.probes,
        answer:hash([...new Set(row.answers)].sort()),trace:hash(row.exploration.events),
        query:hash(row.query ?? row.candidate_query ?? null), max_relation_reads:d.max_relation_reads,
        ...pick(io,counters), ...pick(d,directions)};
      assert(totals.every(k => Number.isSafeInteger(Number(q[k])) && Number(q[k])>=0));
      return q;
    });
    const t = Object.fromEntries(totals.map(k=>[k,sum(cases,k)]));
    assert(!index || t.relation_inventories>0);
    assert(!cosine || t.semantic_scores>0);
    assert.equal(grade.local.exact,sum(cases,"exact"));
    assert(Math.abs(grade.local.macro_f1-sum(cases,"f1")/1.5)<1e-9);
    const sorted = cases.map(q=>q.us).sort((a,b)=>a-b);
    const metrics = {p50_us:(sorted[74]+sorted[75])/2, p95_us:sorted[142],
      max_relation_reads:Math.max(...cases.map(q=>q.max_relation_reads)),
      capped_questions:cases.filter(q=>q.relation_stops>0).length,
      other_reads:t.reads-t.inventory_reads-t.page_reads,
      at_budget:cases.filter(q=>q.inventory_reads+q.page_reads===128).length};
    results[arm]={...grade.local,planned:grade.planned,stops,totals:t,metrics,
      setup:{us,reads:io.reads,gets:io.gets,bytes:io.bytes,retained_bytes:entity.retained_bytes},
      process:measurements[arm], paired:compare(results.baseline?.cases??inputs,cases),cases};
  }
  return results;
}
const result=trial(dir,arms);
if (repeat) {
  const names = conditions.rustfs ? ["baseline"] : arms;
  const second=trial(repeat,names);
  for (const arm of names) {
    const {cases,process,setup} = second[arm];
    const stable = rows => rows.map(({us,...other})=>other);
    assert.deepEqual(stable(cases),stable(result[arm].cases),arm+" changed on repeat");
    result[arm][conditions.rustfs ? "after" : "reverse"]={process,setup,us:cases.map(q=>q.us)};
  }
}
console.log(JSON.stringify({conditions,model,build:{...prep,...pick(cost,["reads","gets","decoded"]),read_bytes:cost.bytes},
    baselineReference:"previous all",comparisonReference:"current baseline",result},null,2));
