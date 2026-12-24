"""Verify a five-way LUBM matrix and summarize paired trials including runtime choices."""
import argparse
import gzip
import hashlib
import json
import math
from pathlib import Path
from statistics import median

from compare_lubm import check, compare
from default_report import SINGLE, S3_TARGET

ENGINES = ('s3graph', 'hg-base', 'hg-stats', 'hg-switch', 'hypergraph')
COUNTERS = ('gets', 'bytes', 'calls', 'yielded', 'value_hits', 'join_checks',
            'hash_to_probe', 'probe_to_hash', 'decoded', 'dictionary_decoded')


def audit(path, oracle, previous=None):
    meta = json.loads(path.with_name('manifest.json').read_bytes())
    if previous:
        old = json.loads(previous.read_bytes())
        for key in ('inputs', 'objects', 'queries', 'series', 'oracle', 'remote'):
            check(meta[key] == old[key], f'{key} changed since previous comparison')
    check(hashlib.sha256(oracle.read_bytes()).hexdigest() == meta['oracle'], 'wrong oracle')
    ref = json.loads(oracle.read_bytes())
    check(set(meta['binary_sha256']) == set(ENGINES)
          and len(set(meta['binary_sha256'].values())) == 1, 'expected the same worker')
    check(meta['queries'] == [f'q{i:02}' for i in range(1, 15)], 'expected all queries')
    series, = meta['series']
    check(series in ('stream', 'session', 'without9'), 'unexpected series')
    queries = [q for q in meta['queries'] if series != 'without9' or q != 'q09']
    trials = meta['trials']
    multi = len(meta['objects']) > 1
    samples = {}
    opens = {e: [] for e in ENGINES}
    read = gzip.open if path.suffix == '.gz' else open
    with read(path, 'rt') as f:
        for worker in map(json.loads, f):
            e, trial = worker['engine'], worker['trial']
            check(e in ENGINES and 1 <= trial <= trials and worker['series'] == series,
                  'unexpected worker')
            check(worker['status'] == 0 and 'error' not in worker and
                  0 < worker['peak_bytes'] <= 256 << 20, 'failed worker')
            opens[e].append(worker['open_ms'])
            offset = 3 * (trial - 1) % 14
            order = meta['queries'][offset:] + meta['queries'][:offset]
            if series == 'stream':
                order = [worker['order'][0]]
            elif series == 'without9':
                order.remove('q09')
            check(worker['order'] == order * 2 == [r['query'] for r in worker['runs']],
                  'unexpected query order')
            for j, row in enumerate(worker['runs']):
                q, io = row['query'], row['io']
                check(q in queries and row['verified'] and row['rows'] == ref[q]['rows']
                      and row['sha256'] == ref[q]['sha256'] and math.isfinite(row['query_ms'])
                      and row['query_ms'] > 0, f'bad result for {e} {q}')
                if series == 'stream':
                    check((io['first_ns'] is None) == (row['rows'] == 0), 'bad TTFR')
                if not meta['remote']:
                    check(io['gets'] == 0, 'unexpected remote access')
                expected = 'adaptive' if e == 's3graph' else e
                check(io['planner_requested'] == ('legacy' if e == 's3graph' else e),
                      'wrong planner requested')
                check(io['planner_used'] == ('stock' if q in SINGLE else expected),
                      f'unexpected planner for {e} {q}')
                if e != 's3graph' and q not in SINGLE:
                    check(io['executor_used'] == 'spareval' and io['plan_id']
                          and 'fallback_reason' not in io and io['translated_ids'] == multi
                          and io['local_ids'] != multi, 'unexpected join executor')
                    check((io['join_checks'] > 0) == (e in ('hg-switch', 'hypergraph')),
                          f'feedback missing or active in control for {e} {q}')
                check(io['hash_to_probe'] + io['probe_to_hash'] <= io['join_checks'],
                      'too many switches')
                if e not in ('hg-stats', 'hypergraph'):
                    check(io['value_hits'] == 0, 'unexpected statistics')
                if not j and e == 's3graph' and series != 'stream' and not meta['remote']:
                    for field, n in io['open_io'].items():
                        io[field] -= n
                key = e, trial, j // len(order), q
                check(key not in samples, 'duplicate result')
                samples[key] = row, worker['peak_bytes']
    check(len(samples) == len(ENGINES)*trials*2*len(queries), 'incomplete matrix')
    rounds = range(1, trials+1)

    def summarize(group, phase):
        result, times = {}, {}
        for e in ENGINES:
            batches = [[samples[e, i, phase, q][0] for q in group] for i in rounds]
            times[e] = [sum(r['query_ms'] for r in batch) for batch in batches]
            metrics = {k: median(sum(r['io'][k] for r in batch) for batch in batches)
                       for k in COUNTERS}
            metrics['ms'] = median(times[e])
            metrics['peak_mib'] = max(samples[e, i, phase, q][1] for i in rounds
                                      for q in group) / 2**20
            if series == 'stream':
                metrics['first_ms'] = median(sum((r['io']['first_ns'] or 0) / 1e6
                                                 for r in batch) for batch in batches)
            if len(group) == 1:
                metrics['est_rows'] = median(batch[0]['io']['est_rows'] for batch in batches)
                metrics['rows'] = batches[0][0]['rows']
            result[e] = metrics
        for e in ENGINES[2:]:
            for control in ENGINES[:2]:
                pairs = list(zip(times[control], times[e]))
                # Only bootstrap the aggregate comparisons.
                if len(group) == 1:
                    result[e][f'vs_{control}'] = dict(speedup=median(a/b for a, b in pairs))
                else:
                    result[e][f'vs_{control}'] = compare(pairs)
        return result

    groups = {'all': queries, 'excl09': [q for q in queries if q != 'q09']}
    if series == 'stream':
        groups['original7'] = S3_TARGET
    groups.update({q: [q] for q in queries})
    return dict(verified=len(samples), trials=trials, catalog_bytes=meta['pin']['bytes'],
                open_ms={e: median(t) for e, t in opens.items()},
                first={k: summarize(g, 0) for k, g in groups.items()},
                repeat={k: summarize(g, 1) for k, g in groups.items()})


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('data', type=Path)
    parser.add_argument('oracle', type=Path)
    parser.add_argument('--previous', type=Path, help='Earlier manifest, to verify equal inputs')
    args = parser.parse_args()
    print(json.dumps(audit(args.data, args.oracle, args.previous), indent=2))
