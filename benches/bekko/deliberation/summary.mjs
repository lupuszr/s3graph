// Compare every attempted question, including empty answers and exhausted budgets.
import { strict as assert } from "node:assert";
import { readFileSync, existsSync } from "node:fs";
import { resolve } from "node:path";
import { createHash } from "node:crypto";

const [input] = process.argv.slice(2);
assert(input,"Usage: node summary.mjs DIRECTORY");
const sum = a => a.reduce((n, v) => n + v, 0);
const digest = array => createHash("sha256").update(JSON.stringify(array)).digest("hex");
// The bridge adds syntax after the walker logs its input. The first call for a
// question can be paired exactly. Later calls can follow different branches.
function firstVotes(arm) {
  const first = new Map();
  const log = readFileSync(resolve(input,arm,"decisions.jsonl"),"utf8").trim();
  for (const line of log.split("\n")) {
    const {input: request, decision} = JSON.parse(line);
    if (first.has(request.question)) continue;
    const {probabilities, abstain} = decision.Choice;
    assert.equal(probabilities.length, request.paths.length);
    const scores = [...probabilities,abstain];
    first.set(request.question, {request, best:scores.indexOf(Math.max(...scores))});
  }
  return first;
}
function voteChanges(arm,control) {
  const before = firstVotes(control), after = firstVotes(arm);
  assert.equal(before.size,after.size);
  let changed = 0;
  for (const [question, row] of before) {
    const other = after.get(question);
    assert.deepEqual(other.request,row.request);
    if (other.best !== row.best) changed++;
  }
  return {firstChoices:before.size, changedFirstArgmax:changed};
}
const report = {};
let reference, common;
const paired = existsSync(resolve(input,"rules"));
const routing = paired || existsSync(resolve(input,"combined"));
const arms = paired ? ["rules","ablated"] : routing ? ["baseline","entity","early","choose","budget","four","direct","batch","combined"] : ["baseline","final","more","negative","joint"];
if (paired && existsSync(resolve(input,"names"))) arms.push("names");
for (const arm of ["udpipe","rulesUdpipe"]) {
  if (paired && existsSync(resolve(input,arm))) arms.push(arm);
}
const rankers = {cosine:"Cosine",model:"Model",fusion:"Fusion"};
if (existsSync(resolve(input, "cosine"))) {
  if (!existsSync(resolve(input, "more"))) arms.splice(2);
  arms.push(...Object.keys(rankers));
}
let menus;
for (const name of arms) {
  const read = f => readFileSync(resolve(input,name,f), "utf8").trim();
  const json = f => JSON.parse(read(f));
  const lines = f => read(f).split("\n").map(l => JSON.parse(l));
  assert.equal(read("complete"),"ok");
  const setup = json("setup.json"), profile = json("profile.json");
  const syntax = profile.stats.udpipe;
  assert.equal(!!syntax,["udpipe","rulesUdpipe"].includes(name));
  if (syntax) {
    assert.equal(syntax.questions,150);
    assert.equal(syntax.annotatedCalls,profile.stats.calls);
    assert(syntax.annotatedQuestions > 0 && syntax.annotatedQuestions <= syntax.questions);
    assert(syntax.maxPrefixTokens > 0 && syntax.maxPrefixTokens < syntax.limit);
    Object.assign(syntax, voteChanges(name,name === "udpipe" ? "ablated" : "rules"));
    assert.equal(syntax.firstChoices,syntax.annotatedQuestions);
  }
  const scores = lines("graded/scores.jsonl"), rows = lines("rows.jsonl");
  const local = json("graded/summary.json").local;
  const ids = rows.map(row => row.id);
  assert.equal(ids.length, 150);
  assert.equal(new Set(ids).size, 150);
  assert.deepEqual(ids,scores.map(q => q.id));
  assert.deepEqual(setup.deliberation,{
    ...(rankers[name] ? {relation_ranker:rankers[name]} : {}),
    final_choice:["final","joint"].includes(name),
    extra_probes:["more","joint"].includes(name) ? 32 : 0,
    negative_feedback:["negative","joint"].includes(name)
  });
  if (routing) {
    const arm = paired ? (setup.entity ? "combined" : "baseline") : name;
    if (paired) {
      assert.equal(setup.question_heuristics, ["rules","rulesUdpipe"].includes(name));
      assert.equal(setup.exact_mentions ?? false, name === "names");
    }
    assert.deepEqual(setup.routing, {
      direct_first: ["direct","combined"].includes(arm),
      batch_expansion: ["batch","combined"].includes(arm),
      verified_exit: ["early","four","combined"].includes(arm),
      choose_first: ["choose","four","combined"].includes(arm),
      exploration_reads: ["budget","four","combined"].includes(arm) ? 128 : null,
    });
    assert.equal(!!setup.entity, ["entity","four","combined"].includes(arm));
    if (setup.entity) assert.equal(setup.entity.vocabulary,"ranked-endpoints");
  }
  const conditions = Object.fromEntries(["catalog","frontier","seeds","weights","rustfs","sections","max_gets",
    "max_bytes","max_probes","seconds","arm","predicates","tools","explore","on_defer"].map(k=>[k,setup[k]]));
  if (routing) {
    conditions.readerCacheBytes = setup.io.cache_limit_bytes;
    conditions.fanout = setup.fanout;
    conditions.turns = setup.turns;
  }
  conditions.checkpoint = profile.startup.checkpoint;
  if (paired) {
    conditions.decisions = setup.decisions;
    conditions.indexTerms = setup.entity?.terms ?? null;
    conditions.indexPostings = setup.entity?.postings ?? null;
    conditions.routing = setup.routing;
    conditions.policyVectorBytes = setup.policy_vector_bytes;
    assert.equal(conditions.readerCacheBytes, 64 << 20);
    assert.equal(conditions.decisions.live, true);
    assert(profile.stats.calls > 0);
  }
  common ??= conditions;
  assert.deepEqual(common,conditions);
  const timings = rows.map(q=>q.us).sort((a,b)=>a-b);
  const totals = f => sum(rows.map(f));
  const questions = rows.map((r,i) => {
    assert.equal(r.io.gets,r.cost.gets);
    assert.equal(r.io.bytes,r.cost.bytes);
    assert(r.cost.gets <= setup.max_gets && r.cost.bytes <= setup.max_bytes);
    assert(r.cost.probes <= setup.max_probes + setup.deliberation.extra_probes);
    let metrics = {};
    if (routing) {
      if (paired && !setup.question_heuristics) {
        assert.equal(r.navigation.direct_attempts + r.navigation.direct_exits + r.io.lazy_exits, 0);
        const candidate = r.query ?? r.candidate_query;
        if (candidate) assert(candidate.startsWith("SELECT DISTINCT"));
      }
      const d = r.directions;
      const exploratory = d.inventory_reads + d.page_reads;
      const requests = r.cost.reads + r.cost.http;
      assert(exploratory <= requests);
      if (setup.routing.exploration_reads !== null) assert(exploratory <= setup.routing.exploration_reads);
      metrics = { inventoryReads:d.inventory_reads, pageReads:d.page_reads,
        verificationReads:requests - exploratory, routeCalls:d.route_calls,
        directRoutes:d.direct_routes, sideRoutes:d.side_routes,
        partialInventories:d.partial_inventories, entityProbes:r.io.entity_probes,
        idHits:r.io.entity_id_hits, totalReads:requests,
        batches:r.io.expansion_batches, directAttempts:r.navigation.direct_attempts,
        directExits:r.navigation.direct_exits, lazyExits:r.io.lazy_exits, hits:r.io.hits,
        gapBytes:r.io.gap_bytes, ibfProbes:r.io.ibf_probes };
    }
    return {
      ...metrics,
      id:r.id, exact:scores[i].local.exact, f1:scores[i].local.f1,
      answerSha256:digest([...new Set(r.answers)].sort()),
      querySha256:digest(r.query ?? r.candidate_query ?? null), stop:r.stop,
      us:r.us, gets:r.io.gets, bytes:r.io.bytes, probes:r.cost.probes,
      modelUs:r.cost.model_us, ...r.deliberation
    };
  });
  if (rankers[name]) {
    const current = questions.map(q=>[q.id,q.pool_sha256,q.eligible_paths]);
    menus ??= current;
    assert.deepEqual(current, menus, "different candidate pools");
  }
  reference ??= questions;
  assert.deepEqual(reference.map(q=>q.id),ids);
  const changed = f => questions.filter((q,i)=>f(q,reference[i])).map(q=>q.id);
  assert.equal(local.exact,questions.filter(q=>q.exact).length);
  assert(Math.abs(local.macro_f1 - sum(questions.map(q=>q.f1)) * 100 / 150) < 1e-6);
  report[name] = {
    ...(syntax ? {udpipe: syntax} : {}),
    ...(paired ? {questionHeuristics:setup.question_heuristics,exactMentions:setup.exact_mentions ?? false} : {}),
    ...(routing ? {
      setupIndex:setup.entity, routing:setup.routing,
      costs:Object.fromEntries(["inventoryReads","pageReads","verificationReads","routeCalls","directRoutes","sideRoutes",
        "partialInventories","entityProbes","idHits","totalReads","batches","directAttempts","directExits","lazyExits","hits","gapBytes","ibfProbes"].map(k => [k,sum(questions.map(q => q[k]))]))
    } : {}),
    exact:local.exact, f1:local.macro_f1, precision:local.precision, recall:local.recall,
    answerChanges:changed((q,r)=>q.answerSha256!==r.answerSha256),
    improved:changed((q,r)=>q.f1>r.f1), worsened:changed((q,r)=>q.f1<r.f1),
    exactGains:changed((q,r)=>q.exact&&!r.exact), exactLosses:changed((q,r)=>!q.exact&&r.exact),
    medianMs:(timings[74]+timings[75])/2000, p95Ms:timings[142]/1000, totalUs:sum(timings),
    setupUs:setup.us, openGets:setup.io.gets, openBytes:setup.io.bytes, wallSeconds:profile.wall,
    gets:totals(q=>q.io.gets), bytes:totals(q=>q.io.bytes), decoded:totals(q=>q.io.decoded),
    modelCalls:profile.stats.calls, modelUs:totals(q=>q.cost.model_us), modelKiB:profile.stats.usage.maxRSS,
    clientKiB:profile.rssKiB || null,
    extensions:totals(q=>Number(q.deliberation?.extended ?? false)),
    offers:totals(q=>Number(q.deliberation?.extension_offered ?? false)),
    extraProbes:totals(q=>q.deliberation?.extra_probes ?? 0),
    demotions:totals(q=>q.deliberation?.demoted ?? 0),
    switched:totals(q=>Number(q.deliberation?.verified_change ?? false)),
    lateCalls:totals(q=>q.deliberation?.calls ?? 0),
    stops:Object.fromEntries([...new Set(rows.map(q=>q.stop))].map(k=>[k,rows.filter(q=>q.stop===k).length])),
    questions
  };
}
console.log(JSON.stringify({common,report},null,2));
