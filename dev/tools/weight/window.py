"""Screen on fresh samples, then collect independent paired blocks."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import platform
from statistics import median
import subprocess
import sys

import campaign as c
from blcutil import ROUTES

HERE = Path(__file__).resolve().parent


def select(samples, own):
    """Choose one gf2 configuration and retain overlapping reference ranges."""
    if not 0 < own < len(samples):
        raise ValueError("need gf2 and an independent competitor")
    winner = min(range(own), key=lambda i: median(samples[i]))
    upper = min(map(max, samples[own:]))
    return [winner] + [i for i in range(own, len(samples)) if min(samples[i]) <= upper]


def inventory(root, binary, threads, devices):
    inputs = root / 'inputs'
    cfg = c.baseline_config(threads)
    cfg['batch'] = dict(weights=2, binary_weights=64, dual=8)
    fields = list(c.WORKLOADS)
    for op in ('weights', 'dual'):
        own = [dict(fields=fields, argv=['env', f'RAYON_NUM_THREADS={t}', str(binary), op])
               for t in (threads if op == 'weights' else [1])]
        cfg[op] = own + cfg[op]

    project = inputs / 'oscar18-pinned'
    for t in threads:
        julia = [str(root / 'julia/bin/julia'), f'--project={project}', '--threads', str(t),
                 str(HERE / 'codingtheory.jl')]
        if t == 1:
            cfg['dual'].append(dict(fields=fields, argv=julia + ['dual']))
        for carrier, orders in [('native', fields), ('fq', [2, 3, 5])]:
            # Only permutation trials use Julia threads.
            for trials in (([], ['0'], ['1']) if t == 1 else ([],)):
                cfg['weights'].append(dict(fields=orders, argv=julia + ['weights', *trials, carrier]))

    rank = c.WORKLOADS[2][1]
    for isa in ROUTES:
        path = inputs / 'blcutil' / f'blcutil-{isa}'
        for t in threads:
            splits = [(low, mid) for low in range(3, rank + 1)
                      for mid in range(rank - low + 1) if 2**(rank-low-mid) >= t]
            if t == 1:
                splits.append((0, 0))
            for low, mid in splits:
                argv = [sys.executable, str(HERE / 'blcutil.py'), 'run', str(path),
                        '--lookup', str(low), str(mid), '--threads', str(t)]
                cfg['weights'].append(dict(fields=[2], argv=argv))

    kernel = inputs / 'weightDistribution.cl'
    for device in range(devices):
        for low, mid in [(8, 4), (4, 4), (4, 0), (0, 0)]:
            for bits in range(rank-low-mid+1):
                for local in (0, 32, 64, 128, 256):
                    if local <= 2**bits:
                        argv = [str(inputs / 'blcutil-opencl'), str(kernel),
                                *map(str, (device, low, mid, 2**bits, local))]
                        cfg['weights'].append(dict(fields=[2], argv=argv))

    files = {binary, project / 'Manifest.toml', kernel, HERE / 'codingtheory.jl',
             *(HERE / f'{name}.py' for name in ('window', 'campaign', 'references', 'blcutil', 'fixtures'))}
    for path in [inputs / n for n in ('ntl', 'flint', 'leon', 'blcutil-opencl')]:
        files.add(path)
        for line in subprocess.check_output(['ldd', path], text=True).splitlines():
            if '=> /' in line:
                files.add(Path(line.split()[2]))
    files.update((inputs / 'blcutil').glob('blcutil-*'))
    files.update((root.parent / 'e44ed89d/pylinearcode/src/pylinearcode').glob('*.py'))
    cfg['files'] = sorted(map(str, files))
    return cfg


def screen_command(argv):
    for i, arg in enumerate(argv):
        if Path(arg).name == 'codingtheory.jl':
            return argv[:i+1] + ['screen'], argv[i+1:]
    return argv, None


def screen(cfg, fixtures, log, indication, stack):
    current = None
    selected = dict(cfg, weights=[], dual=[])
    for op in ('weights', 'dual'):
        samples = [[] for _ in fixtures]
        for arm in cfg[op]:
            cases = [i for i, f in enumerate(fixtures) if c.applies(arm, f)]
            if not cases:
                continue
            line = log.readline()
            if line:
                row = json.loads(line)
                if row['argv'] != arm['argv'] or row['op'] != op:
                    raise ValueError('screening order changed')
                info, times = row['identity'], row['times']
                if c.digest(info['executable']) != info['sha256']:
                    raise ValueError('runner changed')
            else:
                print(op, *arm['argv'], flush=True)
                command, options = screen_command(arm['argv'])
                if command != current:
                    stack.close()
                    runner, info = c.start(stack, command)
                    current = command
                if options:
                    print(json.dumps(options), file=runner.stdin, flush=True)
                times = []
                for i in cases:
                    f = fixtures[i]
                    c.measure(runner, f, 1, op)
                    times.append([c.measure(runner, f, 1, op)
                                  for _ in range(2 if indication else 7)])
                row = dict(op=op, argv=arm['argv'], identity=info, times=times)
                print(json.dumps(row), file=log, flush=True)
            for i, series in zip(cases, times, strict=True):
                samples[i].append((arm, info['name'], series))
        winners = {}
        for f, entries in zip(fixtures, samples, strict=True):
            own = sum(name == 'gf2' for _, name, _ in entries)
            for idx in select([s for _, _, s in entries], own):
                arm = entries[idx][0]
                winner = winners.setdefault(tuple(arm['argv']), dict(arm, cells=[]))
                winner['cells'].append([f['q'], f['n'], f['seed']])
        selected[op] = sorted(winners.values(), key=lambda a: a['argv'][0] != 'env')
    return selected


def share_binary(arms, cells):
    """Challenge every binary input with the union of binary finalists."""
    for arm in arms:
        if arm['argv'][0] != 'env' and any(q == 2 for q, _, _ in arm['cells']):
            arm['cells'] = [cell for cell in arm['cells'] if cell[0] != 2] + cells


def finalists(previous, header, binary):
    """Repeat the independent comparison with the same screened references."""
    with previous.open() as log:
        source = json.loads(log.readline())
    for key in ('host', 'affinity', 'fixtures', 'indication'):
        if source[key] != header[key]:
            raise ValueError(f'changed {key} requires screening')
    selected = dict(header['config'])
    for op in ('weights', 'dual'):
        arms = source['config'][op]
        for arm in arms:
            argv = arm['argv']
            info = source['identities'][json.dumps(argv)]
            if info['name'] == 'gf2':
                argv[2] = str(binary)
            elif c.digest(info['executable']) != info['sha256']:
                raise ValueError('changed reference requires screening')
            if dict(argv=argv, fields=arm['fields']) not in selected[op]:
                raise ValueError('unsupported finalist')
        selected[op] = arms
    selected['files'] = [*selected['files'], str(previous.resolve())]
    return selected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--devices', type=int, required=True)
    parser.add_argument('--finalists', type=Path, help='paired log from a completed screen')
    parser.add_argument('--indication', action='store_true')
    args = parser.parse_args()
    if not args.indication and os.getenv('GF2_BENCH_WINDOW') != '1':
        parser.error('run through the benchmark window')
    if args.devices < 1:
        parser.error('include the OpenCL devices')
    root = Path(os.environ['GF2_EXT_ROOT']).resolve() / '3378e9fc'
    inputs = root / 'inputs'
    os.environ.update(PYTHONPATH=str(root.parent / 'e44ed89d/pylinearcode/src'),
                      HOME=str(inputs), JULIA_DEPOT_PATH=str(root / 'julia/depot'),
                      OPENBLAS_NUM_THREADS='1', OMP_NUM_THREADS='1',
                      **{'WEIGHT_' + name.upper(): str(inputs / name)
                         for name in ('flint', 'ntl', 'leon')})
    affinity = sorted(os.sched_getaffinity(0))
    cfg = inventory(root, args.binary.resolve(), range(1, len(affinity)+1), args.devices)
    corpus = inputs / 'weight.jsonl'
    fixtures = [json.loads(line) for line in corpus.read_text().splitlines()]
    out = args.output.resolve()
    repo = subprocess.check_output(['git', '-C', HERE, 'rev-parse', '--show-toplevel'], text=True)
    if out.is_relative_to(repo.strip()):
        parser.error('write evidence outside the checkout')
    out.mkdir(parents=True, exist_ok=True)
    if args.indication:
        cfg['blocks'] = 2
        for op in ('weights', 'dual'):
            cfg[op] = [a for a in cfg[op] if a['argv'][0] == 'env'
                       or 'leon-binary' in a['argv'] or 'gap' in a['argv']
                       or 'flint' in a['argv'] or 'ntl' in a['argv']]
    header = dict(config=cfg, host=list(platform.uname()), affinity=affinity,
                  fixtures=c.digest(corpus), indication=args.indication,
                  files={p: c.digest(p) for p in cfg['files']})
    if args.finalists:
        selected = finalists(args.finalists, header, args.binary.resolve())
    else:
        with (out / 'screen.jsonl').open('a+') as log, ExitStack() as stack:
            log.seek(0)
            first = log.readline()
            if first and json.loads(first) != header:
                raise ValueError('screening inputs changed')
            if not first:
                print(json.dumps(header), file=log, flush=True)
            selected = screen(cfg, fixtures, log, args.indication, stack)
    share_binary(selected['weights'], [[2, f['n'], f['seed']] for f in fixtures if f['q'] == 2])
    args.config = out / 'selected.json'
    args.config.write_text(json.dumps(selected, indent=2))
    args.fixtures = corpus
    args.log = out / 'paired.jsonl'
    args.baseline = False
    args.limit = len(fixtures) * 2 * cfg['blocks']
    with ExitStack() as stack:
        c.run(args, stack)


if __name__ == '__main__':
    main()
