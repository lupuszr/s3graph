"""Audit planner_matrix results and compare matched trials, never pooled queries."""
import argparse
from collections import Counter
import gzip
import hashlib
import json
import math
from pathlib import Path
from random import Random
from statistics import median


def check(condition, msg):
    if not condition:
        raise ValueError(msg)


def compare(samples):
    a, h = zip(*samples)
    ratios = [x / y for x, y in samples]
    result = dict(baseline_ms=median(a), candidate_ms=median(h),
                  delta_ms=median(y - x for x, y in samples), speedup=median(ratios),
                  wins=sum(x > y for x, y in samples))
    if len(samples) >= 20:
        rng = Random(7301)
        boot = sorted(median(rng.choices(ratios, k=len(samples))) for _ in range(10000))
        result['ci95'] = [boot[249], boot[9749]]
    return result


def report(path, oracle, baseline, candidate, trials, strict):
    meta = json.loads(path.with_name('manifest.json').read_bytes())
    check(hashlib.sha256(oracle.read_bytes()).hexdigest() == meta['oracle'], 'wrong oracle')
    ref = json.loads(oracle.read_bytes())
    check(baseline != candidate, 'identical modes')
    modes = [baseline, candidate]
    check(trials == meta['trials'], 'wrong number of trials')
    names = meta['queries']
    check(len(names) == len(set(names)) and set(names) <= ref.keys(), 'unknown queries')
    check(not strict or candidate == 'hypergraph', 'strict mode requires H')
    records = {}
    with (gzip.open if path.suffix == '.gz' else open)(path, 'rt') as f:
        for d in map(json.loads, f):
            e, series, i = d['engine'], d['series'], d['trial']
            if e not in modes:
                continue
            check(1 <= i <= trials and series in meta['series'], 'unexpected worker')
            seq = d['order']
            check(not d['status'] and 'error' not in d and d['peak_bytes'] <= 256 << 20,
                  f'failed worker {e} {series} {i}')
            offset = 3 * (i-1) % len(names)
            order = names[offset:] + names[:offset]
            if series == 'without9':
                order.remove('q09')
            single = series in ('pair', 'stream')
            if single:
                check(seq[0] in names, 'unexpected pair')
                order = seq[:1]
            check(seq == order * 2 == [r['query'] for r in d['runs']], 'wrong order')
            for j, r in enumerate(d['runs']):
                q, io = r['query'], r['io']
                check(r['verified'] and r['sha256'] == ref[q]['sha256']
                      and r['rows'] == ref[q]['rows'] and math.isfinite(r['query_ms'])
                      and r['query_ms'] > 0, f'bad answer {e}/{q}')
                check(meta['remote'] or io['gets'] == 0, 'unexpected remote I/O')
                if strict and e == candidate:
                    if q in ('q06', 'q14'):
                        check(io.get('fallback_reason') == 'single' and io['planner_used'] == 'stock',
                              'unexpected singleton plan')
                    else:
                        check(io.get('planner_used') == 'hypergraph' and io.get('plan_id')
                              and io['executor_used'] == 'spareval' and 'fallback_reason' not in io,
                              f'unexpected fallback {e}/{q}')
                if series == 'stream':
                    check((io['first_ns'] is None) == (r['rows'] == 0), 'invalid TTFR')
                # Legacy materialized disk mode includes open in the first counters.
                if not j and not meta['remote'] and series != 'stream' and e in ('s3graph','lateral','hash'):
                    for field, count in io.get('open_io', {}).items():
                        io[field] -= count
                        check(io[field] >= 0, 'invalid open accounting')
                key = (e, series, i, j // len(order), q)
                check(key not in records, 'duplicate sample')
                records[key] = (r, d)
    result = dict(baseline=baseline, candidate=candidate, trials=trials,
                  verified=len(records), series={})
    rounds = range(1, trials + 1)
    for series in meta['series']:
        group = [q for q in names if not (series == 'without9' and q == 'q09')]
        out = result['series'][series] = {}
        for p in (0, 1):
            def get(e, i, q):
                return records[e, series, i, p, q]

            part = out[['first', 'repeat'][p]] = {}
            if series == 'stream':
                totals = part['isolated_sum'] = compare([
                    tuple(sum(get(e, i, q)[0]['query_ms'] for q in group) for e in modes)
                    for i in rounds])
                for e in modes:
                    totals[e] = {
                        key: median(sum(get(e, i, q)[0]['io'][key] for q in group) for i in rounds)
                        for key in ('gets', 'bytes', 'calls')
                    }
                    totals[e]['peak_mib'] = max(get(e, i, q)[1]['peak_bytes']
                                                for i in rounds for q in group) / 2**20
            if series in ('session', 'without9'):
                for tag, skip in [('all', ()), ('excl09', ('q09',)), ('joins', ('q06', 'q14'))]:
                    part[tag] = compare([tuple(sum(get(e, i, q)[0]['query_ms'] for q in group if q not in skip)
                                               for e in modes) for i in rounds])
            for q in group:
                info = part[q] = compare([tuple(get(e, i, q)[0]['query_ms'] for e in modes) for i in rounds])
                for e in modes:
                    rows, workers = zip(*(get(e, i, q) for i in rounds))
                    ios = [r['io'] for r in rows]
                    peaks = [d['peak_bytes'] / 2**20 for d in workers]
                    stats = info[e] = dict(peak_mib=max(peaks), median_peak_mib=median(peaks),
                                           open_ms=median(d['open_ms'] for d in workers))
                    for field in ['calls', 'gets', 'reads', 'bytes', 'decoded', 'plan_ns', 'search_ns',
                                  'dictionary_decoded', 'dedup_checks', 'translation_terms',
                                  'translation_hashes', 'translation_checks', 'translation_hits',
                                  'translation_spills']:
                        if field in ios[0]:
                            stats[field] = median(io[field] for io in ios)
                    if series == 'stream' and ref[q]['rows']:
                        stats['first_ms'] = median(io['first_ns'] for io in ios) / 1e6
                    stats['plans'] = dict(Counter(io.get('plan_id') or io.get('planner_used', e) for io in ios))
    return result


if __name__ == '__main__':
    ap = argparse.ArgumentParser()
    ap.add_argument('data', type=Path)
    ap.add_argument('oracle', type=Path)
    ap.add_argument('--baseline', default='s3graph')
    ap.add_argument('--candidate', default='hypergraph')
    ap.add_argument('--trials', type=int, default=20)
    ap.add_argument('--require-custom', action='store_true')
    a = ap.parse_args()
    print(json.dumps(report(a.data, a.oracle, a.baseline, a.candidate,
                            a.trials, a.require_custom), indent=2))
