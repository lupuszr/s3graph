"""Audit a full Adaptive/Hypergraph matrix and summarize paired LUBM timings."""
import argparse
import gzip
import json
from pathlib import Path
from statistics import median

from compare_lubm import check, compare, report

ENGINES = ('s3graph', 'hypergraph')
S3_TARGET = ('q01', 'q02', 'q04', 'q08', 'q09', 'q11', 'q12')
SINGLE = ('q06', 'q14')


def audit(path, oracle):
    """Verify the normal reader really chose Adaptive and the challenger used IDs."""
    meta = json.loads(path.with_name('manifest.json').read_bytes())
    check(set(meta['binary_sha256']) == set(ENGINES)
          and len(set(meta['binary_sha256'].values())) == 1, 'expected the same worker')
    check(meta['queries'] == [f'q{i:02}' for i in range(1, 15)], 'expected all queries')
    check(len(meta['series']) == 1, 'expected one series')
    series, = meta['series']
    check(series in ('stream', 'session', 'without9'), 'unexpected comparison')
    trials = meta['trials']
    matrix = report(path, oracle, *ENGINES, trials, True)
    verified = matrix['verified']
    multi = len(meta['objects']) > 1
    names = [q for q in meta['queries'] if series != 'without9' or q != 'q09']
    samples = {}
    peak = {e: 0 for e in ENGINES}
    opens = {e: [] for e in ENGINES}
    reader = gzip.open if path.suffix == '.gz' else open
    with reader(path, 'rt') as f:
        for worker in map(json.loads, f):
            e = worker['engine']
            opens[e].append(worker['open_ms'])
            peak[e] = max(peak[e], worker['peak_bytes'])
            runs = worker['runs']
            for index, row in enumerate(runs):
                q = row['query']
                io = row['io']
                if e == 's3graph':
                    expected = 'stock' if q in SINGLE else 'adaptive'
                    check(io['planner_requested'] == 'legacy' and io['planner_used'] == expected,
                          f'wrong default planner on {q}')
                    if not index and series != 'stream' and not meta['remote']:
                        # Legacy materialized disk workers include the catalog at open.
                        for key, n in io['open_io'].items():
                            io[key] -= n
                elif q not in SINGLE:
                    check(io['translated_ids'] == multi and io['local_ids'] != multi,
                          f'expected compact bindings on {q}')
                second = index >= len(runs) // 2
                samples[e, worker['trial'], second, q] = row, worker['peak_bytes']
    check(len(samples) == verified == len(names) * 4 * trials, 'incomplete matrix')
    rounds = range(1, trials + 1)

    def summary(name, group, second):
        def total(e, i, field):
            rows = [samples[e, i, second, q][0] for q in group]
            if field == 'ms':
                return sum(row['query_ms'] for row in rows)
            if field == 'first_ms':
                # Empty answers have no first row. Exclude them in both arms.
                return sum(row['io']['first_ns'] / 1e6 for row in rows if row['rows'])
            return sum(row['io'][field] for row in rows)

        existing = matrix['series'][series]['repeat' if second else 'first']
        tag = 'isolated_sum' if series == 'stream' and name == 'all' else name
        if tag in existing:
            timing = {key: value for key, value in existing[tag].items() if key not in ENGINES}
        else:
            timing = compare([tuple(total(e, i, 'ms') for e in ENGINES) for i in rounds])
        fields = ['bytes', 'gets', 'calls', 'yielded']
        nonempty = sum(bool(samples[ENGINES[0], 1, second, q][0]['rows']) for q in group)
        if series == 'stream' and nonempty:
            fields.append('first_ms')
        timing['nonempty'] = nonempty
        for key in fields:
            timing[key] = [median(total(e, i, key) for i in rounds) for e in ENGINES]
        if series == 'stream':
            timing['peak_mib'] = [max(samples[e, i, second, q][1]
                                      for i in rounds for q in group) / 2**20 for e in ENGINES]
        return timing

    groups = dict(all=names, excl09=[q for q in names if q != 'q09'])
    if series == 'stream':
        groups['original7'] = S3_TARGET
    groups.update({q: [q] for q in names})
    return dict(verified=verified, trials=trials, series=series,
                peak_mib=[peak[e] / 2**20 for e in ENGINES],
                open_ms=[median(opens[e]) for e in ENGINES],
                first={k: summary(k, g, False) for k, g in groups.items()},
                repeat={k: summary(k, g, True) for k, g in groups.items()})


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('data', type=Path)
    parser.add_argument('oracle', type=Path)
    args = parser.parse_args()
    print(json.dumps(audit(args.data, args.oracle), indent=2))
