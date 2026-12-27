// A fresh reader and a fresh local inference process per arm. Only the reader gets S3 credentials.
import { strict as assert } from "node:assert";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { readFileSync, mkdirSync, writeFileSync, existsSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const [prepared, payload, runtime, output, dataset, backend, extra] = process.argv.slice(2);
const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../..");
const binary = process.env.PUBLIC_KB_BIN || resolve(root, "target/release/examples/public_kb");
const pins = {
  full: [3080, "3e303c263a8e327c7996580ab6694609d4c056ea5056c2b790f3f0443fbbc111"],
  small: [151, "40f669e9e4e5c5b476a7267406ebc688ac018f31ca8b6846eda69a48af994b89"]
};
const pair = ["--heuristics","--heuristics-walk","--heuristics-names","--udpipe","--transitions"].includes(extra);
assert(!extra || pair || ["--relations","--relations-only","--routing"].includes(extra));
assert(Object.hasOwn(pins, dataset) && ["rustfs","disk"].includes(backend),
  "Usage: node run.mjs PREPARED PAYLOAD RUNTIME NEW_NAME full|small rustfs|disk [--relations|--relations-only|--routing|--heuristics|--heuristics-walk|--heuristics-names|--udpipe|--transitions]");
assert(/^[a-zA-Z0-9_-]+$/.test(output));
const db = resolve(prepared);
const dir = resolve(db, output);
const [count, pin] = pins[dataset];
assert.equal(JSON.parse(readFileSync(resolve(db, "data/pin.json"))).sha256, pin);
assert(!existsSync(dir), "Use a fresh output directory");
const env = { PATH: process.env.PATH, HOME: process.env.HOME };
if (extra === "--transitions") {
  for (const key of ["S3GRAPH_TRANSITION", "S3GRAPH_IMITATION"]) {
    assert(process.env[key] && existsSync(process.env[key]), "Missing checkpoint " + key);
  }
}
if (extra === "--udpipe") {
  const parsed = JSON.parse(readFileSync(process.env.S3GRAPH_UDPIPE_CONTEXT, "utf8"));
  const input = readFileSync(resolve(db,"english.json"));
  assert.equal(parsed.summary.inputSha256, createHash("sha256").update(input).digest("hex"));
  assert.equal(parsed.summary.modelSha256, "784bd0fa85e3d831fd02a55290d0acfd05c953159dc38cc33d52e1b28add9957");
  assert.equal(parsed.summary.questions, 150);
  for (const {text} of JSON.parse(input)) assert(parsed.rows[text]?.syntax);
}
const reader = { ...env };
if (backend === "rustfs") {
  for (const k of ["AWS_ENDPOINT_URL_S3","AWS_CA_BUNDLE","AWS_ACCESS_KEY_ID","AWS_SECRET_ACCESS_KEY",
    "AWS_DEFAULT_REGION","QA_BUCKET","QA_PREFIX"]) {
    assert(process.env[k], "Missing " + k);
    reader[k] = process.env[k];
  }
  assert(/^https:\/\/127\.0\.0\.1:\d+$/.test(reader.AWS_ENDPOINT_URL_S3));
}
const modes = {
  baseline: [], final: ["--final-choice"], more: ["--extra-probes", "32"],
  negative: ["--negative-feedback"], joint: ["--final-choice","--extra-probes","32","--negative-feedback"],
};
if (extra === "--relations-only") {
  for (const k of ["more","negative","joint"]) delete modes[k];
}
if (extra === "--routing" || pair) {
  for (const k of Object.keys(modes)) delete modes[k];
  const budget = ["--exploration-reads","128"];
  const four = ["--entity-routes","--verified-exit","--choose-first",...budget];
  const combined = [...four,"--direct-first","--batch-expansion"];
  const common = extra === "--heuristics-walk" ? [] : combined;
  Object.assign(modes, pair ? {
    ...(extra === "--transitions" ? {
      imitation:common, imitationBare:[...common,"--no-question-heuristics"],
      native:common, nativeBare:[...common,"--no-question-heuristics"],
      defer:common, deferBare:[...common,"--no-question-heuristics"],
    } : {}),
    rules: common, ablated: [...common,"--no-question-heuristics"],
    ...(extra === "--heuristics-names" ? {names:[...common,"--no-question-heuristics","--exact-mentions"]} : {}),
    ...(extra === "--udpipe" ? {udpipe:[...common,"--no-question-heuristics"], rulesUdpipe:common} : {}),
  } : {
    combined, budget, four, baseline: [], direct: ["--direct-first"], early: ["--verified-exit"],
    entity: ["--entity-routes"], choose: ["--choose-first"], batch: ["--batch-expansion"],
  });
} else if (extra) {
  for (const choice of ["cosine","model","fusion"]) modes[choice] = ["--relation-ranker", choice];
}
const args = ["--arm","rank","--max-probes","64","--predicates","--choice-only","--explore","backtrack",
  "--on-defer","inspect","--tools","plain","--require-sections",String(count),"--max-gets","8192",
  "--max-bytes",String(256 << 20),"--seconds","90"];
if (backend === "rustfs") args.push("--rustfs");
mkdirSync(dir);
const runs = Object.entries(modes);
if (extra === "--udpipe" && process.env.S3GRAPH_UDPIPE_REVERSE === "1") runs.reverse();
if (extra === "--transitions" && process.env.S3GRAPH_REVERSE === "1") runs.reverse();
for (const [arm, options] of runs) {
  console.log(new Date().toISOString(), dataset, backend, arm);
  const target = resolve(dir, arm);
  const modelEnv = ["udpipe","rulesUdpipe"].includes(arm)
    ? {...env, S3GRAPH_UDPIPE_CONTEXT:process.env.S3GRAPH_UDPIPE_CONTEXT} : env;
  const imitation = arm === "imitation" || arm === "imitationBare";
  const native = imitation || arm === "native" || arm === "nativeBare";
  const defer = arm === "defer" || arm === "deferBare";
  const weights = native && resolve(imitation ? process.env.S3GRAPH_IMITATION : process.env.S3GRAPH_TRANSITION);
  const bridge = native || defer ? null : spawn(process.execPath, [resolve(here,"../serve.mjs"),resolve(runtime),resolve(runtime,"17"),"0"],
    {stdio:["ignore","pipe","inherit"],env:modelEnv});
  const finished = bridge && once(bridge, "exit");
  const data = bridge && createInterface({input:bridge.stdout})[Symbol.asyncIterator]();
  let startup, start, wall, rssKiB = 0;
  try {
    if (bridge) {
      startup = JSON.parse((await data.next()).value);
      assert.equal(startup.checkpoint, "1a27d9ce0f44ddb8e3247aec245e3c05e2425996d5ff0def114a093c58c464de");
    } else {
      startup = {checkpoint:native ? createHash("sha256").update(readFileSync(weights)).digest("hex") : "defer"};
    }
    const decision = native ? ["--transition-model",weights] : defer ? ["--defer-controller"]
      : ["--bekko-17m","127.0.0.1:" + startup.port];
    const command = [binary,db,"policy-replay",resolve(payload,"model.json"),resolve(payload,"vec"),
      target,...args,...decision,...options];
    const mac = extra === "--transitions" && process.platform === "darwin";
    if (mac) command.unshift("/usr/bin/time","-l");
    start = performance.now();
    const child = spawn(command[0],command.slice(1),{env:reader,stdio:["ignore","inherit",mac?"pipe":"inherit"]});
    let stderr = "";
    if (mac) child.stderr.on("data",chunk=>{stderr+=chunk;});
    const sample = setInterval(() => {
      if (process.platform !== "linux") return;
      try {
        const mem = readFileSync("/proc/" + child.pid + "/status","utf8");
        rssKiB = Math.max(rssKiB, Number(mem.match(/^VmHWM:\s+(\d+)/m)?.[1] || 0));
      } catch (e) { if (e.code !== "ENOENT") throw e; }
    },200);
    try {
      const [code] = await once(child, "close");
      if (code !== 0 && mac) console.error(stderr.slice(-1024));
      assert.equal(code,0);
      if (mac) rssKiB = Number(stderr.match(/(\d+)\s+maximum resident set size/)[1])/1024;
    }
    finally { clearInterval(sample); }
    wall = (performance.now() - start) / 1000;
  } finally {
    bridge?.kill("SIGTERM");
    await finished;
  }
  const log = extra === "--transitions" ? readFileSync(resolve(target,"decisions.jsonl"),"utf8").trim() : "";
  const records = log ? log.split("\n").map(l=>JSON.parse(l)) : [];
  const stats = bridge ? JSON.parse((await data.next()).value) : {calls:records.length,usage:{maxRSS:null}};
  if (extra === "--transitions") {
    assert.equal(stats.calls,records.length);
    stats.votes = records.filter(r=>r.scores).reduce((n,r)=>n+r.scores.length,0);
    stats.handoffs = records.filter(r=>{
      const c = r.decision?.Choice;
      return c && c.abstain >= Math.max(...c.probabilities);
    }).length;
  }
  writeFileSync(resolve(target,"profile.json"), JSON.stringify({startup,stats,wall,rssKiB}));
  const grade = spawn(binary,[db,"grade-live",resolve(payload,"qald-test.json"),resolve(target,"rows.jsonl"),
    resolve(target,"graded")],{env,stdio:"inherit"});
  assert.equal((await once(grade,"exit"))[0],0);
}
