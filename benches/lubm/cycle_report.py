"""Audit the cycle experiment, including every answer on the two embedded engines."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
from statistics import median

from compare_lubm import check, compare

CYCLES = ('q02', 'q09')
EMBEDDED = {'oxigraph', 'blazegraph'}
QUERIES = [f'q{i:02}' for i in range(1, 15)]


def audit(folder, oracle):
    m = json.loads((folder / 'manifest.json').read_bytes())
    check(hashlib.sha256(oracle.read_bytes()).hexdigest() == m['oracle'], 'reference changed')
    ref = json.loads(oracle.read_bytes())
    engines = list(m['binary_sha256'])
    check(set(engines) in ({'prior', 'hypergraph'}, {'prior', 'hypergraph'} | EMBEDDED),
          'unexpected set of workers')
    check(m['queries'] == QUERIES, 'incomplete query list')
    series, = m['series']
    queries = [q for q in QUERIES if series != 'without9' or q != 'q09']
    multi = len(m['objects']) > 1
    check(not (EMBEDDED.intersection(engines) and m['remote']), 'embedded remote worker')
    data, opens = {}, {e: [] for e in engines}
    trials = range(1, m['trials'] + 1)
    gz = folder / 'runs.jsonl.gz'
    with gzip.open(gz, 'rt') if gz.exists() else (folder / 'runs.jsonl').open() as f:
        for w in map(json.loads, f):
            e, t = w['engine'], w['trial']
            check(e in engines and t in trials and w['series'] == series, 'unexpected worker')
            check('error' not in w and w['status'] == 0 and w['peak_bytes'] <= 256 << 20,
                  'worker failure')
            order = w['order'][:len(w['order']) // 2]
            check(order + order == w['order'] and (len(order) == 1 if series == 'stream'
                  else sorted(order) == queries), 'wrong order')
            opens[e].append(w['open_ms'])
            check(len(w['order']) == len(w['runs']), 'incomplete worker')
            for j, (q, r) in enumerate(zip(w['order'], w['runs'])):
                check(q in queries and r['query'] == q and r['verified']
                      and r['sha256'] == ref[q]['sha256'] and r['rows'] == ref[q]['rows'],
                      f'answer mismatch {e} {q}')
                io = r['io']
                if e in EMBEDDED:
                    check(io is None, 'unexpected s3graph metrics')
                else:
                    planner = 'stock' if q in ('q06', 'q14') else 'hypergraph'
                    check(io['planner_requested'] == 'hypergraph' and io['planner_used'] == planner,
                          'unexpected planner')
                    if planner == 'hypergraph':
                        check(io['translated_ids'] == multi and io['local_ids'] != multi
                              and io['plan_id'] and io['executor_used'] == 'spareval', 'wrong executor')
                    if e == 'hypergraph':
                        check(io['cycle_edges'] == (3 if q in CYCLES else 0), 'wrong cycle membership')
                        if io['cycle_prefetches']:
                            check(m['remote'] and multi and q in CYCLES, 'unexpected prefetch')
                    check(m['remote'] or not io['gets'], 'unexpected network')
                key = e, t, j // len(order), q
                check(key not in data, 'duplicate answer')
                data[key] = r, w['peak_bytes']
    check(len(data) == len(engines) * len(trials) * 2 * len(queries), 'missing answers')
    for (e, t, p, q), (r, _) in data.items():
        if e == 'hypergraph' and q not in CYCLES:
            old = data['prior', t, p, q][0]['io']
            check(old['plan_id'] == r['io']['plan_id'], 'unrelated plan changed')

    def summary(group, phase):
        result, times = {}, {}
        for e in engines:
            batches = [[data[e, i, phase, q][0] for q in group] for i in trials]
            times[e] = [sum(r['query_ms'] for r in batch) for batch in batches]
            peaks = [max(data[e, i, phase, q][1] for q in group) / 2**20 for i in trials]
            d = dict(ms=median(times[e]), peak_mib=max(peaks), median_peak_mib=median(peaks))
            if e not in EMBEDDED:
                for k in ('gets', 'reads', 'bytes', 'decoded', 'dictionary_decoded',
                          'cycle_prefetches', 'calls', 'yielded'):
                    d[k] = median(sum(r['io'].get(k, 0) for r in batch) for batch in batches)
                if len(group) == 1:
                    d['est_rows'] = median(b[0]['io']['est_rows'] for b in batches)
            result[e] = d
        result['change'] = compare(list(zip(times['prior'], times['hypergraph'])))
        return result

    groups = {'all': queries, 'other': [q for q in queries if q not in CYCLES],
              **{q: [q] for q in queries}}
    return dict(verified=len(data), trials=len(trials), open_ms={e: median(v) for e, v in opens.items()},
                **{label: {k: summary(v, phase) for k, v in groups.items()}
                   for phase, label in enumerate(('first', 'repeat'))})


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('folder', type=Path)
    parser.add_argument('oracle', type=Path)
    args = parser.parse_args()
    print(json.dumps(audit(args.folder, args.oracle), indent=2))
