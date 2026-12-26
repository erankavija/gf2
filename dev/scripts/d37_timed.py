"""D-37 timed pass.

Run python3 d37_timed.py ARMS SAMPLE OUT --counts COUNT_OUT.
The schedule includes the fixed sample, every instruction rise whose larger relative delta
reaches 0.1 % (D-68), every noisy null, and every rise or instability in either fault
layout of a unit.
Each sample runs pinned to its lane through bench-pin.sh. A result needs
a quiet host, which the caller arranges.
The command exits successfully for any completed measurement, including
a block, so a retry on failure cannot give a final unit another draw.

D-75 judges a unit by the smaller of its ratios at the two alignments: `block`
from 1.05, `recorded-loss` above 1.01, `pass` otherwise. A reading from 1.05
with a noisy arm (D-43, D-60) is repeated once, and the repeat is final.
run.jsonl retains every five-round reading. timed.json holds the verdict and
both ratios of every unit; the run ends with a list of the blocks and
recorded losses.

Elimination samples use the task-clock slope between 1 and CALLS.
Dense samples use a fixed call count per unit calibrated from the base count
pass. Each sample records the witness's `timed_scope`, which states what its
timer covers.

The run header states the resolved gf2-core and gf2-kernels-simd features of
each arm, and an arm built with `test-support` or without that record is not
timed. Every sample and reading states its `calling_thread`,
`main` or `pool-worker`, and `elimination_perfstat` adds
`calling_thread_reason`. --calling-thread selects the thread for the run; the
count pass uses the same one. Each result in timed.json states the features and
the calling thread of its log's header, or `unrecorded`, with a warning, where
an old log lacks them.

Both arms run with argument vectors of equal byte length, through
fixed-length views under /tmp, in one environment and working directory;
each reading records all three. Each result also states the unit's count
verdict, its larger relative delta and its fault instability, which select
units and decide nothing here. A count log with a missing fault layout is
refused until d37_count.py --fill-missing-faults completes it.

--dry runs the same schedule as a rehearsal. It writes timed-dry.json in
place of timed.json; nothing it measures is a result.

Self-test: python3 dev/scripts/d37.test.py, from the repository root.
"""

from datetime import datetime, timezone
from enum import StrEnum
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
import timed_build

ROUNDS = 5
# D-75: the smaller ratio blocks from BLOCK and is a recorded loss above RECORD.
BLOCK = 1.05
RECORD = 1.01
# D-68: a count rise times a unit only when its larger relative delta reaches 0.1 %.
RISE_FLOOR = Fraction(1, 1000)


class Verdict(StrEnum):
    BLOCK = "block"
    RECORDED_LOSS = "recorded-loss"
    PASS = "pass"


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
    # Divide the recorded decimals before rounding so exact D-75 limits stay exact.
    ratio = float(Fraction(str(after)) / Fraction(str(before)))
    return dict(base_ns=base, tip_ns=tip, medians_ns=[before, after], ratio=ratio,
                undecided=ratio >= BLOCK and (noisy(base) or noisy(tip)))


def decide(a6, a7):
    ratio = min(a6, a7)
    if ratio >= BLOCK:
        return Verdict.BLOCK
    return Verdict.RECORDED_LOSS if ratio > RECORD else Verdict.PASS


def timestamp(clock):
    return datetime.fromtimestamp(clock.time(), timezone.utc).isoformat(timespec="milliseconds").replace(
        "+00:00", "Z")


def measure(args, launcher, unit, fx, inputs, alignment, order, log, *, clock=time):
    cpus, workers = unit.lane(args)
    env = dict(os.environ, GF2_CCX1_CPUS=cpus, GF2_BENCH="1", LC_ALL="C",
               RAYON_NUM_THREADS=str(workers))
    values = {s: [] for s in d37.SIDES}
    sizes = {s: set() for s in d37.SIDES}
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        out = Path(temp)

        def run(size, prefix):
            witness = unit.command(args.view(arm), fx and args.view(fx), args.view(out),
                                   workers, size)
            sizes[side].add(json.dumps(d37.exec_record(witness, env), sort_keys=True))
            output = subprocess.check_output([launcher, *prefix, *witness], env=env, text=True)
            sample = unit.sample(output, workers, size)
            if sample.get("inputs", inputs) != inputs:
                raise ValueError(f"{unit.key}: seed or checksum differs from count")
            if isinstance(unit, d37.Dense):
                operation.update({key: sample[key] for key in ("calls", "elapsed_ns", "timed_scope")})
            return sample

        for side in order:
            arm = d37.arm_path(args.arms, side, alignment)
            operation = {}
            started_at = timestamp(clock)
            status = "failed"
            try:
                values[side].append(unit.timed(run, out))
                status = "accepted"
            finally:
                d37.append(log, event="sample", started_at=started_at, ended_at=timestamp(clock),
                           status=status, unit=unit.key, alignment=alignment, side=side,
                           **d37.thread_record(unit), **operation)
    if sizes["base"] != sizes["tip"]:
        raise ValueError(f"unequal witness exec strings: {sizes}")
    return dict(reading(**values), **d37.thread_record(unit),
                exec=[json.loads(r) for r in sorted(sizes["base"])])


def run_unit(args, launcher, unit, count, log, rows):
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
                result = measure(args, launcher, unit, fx, inputs, alignment, order, log)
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
    cli.add_argument("--cpu", type=int, default=7)
    cli.add_argument("--dry", action="store_true",
                     help="rehearse the schedule into timed-dry.json; measures nothing citable")
    args = cli.parse_args()
    launcher = d37.ROOT / repository_files.live_file(d37.ROOT, "bench-pin.sh")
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
    d37.choose_thread(args)
    counted = header.get("calling_thread", d37.default_thread(args.driver))
    if counted != args.calling_thread:
        cli.error(f"counted from {counted}, timed from {args.calling_thread}: "
                  "count and time with one --calling-thread")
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

    log, rows = d37.start(args, dry=args.dry, rounds=ROUNDS, block=BLOCK, record=RECORD,
                          counts_sha256=hashlib.sha256(contents).hexdigest(),
                          placements=list(d37.ALIGNMENTS),
                          resume=resume,
                          **d37.DRIVERS[args.driver].timed_config)
    rows = [row for row in rows if row.get("event") is None]
    if unread(args.units, rows):
        d37.check_features(args.arms)
    if resumed_counts:
        d37.append(log, event="count-resume", **resumed_counts)
    args.view = d37.Views(arm=args.arms, out=args.out, cnt=args.counts)
    try:
        results = time_units(args, launcher, by_key, log, rows)
        context = recorded_context(log)
        for unit in args.units:
            if context["calling_thread"] != "unrecorded":
                results[unit.key].update(d37.thread_record(unit))
            results[unit.key].update(context)
    finally:
        args.view.close()
    name = "timed-dry.json" if args.dry else "timed.json"
    (args.out / name).write_text(json.dumps(results, indent=2) + "\n")
    print_losses(results)


def print_losses(results):
    """The number of units under each verdict, then every block and recorded loss."""
    by_verdict = {verdict: [] for verdict in Verdict}
    for key, result in results.items():
        by_verdict[result["verdict"]].append((key, result))
    print(", ".join(f"{verdict}: {len(units)}" for verdict, units in by_verdict.items()))
    for verdict in (Verdict.BLOCK, Verdict.RECORDED_LOSS):
        for key, result in by_verdict[verdict]:
            print(f"{verdict} a6={result['a6']:.4f} a7={result['a7']:.4f} {key}")


def recorded_context(log):
    """The features and calling thread that the log's header states, for each result."""
    with log.open() as stream:
        header = json.loads(stream.readline())
    fields = ("calling_thread", *timed_build.FEATURE_FIELDS.values())
    missing = [field for field in fields if field not in header]
    if missing:
        print(f"warning: {log} records no {', '.join(missing)}; "
              "its results state them as unrecorded", file=sys.stderr)
    return {field: header.get(field, "unrecorded") for field in fields}


def time_units(args, launcher, by_key, log, rows):
    results = {}
    for unit in args.units:
        count = by_key[unit.key]
        a6, a7 = run_unit(args, launcher, unit, count, log, rows)
        ir = count["instructions"]
        result = dict(a6=a6, a7=a7, verdict=decide(a6, a7), count=ir["verdict"],
                      relative=float(ir["relative"][ir["length"]]),
                      **d37_count.fault_status(count.get("fault_layouts") or {}))
        print(unit.key, json.dumps(result), flush=True)
        results[unit.key] = result
    return results


if __name__ == "__main__":
    main()
