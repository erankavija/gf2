"""Run paired weight experiments from a frozen JSON configuration.

Generate a starting configuration with --inventory 1 2 4 (native thread
counts). Add standalone Julia and blcutil arms and pin external files.
Each of weights and dual maps to a list of arms. Each arm has argv (a
resident runner command) and fields (supported orders). The first applicable
arm in each cell is gf2. A reference-only run omits gf2 and uses --baseline.
Set batch per operation and blocks globally. Pin additional runner inputs
through files (paths to measurement inputs). Review the inventory for
completeness before deciding. Each command must deliver a fresh histogram
per repetition. Place the append-only log outside the checkout. Use --limit
to bound each invocation and repeat with identical inputs to finish.
Use --indication only for short pinned checks. For a result, run under
the repository benchmark-window lock with at least 100 blocks. The lower
bound uses 10000 paired bootstrap draws with seed 17 and a lower empirical
fifth percentile of the minimum speed ratio across all cells.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import platform
import random
import subprocess
import sys
import time

import numpy as np

from fixtures import WORKLOADS, SEEDS, matrix
from references import RUNNERS, digest


def baseline_config(threads):
    """Project the reference registry, with a sweep for native thread pools."""
    runner = Path(__file__).with_name('references.py').resolve()
    cfg = dict(blocks=100, batch=dict(weights=1, dual=1), weights=[], dual=[], files=[])
    for name, spec in RUNNERS.items():
        for count in threads if name.startswith('flint') or name == 'ntl' else [1]:
            cfg[spec['operation']].append(dict(
                fields=spec['q'], argv=[sys.executable, str(runner), name, '--threads', str(count)]))
    return cfg


def checked_time(result, expected):
    bins = result['bins']
    ns = result['ns']
    if (bins != expected or any(type(x) is not int for x in bins)
            or type(ns) is not int or ns <= 0):
        raise ValueError(f'invalid measurement {result}')
    return ns


def resume(records, widths, blocks):
    rows = {cell: [] for cell in widths}
    for record in records:
        cell, times = record['cell'], record['times']
        if (cell not in rows or len(times) != widths[cell]
                or not all(type(t) is int and t > 0 for t in times)
                or record['block'] != len(rows[cell]) or len(rows[cell]) >= blocks):
            raise ValueError(f'inconsistent block {record}')
        rows[cell].append(times)
    return rows


def lower_bound(data, draws=10000):
    """Resample whole paired blocks independently within each cell."""
    rng = np.random.default_rng(17)
    minima = np.full(draws, np.inf)
    for cell in data:
        samples = np.asarray(cell)
        for start in range(0, draws, 256):
            dest = minima[start:start + 256]
            idx = rng.integers(len(cell), size=(len(dest), len(cell)))
            med = np.median(samples[idx], axis=1)
            np.minimum(dest, med[:, 1:].min(axis=1) / med[:, 0], out=dest)
    return float(np.quantile(minima, 0.05, method='lower'))


def measure(runner, fixture, batch, operation):
    print(json.dumps(dict(fixture=fixture, batch=batch)), file=runner.stdin, flush=True)
    return checked_time(json.loads(runner.stdout.readline()), fixture[operation])


def paired_time(runner, fixture, batch, operation):
    if operation == 'weights' and fixture['q'] == 2:
        # The previous resident OpenMP team can still be spinning. Allow
        # it to park, then wake this team on an independent checked batch.
        time.sleep(0.010)
        measure(runner, fixture, 8, operation)
    return measure(runner, fixture, batch, operation)


def applies(arm, fixture):
    cell = [fixture[k] for k in ('q', 'n', 'seed')]
    return cell[0] in arm['fields'] and ('cells' not in arm or cell in arm['cells'])


def start(stack, argv):
    process = stack.enter_context(subprocess.Popen(
        argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
    info = json.loads(process.stdout.readline())
    if not all(info.get(k) for k in ('name', 'version', 'threads', 'executable', 'sha256')):
        raise ValueError(f'missing runner identity for {argv}')
    return process, info


def run(args, stack):
    cfg = json.loads(args.config.read_text())
    fixtures = [json.loads(line) for line in args.fixtures.read_text().splitlines()]
    required = {(q, n, s) for q, (ns, _) in WORKLOADS.items() for n in ns for s in SEEDS}
    keys = [(f['q'], f['n'], f['seed']) for f in fixtures]
    if (not keys or len(set(keys)) != len(keys) or not set(keys) <= required
            or (not args.indication and set(keys) != required)):
        raise ValueError('unexpected workload matrix')
    for f in fixtures:
        q, n, seed = f['q'], f['n'], f['seed']
        rank = WORKLOADS[q][1]
        if f['rows'] != matrix(q, n, rank, seed):
            raise ValueError('unexpected matrix')
        for op, size in [('weights', q**rank), ('dual', q**(n-rank))]:
            if len(f[op]) != n+1 or f[op][0] != 1 or sum(f[op]) != size:
                raise ValueError('invalid fixture distribution')
    blocks = cfg['blocks']
    if blocks < (1 if args.indication else 100):
        raise ValueError('too few blocks')
    runners, identities, cells = {}, {}, {}
    for operation in ('weights', 'dual'):
        if cfg['batch'][operation] < 1:
            raise ValueError('empty batch')
        for fixture in fixtures:
            group = []
            for arm in cfg[operation]:
                if not applies(arm, fixture):
                    continue
                key = json.dumps(arm['argv'])
                if key not in runners:
                    runners[key], identities[key] = start(stack, arm['argv'])
                if not args.baseline and (identities[key]['name'] == 'gf2') != (not group):
                    raise ValueError('expected gf2 followed by independent references')
                group.append(key)
            if (len(set(group)) != len(group) or len(group) < (1 if args.baseline else 2)):
                raise ValueError(f'missing or duplicate arms for {operation} q={fixture["q"]}')
            cells[len(cells)] = (operation, fixture, group)

    header = dict(config=cfg, identities=identities, fixtures=digest(args.fixtures),
                  host=list(platform.uname()), affinity=sorted(os.sched_getaffinity(0)),
                  indication=args.indication, baseline=args.baseline,
                  files={str(p): digest(p) for p in cfg['files']})
    root = Path(subprocess.check_output(
        ['git', '-C', Path(__file__).parent, 'rev-parse', '--show-toplevel'], text=True).strip())
    if args.log.resolve().is_relative_to(root):
        raise ValueError('write evidence outside the checkout')
    with args.log.open('a+') as log:
        log.seek(0)
        first = log.readline()
        if first and json.loads(first) != header:
            raise ValueError('measurement inputs changed')
        if not first:
            print(json.dumps(header), file=log, flush=True)
        data = resume(map(json.loads, log), {i: len(c[2]) for i, c in cells.items()}, blocks)
        remaining = args.limit
        for cell, (op, fixture, group) in cells.items():
            if len(data[cell]) == blocks:
                continue
            batch = cfg['batch'][op]
            if op == 'weights' and fixture['q'] == 2:
                batch = cfg['batch'].get('binary_weights', batch)
            for key in group:
                measure(runners[key], fixture, 1, op)
            for block in range(len(data[cell]), blocks):
                order = list(range(len(group)))
                random.Random(f'17-{cell}-{block}').shuffle(order)
                times = [None] * len(group)
                for i in order:
                    times[i] = paired_time(runners[group[i]], fixture, batch, op)
                print(json.dumps(dict(cell=cell, block=block, times=times)), file=log, flush=True)
                data[cell].append(times)
                remaining -= 1
                if remaining == 0 and any(len(d) < blocks for d in data.values()):
                    print('Block limit reached. Resume with the same inputs.')
                    return
    if not args.baseline and not args.indication:
        bound = lower_bound(data.values())
        print(json.dumps(dict(lower_bound=bound, draws=10000, seed=17)))
        if bound <= 1:
            raise SystemExit('Strict win not established')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    if sys.argv[1:2] == ['--inventory']:
        parser.add_argument('--inventory', nargs='+', type=int)
        print(json.dumps(baseline_config(parser.parse_args().inventory), indent=2))
        sys.exit()
    for name in ('config', 'fixtures', 'log'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--limit', type=int, required=True, help='maximum new paired blocks')
    parser.add_argument('--baseline', action='store_true')
    parser.add_argument('--indication', action='store_true')
    args = parser.parse_args()
    if args.limit < 1:
        parser.error('positive limit required')
    if not args.indication and os.getenv('GF2_BENCH_WINDOW') != '1':
        parser.error('run through the benchmark window')
    with contextlib.ExitStack() as stack:
        run(args, stack)
