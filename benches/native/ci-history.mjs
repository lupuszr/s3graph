// Maintain a small rolling series of comparable default, main-branch runs.
// Only merge data from earlier pushes to main. Never execute artifact contents.
import {readFileSync, writeFileSync, appendFileSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import {join} from 'node:path';

const env = process.env;
const out = process.argv[2];
const archive = join(out, 'history.json');
const headers = {Authorization: 'Bearer ' + env.GH_TOKEN, Accept:'application/vnd.github+json'};
const repo = 'https://api.github.com/repos/' + env.GITHUB_REPOSITORY;

async function get(path) {
  const res = await fetch(repo + path, {headers, signal:AbortSignal.timeout(20000)});
  if (!res.ok) throw Error('GitHub artifact request failed: ' + res.status);
  return res.json();
}
async function previous() {
  if (!env.GH_TOKEN) return process.argv[3] ? JSON.parse(readFileSync(process.argv[3])) : [];
  const {workflow_runs:runs} = await get('/actions/workflows/engine.yml/runs?branch=main&event=push&per_page=20');
  for (const run of runs) {
    if (run.id >= Number(env.GITHUB_RUN_ID) || run.head_repository?.full_name !== env.GITHUB_REPOSITORY) continue;
    const {artifacts} = await get('/actions/runs/' + run.id + '/artifacts');
    const file = artifacts.find(a => !a.expired && a.name.startsWith('engine-'+run.head_sha+'-'));
    if (!file || file.size_in_bytes > 32*1024*1024) continue;
    const zip = join(env.RUNNER_TEMP, 'previous-engine.zip');
    const resp = await fetch(repo + '/actions/artifacts/'+file.id+'/zip', {headers, signal:AbortSignal.timeout(30000)});
    if (!resp.ok) throw Error('GitHub artifact download failed: ' + resp.status);
    writeFileSync(zip, new Uint8Array(await resp.arrayBuffer()));
    const options = {encoding:'utf8',maxBuffer:16*1024*1024};
    if (!execFileSync('unzip',['-Z1',zip],options).split('\n').includes('history.json')) continue;
    return JSON.parse(execFileSync('unzip',['-p',zip,'history.json'],options));
  }
  return [];
}

const median = a => a.sort((a,b)=>a-b)[Math.floor(a.length/2)];
const current = {sha:env.GITHUB_SHA, at:new Date().toISOString(), samples:{}};
for (const backend of ['disk','rustfs']) {
  const [meta,...rows] = readFileSync(join(out,backend+'-core.jsonl'),'utf8').trim().split('\n').map(JSON.parse);
  if (meta.profile !== 'main' || meta.strategy !== 'default' || meta.storage !== backend) throw Error('wrong sample cohort');
  const stats = new Map();
  for (const {side, sample, phase, case:name} of rows) {
    if (side !== 'candidate') continue;
    // Preserve historical keys for disk and isolated per-trial samples.
    const lifetime = meta.storage_lifetime === 'job' ? ['job'] : [];
    const key = [meta.schema,backend,...lifetime,meta.latency_ms,meta.operations,meta.clients,meta.instances,meta.stream_mib,meta.layout,name,phase].join('|');
    if (!stats.has(key)) stats.set(key,[]);
    stats.get(key).push(sample);
  }
  for (const [id,values] of stats) {
    if (values.length !== meta.rounds) throw Error('missing pairs for ' + id);
    const metrics = {ms:s=>s.elapsed_us/1000, rssMiB:s=>(s.resources.servers ?? s.resources.s3graph)?.rss/1048576,
      diskMiB:s=>s.disk.allocated/1048576, cpuMs:s=>(s.resources.servers ?? s.resources.s3graph)?.cpu_us/1000,
      get:s=>s.wire.GET, put:s=>s.wire.PUT};
    current.samples[id] = {};
    for (const [metric,read] of Object.entries(metrics)) {
      const nums=values.map(read);
      if(nums.every(Number.isFinite)) current.samples[id][metric]=median(nums);
    }
  }
}
let prior=[];
try {
  prior=await previous();
  if (!Array.isArray(prior)) throw Error('invalid history');
} catch (e) {
  console.warn('::warning::History unavailable. Starting a new series. '+e.message);
  prior=[];
}
prior=prior.filter(p=>p.sha!==current.sha && p.samples && Date.parse(p.at)<Date.parse(current.at)).slice(-179);
const d30=prior.findLast(p=>Date.parse(p.at)<=Date.now()-30*86400000);
const release=prior.findLast(p=>p.sha===env.RELEASE_SHA);
const report=['## Main history','',
  'Median latency in ms. Historical observations span different runners and do not gate merges. A dash means no comparable run.',
  '', '| Storage / operation / phase | Now | Prior | 30 days | Release | Best prior |','|---|---:|---:|---:|---:|---:|'];
for(const [key,{ms}] of Object.entries(current.samples)){
  const all = prior.map(p=>p.samples[key]?.ms).filter(Number.isFinite);
  const parts=key.split('|');
  const cells=[ms,...[prior.at(-1),d30,release].map(p=>p?.samples[key]?.ms),Math.min(...all)]
    .map(n=>Number.isFinite(n)?n.toFixed(2):'—');
  report.push('| '+[parts[1],...parts.slice(-2)].join(' / ')+' | '+cells.join(' | ')+' |');
}
writeFileSync(archive,JSON.stringify([...prior,current])+'\n');
appendFileSync(env.GITHUB_STEP_SUMMARY,report.join('\n')+'\n');
