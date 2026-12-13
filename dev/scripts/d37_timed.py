"""D-37 timed pass.

Queue python3 d37_timed.py ARMS SAMPLE OUT --counts COUNT_OUT directly.
The schedule includes the fixed sample and every count rise, fault-unstable
unit or layout-sensitive unit.
Each sample takes the benchmark lock and held clock via the CCX1 wrapper.
The command exits successfully for any completed measurement, including
a block, so the window cannot give a final unit another draw. run.jsonl
retains every five-round reading. timed.json reports the final decisions.
--locations takes a JSON object mapping the unit key to the code location
of a count rise. Supply it on resume to complete D-59 without retiming.

Elimination samples use the task-clock slope between 1 and CALLS.

Both arms run with argument vectors of equal byte length, through
fixed-length views under /tmp, in one environment and working directory;
each reading records all three. For a layout-sensitive unit with split timed
readings, the larger relative count delta of its two lengths selects D-43
placement or D-59 (provisional steward rule of 2026-12-13).

--dry runs the same schedule outside the window, pinned by taskset to the
lane, without the lock, the held clock or the quiet-host wait. It writes
timed-dry.json in place of timed.json; nothing it measures is a result.

Self-test: python3 dev/scripts/d37_test.py, from the repository root.
"""

from fractions import Fraction
import itertools
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

import d37
import repository_files

ROUNDS = 5
BOUND = 1.01
BUILD = {"cargo", "rustc", "cc1", "cc1plus", "make", "ld", "lto1", "perf"}


def schedule():
    for alignment in d37.ALIGNMENTS:
        for i in range(ROUNDS):
            for side in (d37.SIDES if i % 2 == 0 else d37.SIDES[::-1]):
                yield alignment, side


def noisy(values):
    xs = sorted(Fraction(str(v)) for v in values)
    median = statistics.median(xs)
    if any(20 * abs(v - median) > median for v in xs):
        return True
    # D-60 requires at least two readings per cluster and a strict gap.
    return any(xs[i] - xs[i-1] > (xs[i-1] - xs[0]) + (xs[-1] - xs[i])
               for i in range(2, len(xs) - 1))


def reading(base, tip):
    for values in (base, tip):
        if len(values) != ROUNDS or not all(0 < x < math.inf for x in values):
            raise ValueError("expected five positive, finite samples per arm")
    before, after = statistics.median(base), statistics.median(tip)
    ratio = after / before
    return dict(base_ns=base, tip_ns=tip, medians_ns=[before, after], ratio=ratio,
                above=ratio > BOUND, undecided=ratio > BOUND and (noisy(base) or noisy(tip)))


def decide(a6, a7, verdict, relative, location, chosen_verdict=None):
    if max(a6, a7) <= BOUND:
        return "pass"
    if min(a6, a7) > BOUND:
        return "block"
    if verdict == "layout-sensitive":
        if chosen_verdict not in ("within", "rise"):
            return "needs-ruling"
        verdict = chosen_verdict
    if verdict == "within":
        return "placement"
    # Subtract decimal readings exactly at the strict D-59 boundary.
    spread = abs(Fraction(str(a6)) - Fraction(str(a7)))
    if verdict == "rise" and 0 < Fraction(str(relative)) < spread:
        return "D-59" if location and location.strip() else "needs-location"
    return "block"


def quiet():
    if os.getloadavg()[0] >= 4:
        return False
    processes = subprocess.check_output(["ps", "-eo", "stat=,comm="], text=True)
    return not any(name in BUILD and not status.startswith("T")
                   for status, name in (line.split(None, 1) for line in processes.splitlines()))


def measure(args, wrapper, unit, fx, inputs, alignment, order):
    cpus, workers = unit.lane(args)
    launcher = ["taskset", "-c", cpus] if args.dry else [wrapper]
    ready = (lambda: True) if args.dry else quiet
    env = dict(os.environ, GF2_CCX1_CPUS=cpus, GF2_BENCH="1", LC_ALL="C",
               RAYON_NUM_THREADS=str(workers))
    values = {s: [] for s in d37.SIDES}
    sizes = {s: set() for s in d37.SIDES}
    clocks = []
    void = 0
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        out = Path(temp)

        def run(size, prefix):
            witness = unit.command(args.view(arm), fx and args.view(fx), args.view(out),
                                   workers, size)
            sizes[side].add(json.dumps(d37.exec_record(witness, env), sort_keys=True))
            output = subprocess.check_output([*launcher, *prefix, *witness], env=env, text=True)
            clock = [line for line in output.splitlines() if line.startswith("clock:")]
            if not args.dry and (not clock or not all("held=yes" in line for line in clock)):
                raise ValueError(f"missing held-clock report: {clock}")
            reports.extend(clock)
            sample = unit.sample(output, workers, size)
            if sample.get("inputs", inputs) != inputs:
                raise ValueError(f"{unit.key}: seed or checksum differs from count")
            return sample

        for side in order:
            arm = d37.arm_path(args.arms, side, alignment)
            while True:
                while not ready():
                    time.sleep(20)
                reports = []
                ns = unit.timed(run, out)
                if ready():
                    values[side].append(ns)
                    clocks.append(reports)
                    break
                void += 1
    if sizes["base"] != sizes["tip"]:
        raise ValueError(f"unequal witness exec strings: {sizes}")
    return dict(reading(**values), clocks=clocks, void=void,
                exec=[json.loads(r) for r in sorted(sizes["base"])])


def run_unit(args, wrapper, unit, count, log, rows):
    fx = args.counts / count["fixture"] if count["fixture"] else None
    inputs = count["inputs"]
    if fx and d37.fixture_record(unit, fx) != inputs:
        raise ValueError(f"{unit.key}: fixture changed since count")
    ratios = []
    for alignment, group in itertools.groupby(schedule(), key=lambda item: item[0]):
        order = [side for _, side in group]
        previous = [r for r in rows if r["unit"] == unit.key and r["alignment"] == alignment]
        for attempt in range(2):
            if attempt < len(previous):
                result = previous[attempt]
            else:
                result = measure(args, wrapper, unit, fx, inputs, alignment, order)
                if attempt:
                    result["undecided"] = False
                d37.append(log, unit=unit.key, alignment=alignment, inputs=inputs,
                           attempt=attempt + 1, **result)
            if not result["undecided"]:
                break
        ratios.append(result["ratio"])
    return ratios


def select_units(sample, counts, driver):
    selected = {unit.key: unit for unit in sample}
    for key, row in counts.items():
        faults = row["faults"]
        if "unstable" not in faults:
            raise ValueError("count record lacks a fault instability flag; rerun the count pass")
        if key not in selected and (row["instructions"]["verdict"] in ("rise", "layout-sensitive")
                                    or faults["verdict"] == "rise" or faults["unstable"]):
            selected[key] = d37.DRIVERS[driver].parse(key)
    return list(selected.values())


def main():
    cli = d37.parser(__doc__)
    cli.add_argument("--counts", type=Path, required=True, help="count pass output directory")
    cli.add_argument("--locations", type=Path)
    cli.add_argument("--cpu", type=int, default=7)
    cli.add_argument("--dry", action="store_true",
                     help="rehearse the schedule outside the window; measures nothing citable")
    args = cli.parse_args()
    held = os.environ.get("GF2_BENCH_WINDOW") == "1" and os.environ.get("GF2_CLOCK_UNHELD") != "1"
    if not (held or args.dry):
        cli.error("requires a held-clock benchmark window or --dry")
    wrapper = None if args.dry else d37.ROOT / repository_files.live_file(d37.ROOT, "ccx1-bench-flock.sh")
    args.counts = args.counts.resolve()
    counts = args.counts / "run.jsonl"
    header, *records = map(json.loads, counts.read_text().splitlines())
    if header["driver"] != args.driver or header["sha256"] != d37.fingerprints(args.arms, args.driver):
        cli.error("timed witnesses differ from counted arms")
    by_key = {r["unit"]: r for r in records}
    args.units = select_units(d37.units(args.units, args.driver, allow_empty=True), by_key, args.driver)
    locations = json.loads(args.locations.read_text()) if args.locations else {}
    log, rows = d37.start(args, dry=args.dry, rounds=ROUNDS, bound=BOUND,
                          counts_sha256=d37.digest(counts), placements=list(d37.ALIGNMENTS),
                          **d37.DRIVERS[args.driver].timed_config)
    args.view = d37.Views(arm=args.arms, out=args.out, cnt=args.counts)
    try:
        results = time_units(args, wrapper, by_key, locations, log, rows)
    finally:
        args.view.close()
    name = "timed-dry.json" if args.dry else "timed.json"
    (args.out / name).write_text(json.dumps(results, indent=2) + "\n")


def time_units(args, wrapper, by_key, locations, log, rows):
    results = {}
    for unit in args.units:
        count = by_key[unit.key]
        a6, a7 = run_unit(args, wrapper, unit, count, log, rows)
        ir = count["instructions"]
        chosen = ir.get("chosen_verdict")
        relative = ir["relative"][ir["length"]] if chosen else ir["delta"] / ir["base"]["mean"]
        location = locations.get(unit.key, locations.get(unit.twin.key))
        result = dict(a6=a6, a7=a7, count=ir["verdict"], relative=relative, location=location,
                      verdict=decide(a6, a7, ir["verdict"], relative, location, chosen))
        if chosen:
            result["chosen_verdict"] = chosen
        print(unit.key, json.dumps(result), flush=True)
        results[unit.key] = result
    return results


if __name__ == "__main__":
    main()
