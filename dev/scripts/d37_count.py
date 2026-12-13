"""Count D-37 instructions and faults per call.

At each length the instruction reading compares the delta to
±max(64, max(base)/10^7).
Fault ranges overlap within one page. Only rises exceed a one-sided bound.
Faults are unstable when an arm averages at least 100 per call and its
spread exceeds 1% of its mean.
Use --reps to cover both arms' huge-page steps under the load gate. With
--paired-callgrind N, also measure a base/base null pair each repetition.
If a null difference exceeds the instruction bound, use N pilot-selected
pairs after skipping calls 0 and 1. Only one-core twins run Callgrind.
Both arms and every null run with argument vectors of equal byte length,
through fixed-length views under /tmp, in one environment and working
directory. D-61 counts both arms of each one-core unit with every path
16 bytes longer in the second layout, including paired Callgrind when used.
Either rise makes the unit a rise, two falls make it a fall, and the rest
are within. The record includes both deltas, the larger relative delta and
the layout-sensitive flag for base counts that differ by more than the bound.
Core-set units inherit the instruction count and flag from the one-core twin.
Resume with the same arguments. run.jsonl holds the configuration followed
by one record per completed unit, including any implicit one-core twin.

Self-test: python3 dev/scripts/d37_test.py, from the repository root.
"""

from contextlib import contextmanager
import fcntl
from fractions import Fraction
import json
import math
import os
from pathlib import Path
import re
import statistics
import subprocess
import tempfile
import time

import d37

IR = "instructions:u"
FAULT = "page-faults:u"
FAULT_MIN_MEAN = 100
FAULT_SPREAD_PERCENT = 1


def classify(delta, bound):
    return "rise" if delta > bound else "fall" if delta < -bound else "within"


def summary(base, tip):
    def stats(values):
        return dict(mean=statistics.mean(values), spread=max(values) - min(values), values=values)
    before, after = stats(base), stats(tip)
    return dict(base=before, tip=after, delta=after["mean"] - before["mean"])


def instructions(base, tip):
    result = summary(base, tip)
    bound = max(64, Fraction(max(base)) / 10_000_000)
    return dict(result, bound=bound, verdict=classify(result["delta"], bound))


def faults(base, tip):
    result = summary(base, tip)
    verdict = ("rise" if min(tip) - max(base) > 1 else
               "fall" if min(base) - max(tip) > 1 else "within")
    unstable = any(arm["mean"] >= FAULT_MIN_MEAN
                   and 100 * arm["spread"] > FAULT_SPREAD_PERCENT * arm["mean"]
                   for arm in (result["base"], result["tip"]))
    return dict(result, verdict=verdict, overlap=verdict == "within", unstable=unstable)


PADDED = dict(base="layout", tip="layout_tip")


def layout_count(short, padded):
    readings = dict(short=short, padded=padded)
    deltas = {length: reading["delta"] for length, reading in readings.items()}
    relative = {length: Fraction(deltas[length]) / Fraction(reading["base"]["mean"])
                for length, reading in readings.items()}
    length = max(relative, key=relative.__getitem__)
    verdicts = {short["verdict"], padded["verdict"]}
    verdict = "rise" if "rise" in verdicts else "fall" if verdicts == {"fall"} else "within"
    return dict(readings[length], verdict=verdict, length=length, deltas=deltas, relative=relative)


def layout(base, shifted, bound):
    delta = statistics.mean(shifted) - statistics.mean(base)
    return dict(values=shifted, delta=delta, pad=d37.LAYOUT_PAD, sensitive=abs(delta) > bound)


def paired(base, tip, bound):
    if len(base) != len(tip) or len(base) < 4:
        raise ValueError("need matching call indices and at least two measured pairs")
    diffs = [y - x for x, y in zip(base[2:], tip[2:])]
    sd = statistics.stdev(diffs)
    upper = statistics.mean(diffs) + 2 * sd / math.sqrt(len(diffs))
    return dict(summary(base[2:], tip[2:]), warmup=[base[:2], tip[:2]], diffs=diffs,
                sd=sd, upper=upper, bound=bound, verdict=classify(upper, bound))


def read_calls(out, pairs):
    if any(out.glob("ir.*-*")):
        raise ValueError("per-thread dump, expected merged threads")
    calls = []
    # Part 1 is startup. Part k+2 ends at entry to call k+1.
    for index in range(1, pairs + 4):
        path = out / f"ir.{index}"
        text = path.read_text(errors="replace")
        total = re.search(r"^totals: (\d+)$", text, re.M)
        if (not total or f"part: {index}\n" not in text or "events: Ir\n" not in text
                or "desc: Trigger: --dump-before=" not in text):
            raise ValueError(f"{path}: incomplete or unexpected dump")
        if index > 1:
            calls.append(int(total[1]))
    return calls


def view(args, path, pad=0):
    return None if path is None else args.view(path, pad)


def callgrind(args, unit, fx, side, out, pad=0):
    out.mkdir()
    witness = unit.command(view(args, d37.arm_path(args.arms, side, 6), pad),
                           view(args, fx, pad), view(args, out, pad), 1,
                           unit.profile_size(args.paired_callgrind))
    cmd = ["taskset", "-c", str(args.cpu), "valgrind", "--tool=callgrind",
           "--collect-atstart=yes", "--separate-threads=no", "--demangle=no",
           f"--dump-before={unit.dump_before}", f"--callgrind-out-file={view(args, out, pad)}/ir",
           *witness]
    last = out / f"ir.{args.paired_callgrind + 3}"
    env = dict(os.environ, RAYON_NUM_THREADS="1")
    with subprocess.Popen(cmd, stdout=subprocess.DEVNULL, env=env) as proc:
        try:
            while proc.poll() is None:
                if last.exists() and "\ntotals: " in last.read_text(errors="replace"):
                    break
                time.sleep(0.2)
        finally:
            if proc.poll() is None:
                proc.terminate()
            elif proc.returncode:
                raise RuntimeError(f"Callgrind exited {proc.returncode} for {unit.key}")
    return dict(calls=read_calls(out, args.paired_callgrind), exec=d37.exec_record(witness, env))


def perf_values(text):
    result = {}
    for line in text.splitlines():
        fields = line.split(",")
        if len(fields) >= 5 and fields[2] in (IR, FAULT):
            value, _, event, running, percent = fields[:5]
            if event in result or int(running) <= 0 or float(percent) != 100:
                raise ValueError(f"incomplete counter: {line}")
            result[event] = int(value)
    if result.keys() != {IR, FAULT}:
        raise ValueError(f"missing counter: {text}")
    return result


def slope(args, unit, fx, side, out, pad=0):
    cpus, workers = unit.lane(args)
    env = dict(os.environ, LC_ALL="C", RAYON_NUM_THREADS=str(workers))
    arm = view(args, d37.arm_path(args.arms, side, 6), pad)
    stats = out / "perf.csv"

    def measure(size):
        witness = unit.command(arm, view(args, fx, pad), view(args, out, pad), workers, size)
        cmd = ["taskset", "-c", cpus, "perf", "stat", "--no-big-num", "-x,",
               "-e", f"{IR},{FAULT}", "-o", stats, "--", *witness]
        sample = unit.sample(subprocess.check_output(cmd, text=True, env=env), workers, size)
        return dict(size=size, calls=sample["calls"], inputs=sample.get("inputs"),
                    exec=d37.exec_record(witness, env), **perf_values(stats.read_text()))

    for low, high in unit.windows:
        short, long = measure(low), measure(high)
        n = long["calls"] - short["calls"]
        if n > 0:
            return dict(short=short, long=long,
                        **{k: Fraction(long[k] - short[k], n) for k in (IR, FAULT)})
    raise ValueError(f"{unit.key}: no call-count difference")


@contextmanager
def lane_lock(path):
    with path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def check_exec(row):
    for end in ("short", "long"):
        check_exec_records({side: r[end]["exec"] for side, r in row.items()})


def check_exec_records(records):
    """Equal argv bytes within each layout and one environment and cwd across both."""
    base = records["base"]
    padded = [records[side]["argv_bytes"] for side in PADDED.values() if side in records]
    if len(set(padded)) > 1:
        raise ValueError(f"unequal witness exec strings: {records}")
    for side, record in records.items():
        grown = record["argv_bytes"] - base["argv_bytes"]
        if ((grown < d37.LAYOUT_PAD if side in PADDED.values() else grown != 0)
                or {k: v for k, v in record.items() if k != "argv_bytes"}
                != {k: v for k, v in base.items() if k != "argv_bytes"}):
            raise ValueError(f"unequal witness exec strings: {records}")


def repetitions(args, unit, fx, out, null, layout=False):
    rows = []
    for i in range(args.reps):
        order = d37.SIDES if i % 2 == 0 else d37.SIDES[::-1]
        while True:
            with lane_lock(args.lock):
                start = os.getloadavg()[0]
                if start < args.load_max:
                    row = {side: slope(args, unit, fx, side, out) for side in order}
                    if null:
                        row["null"] = slope(args, unit, fx, "base", out)
                    if layout:
                        for side in order:
                            row[PADDED[side]] = slope(args, unit, fx, side, out, d37.LAYOUT_PAD)
                    check_exec(row)
                    end = os.getloadavg()[0]
                    if end < args.load_max:
                        rows.append(dict(row, load=[start, end]))
                        break
            time.sleep(30)
    return rows


def paired_layouts(args, unit, fx, out, bounds):
    readings = []
    execs = {}
    with lane_lock(args.lock):
        for index, (pad, bound) in enumerate(zip((0, d37.LAYOUT_PAD), bounds)):
            calls = []
            for side in d37.SIDES:
                run = callgrind(args, unit, fx, side, out / f"{d37.SIDE_DIRS[side]}-{index}", pad)
                calls.append(run["calls"])
                execs[PADDED[side] if pad else side] = run["exec"]
            readings.append(paired(*calls, bound))
    check_exec_records(execs)
    return readings, execs


def count(args, unit, fx, out, twin):
    rows = repetitions(args, unit, fx, out, args.paired_callgrind and not twin, not twin)
    if fx is None:
        inputs = rows[0]["base"]["short"]["inputs"]
        if any(row[side][end]["inputs"] != inputs for row in rows
               for side in ("base", "tip", "null", *PADDED.values()) if side in row
               for end in ("short", "long")):
            raise ValueError(f"{unit.key}: seed or checksum mismatch")
    else:
        inputs = d37.fixture_record(unit, fx)
        if twin and inputs != twin["inputs"]:
            raise ValueError(f"{unit.key}: changed fixture")

    def series(event, sides=d37.SIDES):
        return [[row[side][event] for row in rows] for side in sides]

    result = dict(inputs=inputs, repetitions=rows, faults=faults(*series(FAULT)))
    if twin:
        return dict(result, instructions=twin["instructions"], layout=twin["layout"],
                    source=unit.twin.key)

    short = instructions(*series(IR))
    padded = instructions(*series(IR, PADDED.values()))
    bounds = short["bound"], padded["bound"]
    result.update(source="perf", perf=short, padded=padded)
    if args.paired_callgrind:
        spread = max(abs(row["base"][IR] - row["null"][IR]) for row in rows)
        result["null_spread"] = spread
        if spread > bounds[0]:
            (short, padded), execs = paired_layouts(args, unit, fx, out, bounds)
            result.update(source="callgrind", callgrind=dict(short=short, padded=padded, exec=execs))
    result.update(instructions=layout_count(short, padded),
                  layout=layout(short["base"]["values"], padded["base"]["values"], bounds[0]))
    return result


def main():
    cli = d37.parser(__doc__)
    cli.add_argument("--cpu", required=True, type=int)
    cli.add_argument("--lock", required=True, type=d37.external, help="lane lock file")
    cli.add_argument("--reps", type=int, default=2)
    cli.add_argument("--load-max", type=float, default=24)
    cli.add_argument("--paired-callgrind", type=int, metavar="PAIRS")
    args = cli.parse_args()
    pairs = args.paired_callgrind
    if (args.reps < 2 or (pairs is not None and pairs < 2)
            or not 0 < args.load_max < math.inf or args.cpu < 0):
        cli.error("need at least two repetitions and pairs, positive load limit and valid CPU")
    args.units = d37.units(args.units, args.driver)
    log, records = d37.start(args, reps=args.reps, pairs=pairs, load_max=args.load_max,
                             layout_pad=d37.LAYOUT_PAD, count_rule=d37.COUNT_RULE,
                             fault_instability=dict(min_mean=FAULT_MIN_MEAN,
                                                    spread_percent=FAULT_SPREAD_PERCENT),
                             lock=str(args.lock), alignment=6, **d37.DRIVERS[args.driver].count_config)
    done = {row["unit"]: row for row in records}
    args.view = d37.Views(arm=args.arms, out=args.out)
    try:
        run_units(args, log, done)
    finally:
        args.view.close()


def run_units(args, log, done):
    for requested in args.units:
        for unit in (requested.twin, requested):
            if unit.key in done:
                continue
            twin = done.get(unit.twin.key)
            with tempfile.TemporaryDirectory(dir=args.out) as temp:
                out = Path(temp)
                if twin:
                    fx = args.out / twin["fixture"]
                else:
                    with lane_lock(args.lock):
                        fx = unit.fixture(args)
                result = count(args, unit, fx, out, twin)
                row = dict(unit=unit.key, fixture=fx.name if fx else None, **result)
                append_result(log, row)
                done[unit.key] = row


def append_result(log, row):
    d37.append(log, **row)
    print(row["unit"], json.dumps({k: row[k] for k in ("instructions", "faults", "layout")},
                                  default=float), flush=True)


if __name__ == "__main__":
    main()
