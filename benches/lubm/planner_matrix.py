"""Paired local planner controls. Run from a generated LUBM directory."""
import argparse
import hashlib
import json
import os
import platform
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import psutil
from reference import digest


def checksum(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for part in iter(lambda: f.read(1 << 20), b''):
            h.update(part)
    return h.hexdigest()


def worker(command, engine, trial, series, order, answers, out):
    args = command + ['queries/' + name + '.rq' for name in order]
    rec = dict(engine=engine, series=series, trial=trial, order=order, runs=[])
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        start = time.monotonic()
        p = subprocess.Popen(args, stdout=stdout, stderr=stderr, stdin=subprocess.DEVNULL)
        proc = psutil.Process(p.pid)
        peak = 0
        while True:
            pid, status, usage = os.wait4(p.pid, os.WNOHANG)
            if pid:
                p.returncode = os.waitstatus_to_exitcode(status)
                break
            try:
                peak = max(peak, proc.memory_info().rss)
            except psutil.NoSuchProcess:
                continue
            if 'error' not in rec and (peak > 256 << 20 or time.monotonic() - start > 120):
                rec['error'] = 'memory' if peak > 256 << 20 else 'timeout'
                p.kill()
            time.sleep(.002)
        rec['peak_bytes'] = max(peak, usage.ru_maxrss * (1 if sys.platform == 'darwin' else 1024))
        rec['status'] = p.returncode
        if rec['peak_bytes'] > 256 << 20:
            rec['error'] = 'memory'
        if p.returncode:
            rec.setdefault('error', 'worker')
        stderr.seek(0)
        stdout.seek(0)
        if 'error' not in rec:
            try:
                rec['open_ms'] = int(stdout.readline()) / 1e6
                for name in order:
                    ns, cols, rows, io = json.loads(stdout.readline())
                    sha = digest(cols, rows)
                    ref = answers[name]
                    valid = cols == ref['columns'] and len(rows) == ref['rows'] and sha == ref['sha256']
                    if not valid:
                        rec['error'] = 'answer'
                    if engine in ('linear', 'bushy', 'reverse') and io['calls'] != 6:
                        rec['error'] = 'unexpected scan count'
                    rec['runs'].append(dict(query=name, query_ms=ns/1e6, rows=len(rows),
                                            sha256=sha, verified=valid, io=io))
                if stdout.readline():
                    rec['error'] = 'trailing rows'
            except (ValueError, KeyError, TypeError) as exc:
                rec['error'] = str(exc)
        if 'error' in rec:
            (out / f'{engine}-{series}-{trial}-{order[0]}.err').write_bytes(stderr.read())
    return rec


def rotate(items, offset):
    i = offset % len(items)
    return items[i:] + items[:i]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('binary', type=Path)
    ap.add_argument('out', type=Path)
    ap.add_argument('--trials', type=int, default=5)
    ap.add_argument('--engines', nargs='+', default=['s3graph', 'hypergraph'])
    ap.add_argument('--hash', type=Path)
    ap.add_argument('--initial', type=Path)
    ap.add_argument('--oxigraph', type=Path, help='Local oxi-lubm executable')
    ap.add_argument('--blazegraph', type=Path, help='Local Blazegraph JAR, with BlazeLubm.class in the fixture')
    ap.add_argument('--variant', action='append', default=[], metavar='LABEL=BINARY',
                    help='Add a separate --planner hypergraph build to the rotation')
    ap.add_argument('--series', nargs='+', default=['pair', 'session'],
                    choices=['pair', 'session', 'without9','stream'])
    ap.add_argument('--queries', nargs='+')
    ap.add_argument('--remote', action='store_true')
    opt = ap.parse_args()
    answers = json.loads(Path('answers.json').read_bytes())
    info = json.loads(Path('input.json').read_bytes())
    pin = json.loads(Path('snapshot/pin.json').read_bytes())
    assert len(answers) == 14 and checksum('common.nt') == info['sha256']
    assert checksum('snapshot/catalog.z') == pin['sha256']
    assert sorted(answers) == sorted(info['queries'])
    for q in answers:
        assert checksum(f'queries/{q}.rq') == info['queries'][q]
    ids = opt.queries or sorted(answers)
    binary = str(opt.binary.resolve())
    # Preserve the Adaptive control in archived comparisons. The default
    # arm exercises the same unqualified choice as a new Reader.
    cmds = {'s3graph': [binary, '--planner', 'legacy'], 'default': [binary],
            'lateral': [binary, '--static']}
    for name in ('pos-estimate', 'fixed', 'greedy', 'left-dp', 'hg-base', 'hg-stats', 'hg-switch', 'hypergraph', 'adaptive-reordered', 'stock'):
        cmds[name] = [binary, '--planner', name]
    if opt.hash:
        cmds['hash'] = [str(opt.hash.resolve()), '--planner', 'legacy']
    if opt.initial:
        cmds['initial'] = [str(opt.initial.resolve())]
    embedded = {'oxigraph', 'blazegraph'}.intersection(opt.engines)
    if embedded and opt.remote:
        ap.error('Embedded engines require a separate local run')
    if 'oxigraph' in embedded:
        if not opt.oxigraph or not Path('rocks').is_dir():
            ap.error('Provide --oxigraph and build the local RocksDB store')
        assert int(Path('oxi-count.txt').read_text()) == info['triples']
        cmds['oxigraph'] = [str(opt.oxigraph.resolve())]
    if 'blazegraph' in embedded:
        if not opt.blazegraph or not Path('blaze.jnl').is_file():
            ap.error('Provide --blazegraph and build the local journal')
        assert int(Path('blaze-count.txt').read_text()) == info['triples']
        cmds['blazegraph'] = [
            'java', '-Xms12m', '-Xmx96m', '-Xss512k', '-XX:+UseSerialGC',
            '-XX:ActiveProcessorCount=2', '-XX:MaxDirectMemorySize=40m',
            '-Dlog4j.configuration=' + Path(__file__).with_name('log4j.properties').resolve().as_uri(),
            '-cp', os.pathsep.join(('.', str(opt.blazegraph.resolve()))), 'BlazeLubm',
        ]
    for variant in opt.variant:
        name, path = variant.split('=', 1)
        if not name.isidentifier() or name in cmds:
            ap.error('Expected a unique variant label')
        cmds[name] = [str(Path(path).resolve()), '--planner', 'hypergraph']
    for name in ('linear', 'bushy', 'reverse'):
        if name in opt.engines:
            assert ids == ['q09']
            cmds[name] = [binary, '--manual-q9', name]
    if opt.remote:
        assert os.environ['AWS_ENDPOINT_URL_S3'].startswith('https://127.0.0.1:')
        assert os.environ['HG_PREFIX'].startswith('bench/') and os.environ['RFC226_BUCKET']
    opt.out.mkdir(parents=True, exist_ok=False)
    meta = dict(platform=platform.platform(), rustc=subprocess.check_output(['rustc','-V'],text=True).strip(),
                inputs=info, pin=pin, objects={p.name: checksum(p) for p in Path('snapshot').glob('*.bin')},
                oracle=checksum('answers.json'), trials=opt.trials, series=opt.series, queries=ids,
                binary_sha256={e:checksum(opt.blazegraph if e == 'blazegraph' else cmds[e][0])
                               for e in opt.engines},remote=opt.remote)
    if 'blazegraph' in embedded:
        meta['blaze_class_sha256'] = checksum('BlazeLubm.class')
        meta['java'] = subprocess.check_output(['java', '-version'], stderr=subprocess.STDOUT,
                                               text=True).splitlines()[0]
    (opt.out/'manifest.json').write_text(json.dumps(meta,indent=2)+'\n')
    with (opt.out/'runs.jsonl').open('x') as log:
        for trial in range(1, opt.trials+1):
            order = rotate(ids, 3*(trial-1))
            for series in opt.series:
                groups = [[q] for q in order] if series in ('pair','stream') else [order]
                for i, group in enumerate(groups):
                    if series == 'without9':
                        group=[q for q in group if q!='q09']
                    for e in rotate(opt.engines,trial-1+i):
                        extra = (['--s3'] if opt.remote else []) + (['--stream'] if series=='stream' else [])
                        if e in embedded:
                            extra = []
                        rec=worker(cmds[e]+extra,e,trial,series,group+group,answers,opt.out)
                        print(json.dumps(rec,separators=(',',':')),file=log,flush=True)
                        if 'error' in rec:
                            raise SystemExit(f"{e} {group} round {trial} failed: {rec['error']}")
            print('completed',trial,flush=True)


if __name__ == '__main__':
    main()
