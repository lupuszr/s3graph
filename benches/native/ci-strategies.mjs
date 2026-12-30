// Compare the candidate to its own defaults, keeping operation and workload fixed.
import {appendFileSync, readFileSync, readdirSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';

const directory = process.argv[2];
const groups = new Map();
for (const file of readdirSync(directory).filter(f => f.endsWith('.jsonl')).sort()) {
  const [meta, ...rows] = readFileSync(join(directory, file), 'utf8').trim().split('\n').map(JSON.parse);
  const {schema, candidate_sha256, profile, storage, layout, latency_ms, clients,
    instances, operations, stream_mib, strategy} = meta;
  for (const {side, phase, case: operation, sample} of rows) {
    if (side !== 'candidate') continue;
    const cohort = {schema, candidate_sha256, profile, storage, storage_lifetime:meta.storage_lifetime ?? "trial", layout, latency_ms, clients,
      instances, operations, stream_mib, operation, phase};
    const key = JSON.stringify(cohort);
    if (!groups.has(key)) groups.set(key, new Map());
    const arms = groups.get(key);
    if (!arms.has(strategy)) arms.set(strategy, {file, rounds:meta.rounds, samples:[]});
    const arm = arms.get(strategy);
    if (arm.file !== file) throw Error('Ambiguous cohort in ' + file + ' and ' + arm.file);
    arm.samples.push(sample);
  }
}

function medians({file, rounds, samples}) {
  if (samples.length !== rounds) throw Error('Missing observations for ' + file);
  const median = read => {
    const values = samples.map(read);
    return values.every(Number.isFinite) ? values.sort((a,b) => a-b)[Math.floor(values.length/2)] : null;
  };
  return {
    file, rounds,
    ms: median(s => s.elapsed_us / 1000),
    rssMiB: median(s => (s.resources.servers ?? s.resources.s3graph)?.rss / 1048576),
    cpuMs: median(s => (s.resources.servers ?? s.resources.s3graph)?.cpu_us / 1000),
    get: median(s => s.wire.GET), put: median(s => s.wire.PUT),
    flushMs: median(s => s.wal_flush_us == null ? null : s.wal_flush_us / 1000),
  };
}
const matrix = [];
for (const [key, arms] of groups) {
  if (arms.size === 1 && arms.has('default')) continue;
  if (!arms.has('default')) throw Error('Missing matched default for ' + key);
  const reference = medians(arms.get('default'));
  for (const [strategy, arm] of arms) {
    if (strategy === 'default') continue;
    matrix.push({...JSON.parse(key), strategy, reference, measured: medians(arm)});
  }
}
const lines = ['## Candidate strategies', '',
  'Medians on the same candidate and workload. Values run from default to selected strategy. The delay applies per storage request. WAL flush time is separate from acknowledgement. These comparisons are informational.',
  '', '| Store / delay | Operation | Strategy | ms | RSS MiB | CPU ms | GET | PUT | Flush ms |',
  '|---|---|---|---:|---:|---:|---:|---:|---:|'];
const fmt = n => n == null ? '—' : String(Number(n.toFixed(2)));
for (const {storage, latency_ms, operation, phase, strategy, reference, measured} of matrix) {
  const cells = ['ms','rssMiB','cpuMs','get','put'].map(k =>
    reference[k] == null && measured[k] == null ? '—' : fmt(reference[k]) + ' → ' + fmt(measured[k]));
  lines.push('| ' + [storage + ' / ' + latency_ms + ' ms', operation + ' / ' + phase,
    strategy, ...cells, fmt(measured.flushMs)].join(' | ') + ' |');
}
writeFileSync(join(directory,'strategies.json'),JSON.stringify(matrix) + '\n');
appendFileSync(process.env.GITHUB_STEP_SUMMARY, lines.join('\n') + '\n');
