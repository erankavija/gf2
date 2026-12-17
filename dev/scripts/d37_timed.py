"""D-37 timed pass.

Queue python3 d37_timed.py ARMS SAMPLE OUT --counts COUNT_OUT directly.
The schedule includes the fixed sample, every instruction rise whose larger relative delta
reaches 0.1 % (D-68), every noisy null, and every rise or instability in either fault
layout of a unit.
Each sample takes the benchmark lock and held clock via the CCX1 wrapper.
The command exits successfully for any completed measurement, including
a block, so the window cannot give a final unit another draw. run.jsonl
retains every five-round reading. timed.json reports the final decisions.
--locations takes a JSON object mapping the unit key to the code location
of a count rise. Supply it on resume to complete D-59 without retiming.
For a noisy split, --resolve-splits runs paired Callgrind outside the window
on the count CPU under its original lock. Both budgets reuse that evidence.
Outside the window, either option reruns decisions over the readings a
window run recorded, and is refused if any selected unit lacks one.

Elimination samples use the task-clock slope between 1 and CALLS.
Dense samples use a fixed call count per unit calibrated from the base count
pass, timing operations without input generation, PLE clone or result drop.

Both arms run with argument vectors of equal byte length, through
fixed-length views under /tmp, in one environment and working directory;
each reading records all three. For split timed readings under D-61, D-43
uses the within class for placement, D-59 compares a rise's larger
relative delta to the spread between alignments, and D-63 accepts a
fall when paired page faults on both layouts of that budget are within
or fall. Results report instability. A count log with a missing fault
layout is refused until d37_count.py --fill-missing-faults completes it.

--dry runs the same schedule outside the window, pinned by taskset to the
lane, without the lock, the held clock or the quiet-host wait. It writes
timed-dry.json in place of timed.json; nothing it measures is a result.

Self-test: python3 dev/scripts/d37_test.py, from the repository root.
"""

import argparse
from datetime import datetime, timezone
from fractions import Fraction
import hashlib
import itertools
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

import d37
import d37_count
import repository_files

ROUNDS = 5
BOUND = 1.01
# D-68: a count rise times a unit only when its larger relative delta reaches 0.1 %.
RISE_FLOOR = Fraction(1, 1000)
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


def decide(a6, a7, verdict, relative, location, fault_layouts=None):
    if max(a6, a7) <= BOUND:
        return "pass"
    if min(a6, a7) > BOUND:
        return "block"
    if verdict == "noisy":
        return "needs-callgrind"
    if verdict == "within":
        return "placement"
    if verdict == "fall":
        layouts = fault_layouts or {}
        if (d37_count.fault_status(layouts)["missing_fault_layouts"]
                or any(layouts[length]["verdict"] == "rise" for length in d37_count.FAULT_SIDES)):
            return "block"
        return "D-63"
    # Subtract decimal readings exactly at the strict D-59 boundary.
    spread = abs(Fraction(str(a6)) - Fraction(str(a7)))
    if verdict == "rise" and 0 < Fraction(str(relative)) < spread:
        return "D-59" if location and location.strip() else "needs-location"
    return "block"


def quiet():
    """Return the blocking reason, or None when the host is quiet."""
    load = os.getloadavg()[0]
    if load >= 4:
        return {"load_1m": load}
    processes = subprocess.check_output(["ps", "-eo", "stat=,pid=,comm="], text=True)
    blocked = []
    for line in processes.splitlines():
        status, pid, name = line.split(None, 2)
        if name in BUILD and status[0] not in {"T", "t"}:
            blocked.append(dict(name=name, pid=int(pid)))
    return {"processes": blocked} if blocked else None


def timestamp(clock):
    return datetime.fromtimestamp(clock.time(), timezone.utc).isoformat(timespec="milliseconds").replace(
        "+00:00", "Z")


def wait_quiet(log, reason, sample, sleep, clock):
    while reason is not None:
        started_at = timestamp(clock)
        started = clock.monotonic()
        try:
            sleep(20)
        finally:
            record = dict(event="quiet-wait", time=started_at, reason=reason,
                          duration_seconds=clock.monotonic() - started, **sample)
            d37.append(log, **record)
            print(json.dumps(record), file=sys.stderr, flush=True)
        reason = quiet()


def report_wait_summary(log):
    with log.open() as records:
        durations = [row["duration_seconds"] for row in map(json.loads, records)
                     if row.get("event") == "quiet-wait"]
    summary = dict(event="summary", quiet_wait_seconds=sum(durations, 0.0),
                   quiet_waits=len(durations))
    print(json.dumps(summary), file=sys.stderr, flush=True)


def measure(args, wrapper, unit, fx, inputs, alignment, order, log,
            *, sleep=None, clock=time):
    cpus, workers = unit.lane(args)
    launcher = ["taskset", "-c", cpus] if args.dry else [wrapper]
    sleep = time.sleep if sleep is None else sleep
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
            if isinstance(unit, d37.Dense):
                operation.update(calls=sample["calls"], elapsed_ns=sample["elapsed_ns"])
            return sample

        for side in order:
            arm = d37.arm_path(args.arms, side, alignment)
            sample = dict(unit=unit.key, alignment=alignment, side=side)
            reason = None if args.dry else quiet()
            while True:
                wait_quiet(log, reason, sample, sleep, clock)
                reports = []
                operation = {}
                started_at = timestamp(clock)
                ended_at = None
                status = "failed"
                try:
                    ns = unit.timed(run, out)
                    ended_at = timestamp(clock)
                    reason = None if args.dry else quiet()
                    status = "accepted" if reason is None else "void"
                finally:
                    d37.append(log, event="sample", started_at=started_at,
                               ended_at=ended_at or timestamp(clock), status=status, **sample, **operation)
                if reason is None:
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
    if isinstance(unit, d37.Dense):
        pin = inputs["seed_a"] if unit.inputs["selector"] == "invert" else None
        unit = unit._replace(pin=pin, timed_calls=count["timed_calls"])
        if unit.inputs != inputs or unit.timed_calls < 1:
            raise ValueError(f"{unit.key}: invalid dense count record")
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
                result = measure(args, wrapper, unit, fx, inputs, alignment, order, log)
                if attempt:
                    result["undecided"] = False
                d37.append(log, unit=unit.key, alignment=alignment, inputs=inputs,
                           attempt=attempt + 1, **result)
            if not result["undecided"]:
                break
        ratios.append(result["ratio"])
    return ratios


def unread(units, rows):
    """Keys of units without a decided reading, or both attempts, at every alignment."""
    missing = []
    for unit in units:
        for alignment in d37.ALIGNMENTS:
            previous = [r for r in rows if r["unit"] == unit.key and r["alignment"] == alignment]
            if len(previous) < 2 and not any(not r["undecided"] for r in previous):
                missing.append(unit.key)
                break
    return missing


def rises(instructions):
    """A count rise whose larger relative delta, at either D-61 length, reaches RISE_FLOOR."""
    return instructions["verdict"] == "rise" and max(
        Fraction(str(delta)) for delta in instructions["relative"].values()) >= RISE_FLOOR


def select_units(sample, counts, driver):
    selected = {unit.key: unit for unit in sample}
    incomplete = []
    for key, row in counts.items():
        faults = row.get("fault_layouts") or {}
        status = d37_count.fault_status(faults)
        if status["missing_fault_layouts"]:
            d37_count.report_incomplete_faults(key, status)
            incomplete.append(key)
            continue
        # A resumed journal may already have the exact verdict for a noisy twin.
        unit = d37.DRIVERS[driver].parse(key)
        if key not in selected and (rises(row["instructions"])
                                    or row["instructions"]["verdict"] == "noisy"
                                    or d37_count.noisy_null(counts.get(unit.twin.key, {}))
                                    or status["unstable"]
                                    or any(d37_count.valid_fault_reading(reading)
                                           and reading["verdict"] == "rise"
                                           for reading in faults.values())):
            selected[key] = unit
    if incomplete:
        raise ValueError(f"{len(incomplete)} count records lack a fault layout; "
                         "complete them with d37_count.py --fill-missing-faults")
    return list(selected.values())


def resume_counts(previous, current, contents):
    """Keep timing rounds when the selection grows over an append-only count log."""
    changing = {"counts_sha256", "units"}
    if ({k: v for k, v in previous.items() if k not in changing}
            != {k: v for k, v in current.items() if k not in changing}
            or not set(previous["units"]).issubset(current["units"])):
        return False
    digest = hashlib.sha256()
    for line in contents.splitlines(keepends=True):
        digest.update(line)
        if digest.hexdigest() == previous["counts_sha256"]:
            return True
    return False


def main():
    cli = d37.parser(__doc__)
    cli.add_argument("--counts", type=Path, required=True, help="count pass output directory")
    cli.add_argument("--locations", type=Path)
    cli.add_argument("--resolve-splits", action="store_true",
                     help="profile noisy splits using completed window timings")
    cli.add_argument("--cpu", type=int, default=7)
    cli.add_argument("--dry", action="store_true",
                     help="rehearse the schedule outside the window; measures nothing citable")
    args = cli.parse_args()
    held = os.environ.get("GF2_BENCH_WINDOW") == "1" and os.environ.get("GF2_CLOCK_UNHELD") != "1"
    decide_only = not (held or args.dry)
    if args.resolve_splits and not decide_only:
        cli.error("--resolve-splits requires completed timings outside the window")
    if decide_only and not ((args.locations or args.resolve_splits) and (args.out / "run.jsonl").exists()):
        cli.error("requires a held-clock benchmark window or --dry")
    wrapper = None if args.dry else d37.ROOT / repository_files.live_file(d37.ROOT, "ccx1-bench-flock.sh")
    args.counts = args.counts.resolve()
    counts = args.counts / "run.jsonl"
    contents = counts.read_bytes()
    header, *records = map(json.loads, contents.splitlines())
    if header.get("count_rule") != d37.COUNT_RULE:
        cli.error(f"requires a count pass under {d37.COUNT_RULE}")
    if header["driver"] != args.driver or header["sha256"] != d37.fingerprints(args.arms, args.driver):
        cli.error("timed witnesses differ from counted arms")
    by_key = d37_count.count_records(records, header["reps"])
    if d37.DRIVERS[args.driver] is d37.Dense:
        preflight = args.counts / "preflight.jsonl"
        if header["preflight_sha256"] != d37.digest(preflight):
            cli.error("preflight changed since counting")
        pins = {r["unit"]: r["inputs"] for r in map(json.loads, preflight.read_text().splitlines()[1:])
                if not r.get("singular")}
        if len(by_key) != len(records) or {k: r["inputs"] for k, r in by_key.items()} != pins:
            cli.error("duplicate, incomplete or mismatched dense counts")
    args.units = select_units(d37.units(args.units, args.driver, allow_empty=True), by_key, args.driver)
    if any(u.key not in by_key for u in args.units):
        cli.error("timed selection absent from count pass")
    locations = json.loads(args.locations.read_text()) if args.locations else {}
    resumed_counts = {}

    def resume(old, new, rows):
        for row in rows:
            if row.get("event") == "count-resume":
                old = dict(old, counts_sha256=row["counts_sha256"], units=row["units"])
        if old == new:
            return True
        if args.driver == "dense" and old["counts_sha256"] != new["counts_sha256"]:
            return False
        if resume_counts(old, new, contents):
            resumed_counts.update(counts_sha256=new["counts_sha256"], units=new["units"])
            return True
        return False

    log, rows = d37.start(args, dry=args.dry, rounds=ROUNDS, bound=BOUND,
                          counts_sha256=hashlib.sha256(contents).hexdigest(),
                          placements=list(d37.ALIGNMENTS),
                          resume=resume,
                          **d37.DRIVERS[args.driver].timed_config)
    profiles = {r["unit"]: r for r in rows if r.get("event") == "callgrind"}
    rows = [row for row in rows if row.get("event") is None]
    if decide_only and (missing := unread(args.units, rows)):
        cli.error(f"requires a held-clock benchmark window: {len(missing)} units lack a "
                  f"completed reading, first {missing[0]}")
    if resumed_counts:
        d37.append(log, event="count-resume", **resumed_counts)
    args.view = d37.Views(arm=args.arms, out=args.out, cnt=args.counts)
    try:
        if args.resolve_splits:
            resolve_splits(args, header, by_key, rows, log, profiles)
        for unit in args.units:
            if unit.twin.key in profiles:
                by_key[unit.key]["instructions"] = profiles[unit.twin.key]["instructions"]
        results = time_units(args, wrapper, by_key, locations, log, rows)
    finally:
        args.view.close()
        report_wait_summary(log)
    name = "timed-dry.json" if args.dry else "timed.json"
    output = args.out / name
    if output.exists():
        for key, previous in json.loads(output.read_text()).items():
            if key in results and previous["verdict"] != results[key]["verdict"]:
                d37.append(log, event="decision", unit=key, **previous)
    output.write_text(json.dumps(results, indent=2) + "\n")


def resolve_splits(args, header, by_key, rows, log, profiles):
    """Reuse the count fixture, CPU, lane lock and pilot for both budgets."""
    for unit in args.units:
        twin = unit.twin
        if twin.key in profiles or by_key[unit.key]["instructions"]["verdict"] != "noisy":
            continue
        a6, a7 = run_unit(args, None, unit, by_key[unit.key], log, rows)
        if not min(a6, a7) <= BOUND < max(a6, a7):
            continue
        count = by_key[twin.key]
        if isinstance(twin, d37.Dense) and twin.inputs["selector"] == "invert":
            twin = twin._replace(pin=count["inputs"]["seed_a"])
        fx = args.counts / count["fixture"] if count["fixture"] else None
        bounds = [count[key]["bound"] for key in ("perf", "padded")]
        profile = argparse.Namespace(**vars(args))
        profile.cpu = header["cpu"]
        profile.lock = Path(header["lock"])
        profile.paired_callgrind = header["pairs"]
        with tempfile.TemporaryDirectory(dir=args.counts) as temp:
            (short, padded), execs = d37_count.paired_layouts(
                profile, twin, fx, Path(temp), bounds)
        record = dict(event="callgrind", unit=twin.key, short=short, padded=padded,
                      exec=execs, instructions=d37_count.layout_count(short, padded))
        d37.append(log, **record)
        profiles[twin.key] = record


def time_units(args, wrapper, by_key, locations, log, rows):
    results = {}
    for unit in args.units:
        count = by_key[unit.key]
        a6, a7 = run_unit(args, wrapper, unit, count, log, rows)
        ir = count["instructions"]
        relative = float(ir["relative"][ir["length"]])
        location = locations.get(unit.key, locations.get(unit.twin.key))
        faults = count.get("fault_layouts") or {}
        result = dict(a6=a6, a7=a7, count=ir["verdict"], relative=relative, location=location,
                      verdict=decide(a6, a7, ir["verdict"], relative, location, faults),
                      **d37_count.fault_status(faults))
        print(unit.key, json.dumps(result), flush=True)
        results[unit.key] = result
    return results


if __name__ == "__main__":
    main()
