"""Count D-37 instructions and faults per call.

At each length the instruction reading compares the delta to
±max(64, max(base)/10^7).
Fault ranges overlap within one page. Only rises exceed a one-sided bound.
Faults are unstable when an arm averages at least 100 per call and its
spread exceeds 1% of its mean.
Use --reps to cover both arms' huge-page steps under the load gate. With
--paired-callgrind N, also measure a base/base null pair each repetition.
A null difference beyond the bound requires native timing. For a split,
d37_timed.py --resolve-splits uses N pilot-selected Callgrind pairs on
the one-core twin after skipping calls 0 and 1.
Both arms and every null run with argument vectors of equal byte length,
through fixed-length views under /tmp, in one environment and working
directory. D-61 counts both arms of every unit with every path 16 bytes
longer in the second layout, including paired Callgrind when used.
Either rise makes the unit a rise, two falls make it a fall, and the rest
are within. The record includes both deltas, the larger relative delta and
the layout-sensitive flag for base counts that differ by more than the bound.
Core-set units inherit instruction evidence from the one-core twin. Both
layouts contribute to the fault verdict and instability of each budget.
Resume with the same arguments to reuse recorded evidence. Add
--fill-missing-faults to append only missing padded fault pairs for recorded
non-dense units. run.jsonl retains the original records and the supplements.

Dense TSV selections require --paired-callgrind PAIRS when counting.
--preflight-only verifies all dense selections on both arms and both
alignments, records every singular baseline and pins the accepted input
in OUT/preflight.jsonl. Reuse OUT for the count pass.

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
import sys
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
FAULT_SIDES = dict(short=d37.SIDES, padded=tuple(PADDED.values()))
FAULT_ORDER = ("fall", "within", "rise")
PADDED_FAULTS = "padded-faults"


def per_call(short, long, event):
    return Fraction(long[event] - short[event], long["calls"] - short["calls"])


def fault_reading(rows, sides, reps):
    def rate(reading):
        if all(FAULT in reading.get(end, {}) for end in ("short", "long")):
            return per_call(reading["short"], reading["long"], FAULT)
        return reading[FAULT]

    if len(rows) == reps and reps >= 2 and all(
            FAULT in (row.get(side) or {}) for row in rows for side in sides):
        return faults(*[[rate(row[side]) for row in rows] for side in sides])
    return None


def valid_fault_reading(reading):
    return (isinstance(reading, dict) and reading.get("verdict") in FAULT_ORDER
            and isinstance(reading.get("unstable"), bool))


def fault_status(layouts):
    readings = {length: reading for length, reading in layouts.items()
                if valid_fault_reading(reading)}
    missing = [length for length in FAULT_SIDES if length not in readings]
    return dict(fault_evidence="incomplete" if missing else "complete",
                missing_fault_layouts=missing,
                unstable=any(reading["unstable"] for reading in readings.values()))


def merge_faults(layouts):
    worst = max(layouts.values(), key=lambda reading: FAULT_ORDER.index(reading["verdict"]))
    return dict(worst, unstable=fault_status(layouts)["unstable"])


def count_records(records, reps):
    """Project fault layouts from count records and any appended padded pairs."""
    counts = {}
    for row in records:
        key = row["unit"]
        if row.get("event") == PADDED_FAULTS:
            original = counts[key]
            padded = [dict(rep) for rep in original["repetitions"]]
            for rep in row["repetitions"]:
                index = rep["repetition"]
                if not 0 <= index < reps:
                    raise ValueError(f"{key}: invalid padded fault repetition")
                target = padded[index]
                if any(side in target for side in PADDED.values()):
                    raise ValueError(f"{key}: duplicate padded fault reading")
                target.update({side: rep[side] for side in PADDED.values()})
            reading = fault_reading(padded, FAULT_SIDES["padded"], reps)
            if reading is None or "padded" in original["fault_layouts"]:
                raise ValueError(f"{key}: incomplete or duplicate padded fault supplement")
            original["fault_layouts"]["padded"] = reading
            continue
        if key in counts:
            raise ValueError(f"{key}: duplicate count record")
        layouts = {}
        for length, sides in FAULT_SIDES.items():
            reading = (row.get("fault_layouts") or {}).get(length)
            if not valid_fault_reading(reading):
                reading = fault_reading(row.get("repetitions") or [], sides, reps)
            if reading:
                layouts[length] = reading
        counts[key] = dict(row, fault_layouts=layouts)
    for row in counts.values():
        if len(row["fault_layouts"]) == len(FAULT_SIDES):
            row["faults"] = merge_faults(row["fault_layouts"])
    return counts


def report_incomplete_faults(key, status):
    if status["missing_fault_layouts"]:
        print(key, json.dumps(status), file=sys.stderr, flush=True)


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


def read_calls(out, pairs, *, exact=False):
    if exact and {p.name for p in out.glob("ir.*")} != {f"ir.{i}" for i in range(1, pairs + 4)}:
        raise ValueError(f"{out}: missing or extra per-call dump")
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


def dump_symbol(binary):
    symbols = subprocess.check_output(["nm", "--defined-only", binary], text=True)
    matches = [line.split()[-1] for line in symbols.splitlines()
               if "d37_invoke" in line and line.split()[-2] in ("t", "T")]
    if len(matches) != 1:
        raise ValueError(f"{binary}: expected one d37_invoke symbol, found {matches}")
    return matches[0]


def callgrind(args, unit, fx, side, out, pad=0):
    out.mkdir()
    witness = unit.command(view(args, d37.arm_path(args.arms, side, 6), pad),
                           view(args, fx, pad), view(args, out, pad), 1,
                           unit.profile_size(args.paired_callgrind))
    dense = isinstance(unit, d37.Dense)
    symbol = dump_symbol(witness[0]) if dense else unit.dump_before
    cmd = ["taskset", "-c", str(args.cpu), "valgrind", "--tool=callgrind",
           "--collect-atstart=yes", "--separate-threads=no", "--demangle=no",
           f"--dump-before={symbol}", f"--callgrind-out-file={view(args, out, pad)}/ir",
           *witness]
    last = out / f"ir.{args.paired_callgrind + 3}"
    env = dict(os.environ, RAYON_NUM_THREADS="1")
    if dense:
        env["LC_ALL"] = "C"
        output = subprocess.check_output(cmd, text=True, env=env)
        unit.sample(output, 1, unit.profile_size(args.paired_callgrind))
        return dict(calls=read_calls(out, args.paired_callgrind, exact=True),
                    exec=d37.exec_record(witness, env))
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


def perf_values(text, events=(IR, FAULT)):
    result = {}
    for line in text.splitlines():
        fields = line.split(",")
        if len(fields) >= 5 and fields[2] in events:
            value, _, event, running, percent = fields[:5]
            if event in result or int(running) <= 0 or float(percent) != 100:
                raise ValueError(f"incomplete counter: {line}")
            result[event] = int(value)
    if result.keys() != set(events):
        raise ValueError(f"missing counter: {text}")
    return result


def increasing_calls(pair):
    return pair["long"]["calls"] > pair["short"]["calls"]


def slope(args, unit, fx, side, out, window, pad=0, *, events=(IR, FAULT)):
    cpus, workers = unit.lane(args)
    env = dict(os.environ, LC_ALL="C", RAYON_NUM_THREADS=str(workers))
    arm = view(args, d37.arm_path(args.arms, side, 6), pad)
    stats = out / "perf.csv"

    def measure(size):
        witness = unit.command(arm, view(args, fx, pad), view(args, out, pad), workers, size)
        cmd = ["taskset", "-c", cpus, "perf", "stat", "--no-big-num", "-x,",
               "-e", ",".join(events), "-o", stats, "--", *witness]
        sample = unit.sample(subprocess.check_output(cmd, text=True, env=env), workers, size)
        reading = dict(size=size, calls=sample["calls"], inputs=sample.get("inputs"),
                       exec=d37.exec_record(witness, env), **perf_values(stats.read_text(), events))
        if isinstance(unit, d37.Dense):
            reading.update(elapsed_ns=sample["elapsed_ns"], after_first_ns=sample["after_first_ns"])
        return reading

    setup = dict(setup=measure(0)) if isinstance(unit, d37.Dense) else {}
    low, high = window
    short, long = measure(low), measure(high)
    pair = dict(short=short, long=long, **setup)
    if increasing_calls(pair):
        pair.update({event: per_call(short, long, event) for event in events})
    elif not isinstance(unit, d37.GfpnCompare):
        raise ValueError(f"{unit.key}: no call-count difference")
    # Keep both endpoints for D-61 and load checks before rejecting a window.
    return pair


@contextmanager
def lane_lock(path):
    with path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def check_exec(row, previous=None):
    ends = ("short", "long", "setup") if "setup" in row["base"] else ("short", "long")
    first = row["base"]["short"]["exec"]
    for end in ends:
        records = {side: r[end]["exec"] for side, r in row.items()}
        if previous is not None:
            records["previous"] = previous[end]["exec"]
        check_exec_records(records)
        if any(records["base"][k] != v for k, v in first.items() if k != "argv_bytes"):
            raise ValueError(f"unequal witness exec strings: {records}")


def check_exec_records(records):
    """Equal argv bytes within each layout and one environment and cwd across both."""
    base = records["base"]
    for side, record in records.items():
        pad = d37.LAYOUT_PAD if side in (*PADDED.values(), "layout_null") else 0
        paths = base["path_bytes"]
        expected = dict(base, path_bytes=[n + pad for n in paths],
                        argv_bytes=base["argv_bytes"] + pad * len(paths))
        if record != expected:
            raise ValueError(f"unequal witness exec strings: {records}")


def retained_window(unit, rows):
    def sizes(pair):
        return [pair.get(end, {}).get("size") for end in ("short", "long")]

    window = sizes(rows[0]["base"])
    for row in rows:
        pairs = {side: pair for side, pair in row.items() if side != "load"}
        if window not in unit.windows or any(
                sizes(pair) != window or not increasing_calls(pair) for pair in pairs.values()):
            raise ValueError(f"{unit.key}: padded fill needs one declared window")
        check_exec(pairs, rows[0]["base"])
    return window


def repetitions(args, unit, fx, out, null, *, missing_padded=None, retained=None):
    gfpn = isinstance(unit, d37.GfpnCompare)

    def collect(i, window, previous):
        def read(side, pad=0):
            events = (IR, FAULT) if missing_padded is None else (FAULT,)
            return slope(args, unit, fx, side, out, window, pad, events=events)

        order = d37.SIDES if i % 2 == 0 else d37.SIDES[::-1]
        while True:
            with lane_lock(args.lock):
                start = os.getloadavg()[0]
                if start < args.load_max:
                    if missing_padded is None:
                        row = {side: read(side) for side in order}
                        if null:
                            row["null"] = read("base")
                        for side in order:
                            row[PADDED[side]] = read(side, d37.LAYOUT_PAD)
                        if null and isinstance(unit, d37.Dense):
                            row["layout_null"] = read("base", d37.LAYOUT_PAD)
                        check_exec(row, previous)
                    else:
                        padded = {side: read(side, d37.LAYOUT_PAD) for side in order}
                        row = {PADDED[side]: reading for side, reading in padded.items()}
                        if gfpn:
                            check_exec(dict(base=retained[i]["base"], **row))
                        else:
                            check_exec(padded)
                    end = os.getloadavg()[0]
                    if end < args.load_max:
                        return row, [start, end]
            time.sleep(30)

    indices = range(args.reps) if missing_padded is None else missing_padded
    windows = unit.windows
    if missing_padded is not None and gfpn:
        windows = [retained_window(unit, retained)]
    for window in windows:
        rows = []
        for i in indices:
            previous = rows[0]["base"] if gfpn and rows and missing_padded is None else None
            row, load = collect(i, window, previous)
            viable = not gfpn or all(map(increasing_calls, row.values()))
            if missing_padded is not None:
                row["repetition"] = i
            rows.append(dict(row, load=load))
            if not viable:
                rejected = dict(unit=unit.key, window=window, repetitions=rows,
                                reason="non-increasing calls")
                print(json.dumps(rejected, default=float), file=sys.stderr, flush=True)
                break
        else:
            return rows
    raise ValueError(f"{unit.key}: no common window with a positive call-count difference")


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


def noisy_null(row):
    """The one-core baseline repeated at either measured argument length."""
    return any(row[spread] > row[layout]["bound"]
               for spread, layout in (("null_spread", "perf"), ("padded_null_spread", "padded"))
               if spread in row)


def count(args, unit, fx, out, twin):
    dense = isinstance(unit, d37.Dense)
    rows = repetitions(args, unit, fx, out, args.paired_callgrind and (dense or not twin))
    if fx is None:
        inputs = rows[0]["base"]["short"]["inputs"]
        ends = ("short", "long", "setup") if dense else ("short", "long")
        if any(row[side][end]["inputs"] != inputs for row in rows
               for side in row if side != "load" for end in ends):
            raise ValueError(f"{unit.key}: seed or checksum mismatch")
    else:
        inputs = d37.fixture_record(unit, fx)
    if twin and inputs != twin["inputs"]:
        raise ValueError(f"{unit.key}: changed fixture")

    def series(event, sides=d37.SIDES):
        return [[row[side][event] for row in rows] for side in sides]

    layouts = {length: faults(*series(FAULT, sides)) for length, sides in FAULT_SIDES.items()}
    result = dict(inputs=inputs, repetitions=rows, fault_layouts=layouts,
                  faults=merge_faults(layouts))
    if dense:
        # Calibrate both timed arms from the same warm baseline, excluding
        # first-call dispatch and initialization, even for very small matrices.
        ns = statistics.median(batch["after_first_ns"] / (batch["calls"] - 1)
                               for batch in (row["base"]["long"] for row in rows))
        result["timed_calls"] = math.ceil(unit.sample_ms * 1_000_000 / ns)
    if twin:
        return dict(result, instructions=twin["instructions"], layout=twin["layout"],
                    source=unit.twin.key)

    short = instructions(*series(IR))
    padded = instructions(*series(IR, PADDED.values()))
    result.update(source="perf", perf=short, padded=padded)
    if args.paired_callgrind:
        spread = max(abs(row["base"][IR] - row["null"][IR]) for row in rows)
        result["null_spread"] = spread
        if dense:
            padded_spread = max(abs(row["layout"][IR] - row["layout_null"][IR]) for row in rows)
            result["padded_null_spread"] = padded_spread
    result.update(instructions=layout_count(short, padded),
                  layout=layout(short["base"]["values"], padded["base"]["values"], short["bound"]))
    if noisy_null(result):
        result["instructions"]["verdict"] = "noisy"
    return result


def preflight(args):
    """Pin only the first invertible base seed. A different arm never gets another draw."""
    log, records = d37.start(args, log_name="preflight.jsonl")
    probes = dict.fromkeys(u for requested in args.units for u in (requested.twin, requested))
    by_key = {unit.key: unit for unit in probes}
    ready = {}
    seeds = {}

    def record(row):
        unit = by_key[row["unit"]]
        seed = seeds.get(unit.twin.key, unit.seed_a)
        if unit.key in ready or row["inputs"] != unit._replace(pin=seed).inputs:
            raise ValueError(f"{unit.key}: duplicate or inconsistent preflight")
        if row.get("singular"):
            if unit != unit.twin or unit.inputs["selector"] != "invert":
                raise ValueError("only baseline inversion may advance")
            seeds[unit.key] = seed + 1
        else:
            if unit != unit.twin and unit.twin.key not in ready:
                raise ValueError("missing one-core pin")
            ready[unit.key] = row["inputs"]

    for row in records:
        record(row)
    for unit in probes:
        if unit.key in ready:
            continue
        cpus, workers = unit.lane(args)
        env = dict(os.environ, LC_ALL="C", RAYON_NUM_THREADS=str(workers))
        inverse = unit.inputs["selector"] == "invert"
        size = 1 if inverse else "describe"
        with lane_lock(args.lock):
            for side in d37.SIDES:
                for alignment in d37.ALIGNMENTS:
                    arm = d37.arm_path(args.arms, side, alignment)
                    while True:
                        pinned = unit._replace(pin=seeds.get(unit.twin.key))
                        cmd = pinned.command(arm, None, None, workers, size)
                        try:
                            text = subprocess.check_output(["taskset", "-c", cpus, *cmd],
                                                           text=True, env=env)
                        except subprocess.CalledProcessError as error:
                            if not (inverse and unit == unit.twin and side == "base"
                                    and alignment == 6 and error.returncode == 3):
                                raise
                            rejected = dict(unit=unit.key, inputs=pinned.inputs, singular=True)
                            d37.append(log, **rejected)
                            record(rejected)
                            continue
                        pinned.sample(text, workers, size)
                        break
        accepted = dict(unit=unit.key, inputs=pinned.inputs)
        record(accepted)
        d37.append(log, **accepted)
    args.units = [u._replace(pin=seeds.get(u.twin.key)) for u in args.units]
    return d37.digest(log)


def main():
    cli = d37.parser(__doc__)
    cli.add_argument("--cpu", required=True, type=int)
    cli.add_argument("--lock", required=True, type=d37.external, help="lane lock file")
    cli.add_argument("--reps", type=int, default=2)
    cli.add_argument("--load-max", type=float, default=24)
    cli.add_argument("--paired-callgrind", type=int, metavar="PAIRS")
    cli.add_argument("--preflight-only", action="store_true")
    cli.add_argument("--fill-missing-faults", action="store_true",
                     help="append missing padded fault pairs to an existing non-dense count pass")
    args = cli.parse_args()
    pairs = args.paired_callgrind
    if (args.reps < 2 or (pairs is not None and pairs < 2)
            or not 0 < args.load_max < math.inf or args.cpu < 0):
        cli.error("need at least two repetitions and pairs, positive load limit and valid CPU")
    args.units = d37.units(args.units, args.driver)
    configuration = dict(d37.DRIVERS[args.driver].count_config)
    if args.fill_missing_faults and (args.driver == "dense" or args.preflight_only
                                    or not (args.out / "run.jsonl").is_file()):
        cli.error("--fill-missing-faults requires an existing non-dense count pass")
    if d37.DRIVERS[args.driver] is d37.Dense:
        if pairs is None and not args.preflight_only:
            cli.error("dense counting requires --paired-callgrind PAIRS")
        configuration["preflight_sha256"] = preflight(args)
        if args.preflight_only:
            return
    elif args.preflight_only:
        cli.error("--preflight-only requires --driver dense")
    log, records = d37.start(args, reps=args.reps, pairs=pairs, load_max=args.load_max,
                             layout_pad=d37.LAYOUT_PAD, count_rule=d37.COUNT_RULE,
                             fault_instability=dict(min_mean=FAULT_MIN_MEAN,
                                                    spread_percent=FAULT_SPREAD_PERCENT),
                             lock=str(args.lock), alignment=6, **configuration)
    done = count_records(records, args.reps)
    if d37.DRIVERS[args.driver] is d37.Dense:
        expected = {unit.key: unit.inputs for u in args.units for unit in (u.twin, u)}
        if len(done) != len(records) or any(row["inputs"] != expected.get(key)
                                            for key, row in done.items()):
            raise ValueError("duplicate or mismatched dense count record")
    args.view = d37.Views(arm=args.arms, out=args.out)
    try:
        if args.fill_missing_faults:
            fill_missing_faults(args, log, done)
        else:
            for key, row in done.items():
                report_incomplete_faults(key, fault_status(row["fault_layouts"]))
            run_units(args, log, done)
    finally:
        args.view.close()


def fill_missing_faults(args, log, done):
    units = dict.fromkeys(unit for requested in args.units for unit in (requested.twin, requested))
    for unit in units:
        if unit.key not in done:
            continue
        record = done[unit.key]
        status = fault_status(record["fault_layouts"])
        if not status["missing_fault_layouts"]:
            continue
        report_incomplete_faults(unit.key, status)
        if status["missing_fault_layouts"] != ["padded"]:
            continue
        rows = record.get("repetitions") or []
        if fault_reading(rows, d37.SIDES, args.reps) is None:
            raise ValueError(f"{unit.key}: padded fill needs the original short pairs")
        missing = [i for i, row in enumerate(rows) if all(side not in row for side in PADDED.values())]
        retained = [row for i, row in enumerate(rows) if i not in missing]
        if not missing or any(FAULT not in (row.get(side) or {})
                              for row in retained for side in PADDED.values()):
            raise ValueError(f"{unit.key}: padded fill needs whole missing pairs")
        fx = args.out / record["fixture"] if record["fixture"] else None
        if fx and d37.fixture_record(unit, fx) != record["inputs"]:
            raise ValueError(f"{unit.key}: fixture changed since count")
        with tempfile.TemporaryDirectory(dir=args.out) as temp:
            readings = repetitions(args, unit, fx, Path(temp), False, missing_padded=missing,
                                   retained=rows)
        for rep in readings:
            short = rows[rep["repetition"]]["base"]
            padded = rep[PADDED["base"]]
            for end in ("short", "long"):
                check_exec_records({
                    side: {key: pair[end]["exec"][key] for key in ("argv_bytes", "path_bytes")}
                    for side, pair in (("base", short), (PADDED["base"], padded))})
                if fx is None and any(rep[side][end]["inputs"] != record["inputs"]
                                      for side in PADDED.values()):
                    raise ValueError(f"{unit.key}: seed or checksum mismatch")
        d37.append(log, event=PADDED_FAULTS, unit=unit.key, repetitions=readings)


def run_units(args, log, done):
    for requested in args.units:
        for unit in (requested.twin, requested):
            if unit.key in done:
                continue
            twin = done.get(unit.twin.key)
            with tempfile.TemporaryDirectory(dir=args.out) as temp:
                out = Path(temp)
                if twin:
                    fx = args.out / twin["fixture"] if twin["fixture"] else None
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
