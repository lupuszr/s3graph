"""Partition a generated LUBM graph deterministically and keep its original oracle."""
import argparse
import contextlib
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('binary', type=Path)
    parser.add_argument('source', type=Path)
    parser.add_argument('destination', type=Path)
    parser.add_argument('sections', type=int)
    parser.add_argument('--by-predicate', action='store_true',
                        help='Keep each predicate in one dictionary to isolate translation at fixed plan')
    opts = parser.parse_args()
    if opts.sections < 2:
        parser.error('at least two sections are required')
    out = opts.destination
    out.mkdir(parents=True, exist_ok=False)
    for name in ['common.nt', 'queries', 'input.json', 'answers.json']:
        (out / name).symlink_to((opts.source / name).resolve(strict=True))
    with tempfile.TemporaryDirectory(dir=out) as temp:
        paths = [Path(temp) / f'part{i}.nt' for i in range(opts.sections)]
        with (out / 'common.nt').open('rb') as data, contextlib.ExitStack() as stack:
            files = [stack.enter_context(path.open('xb')) for path in paths]
            for i, triple in enumerate(data):
                if b'_:' in triple:
                    raise ValueError('this fixture requires ground input')
                bucket = i
                if opts.by_predicate:
                    predicate = triple.split(None, 2)[1]
                    bucket = int.from_bytes(hashlib.sha256(predicate).digest()[:8], 'little')
                files[bucket % len(paths)].write(triple)
        index = ['--predicate-index', 'local'] if opts.by_predicate else []
        subprocess.run([opts.binary, 'build', *index, out/'snapshot', *paths], check=True)
    sizes = json.loads((out/'snapshot/sizes.json').read_bytes())
    if sizes['triples'] != json.loads((out/'input.json').read_bytes())['triples']:
        raise ValueError('unexpected triple count')
    if len(list((out/'snapshot').glob('*.bin'))) != opts.sections:
        raise ValueError('missing section')


if __name__ == '__main__':
    main()
