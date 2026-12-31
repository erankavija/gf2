#!/usr/bin/env python3
"""What quick-compare.sh and its table derive from raw lines.

LLRS_SHA256 is the digest of the bundle's LLRs, from its manifest.

`comparison_readings.py counts RAW LLRS_SHA256 CODE` reads AFF3CT
configurations, prints those that no earlier count covers on the bundle, and
copies the earlier counts of the others to RAW.

`comparison_readings.py cell RAW LLRS_SHA256 CODE WORKERS BATCH PINNING` reads
`SIDE CONFIGURATION` lines, prints those to time in the order of the cell, and
writes a skipped entry to RAW for each of the others.

QUICK_COMPARE_PRIOR lists raw files of earlier runs, separated by colons.
QUICK_COMPARE_QUALIFIED names a file of `CODE KIND SIMD PRECISION` lines, the
AFF3CT configurations that passed their error-rate qualification.
"""

import functools
import hashlib
import json
import math
import os
import statistics
import sys

# Timed calls an arm needs for a lower bound and for a ratio.
RATIO_CALLS = 100
# An upper throughput bound misses the median reading at most once in UPPER_ODDS,
# a lower one at most once in LOWER_ODDS.
UPPER_ODDS, LOWER_ODDS = 40_000, 100_000
# How much faster a scalar decoder is assumed to run at most per frame in a larger
# batch or beside other workers than in its one-worker reading.
SCALAR_FACTOR = 2
# The largest batch at which a scalar decoder needs a reading of its own.
SCALAR_BATCH = 8


def configuration(run):
    return f"{run['kind']} {run['simd']} {run['precision']}"


def timed_calls(run):
    return min(map(len, run["call_ns"]))


@functools.cache
def bound_rank(readings, odds):
    """The largest rank whose ordered time exceeds the median at most once in `odds`, or 0.

    Integers count the outcomes out of 2**readings; that probability is no float
    from 1,075 readings on.
    """
    rank, term, missed = 0, 1, 1
    while missed * odds <= 2**readings:
        rank += 1
        term = term * (readings - rank + 1) // rank
        missed += term
    return rank


def round_times(run):
    """One time per distinct round of the run, in the order of their first calls.

    A round is the n-th timed call of every worker; its time is the median over
    the workers, so a disturbance of the whole host counts once. With one worker
    it is a single call. Rounds on the same batches are reduced to the median of
    their times: the time depends on the frames, so a repetition is no
    independent observation.
    """
    rounds = {}
    for firsts, times in zip(zip(*run["first_frames"], strict=True),
                             zip(*run["call_ns"], strict=True), strict=True):
        rounds.setdefault(firsts, []).append(statistics.median_high(times))
    return list(map(statistics.median, rounds.values()))


def neighbour_correlation(times):
    """Correlation of the logarithms of neighbouring times, or None without a spread.

    Independent times give about -1/len(times) on average.
    """
    logs = [math.log(time) for time in times]
    if len(set(logs)) < 2:
        return None
    mean = statistics.fmean(logs)
    offsets = [value - mean for value in logs]
    return sum(a * b for a, b in zip(offsets, offsets[1:])) / sum(a * a for a in offsets)


def sustained(run):
    """Frames per second over each worker's total timed time, summed over the workers."""
    return sum(run["batch"] * len(calls) * 1e9 / sum(calls) for calls in run["call_ns"])


def bounds(run):
    """Lower and upper bound of the median throughput in frames per second.

    Both rest on the distinct rounds. Too few rounds for UPPER_ODDS leave the
    fastest round as the upper bound. A lower bound needs RATIO_CALLS calls per
    worker and enough rounds for LOWER_ODDS.
    """
    times = sorted(round_times(run))

    def throughput(rank):
        return run["workers"] * run["batch"] * 1e9 / times[rank - 1]

    rank = bound_rank(len(times), LOWER_ODDS)
    lower = throughput(len(times) + 1 - rank) if rank and timed_calls(run) >= RATIO_CALLS else None
    return lower, throughput(max(bound_rank(len(times), UPPER_ODDS), 1))


def read_rows(paths):
    rows = []
    for path in paths:
        with open(path) as file:
            rows += [json.loads(line) for line in file]
    return rows


def split_counts(wanted, prior, code, llrs_sha256):
    """The configurations of `wanted` without a prior count on the bundle, and those counts."""
    counts = {configuration(row["count"]): row for row in prior
              if "count" in row and row["count"]["code"] == code
              and row["count"]["llrs_sha256"] == llrs_sha256}
    return [c for c in wanted if c not in counts], [counts[c] for c in wanted if c in counts]


def place(cell, run):
    """Sort key of a run in its cell: every cell orders its runs by another digest."""
    return hashlib.sha256(" ".join([*map(str, cell), run]).encode()).hexdigest()


def is_scalar(config):
    return config.split()[1] == "none"


def reads_alone(cell, config):
    """Whether a one-worker reading of another cell judges the configuration in `cell`."""
    _, workers, batch, _ = cell
    return is_scalar(config) and (workers > 1 or batch > SCALAR_BATCH)


def incumbent_of(cell, readings, qualified):
    """The lower bound, name and run of the qualified configuration with the highest one, or None.

    The lowest bound counts where a configuration has several readings in the cell.
    """
    incumbents = {}
    for run in readings:
        name, lower = configuration(run), bounds(run)[0]
        if (run["code"], run["workers"], run["batch"], run["pinning"]) == cell \
                and f"{cell[0]} {name}" in qualified and lower is not None \
                and (name not in incumbents or lower < incumbents[name][0]):
            incumbents[name] = lower, name, run
    return max(incumbents.values(), key=lambda entry: entry[0], default=None)


def skipped_entry(cell, config, readings, qualified):
    """The entry of an AFF3CT configuration the cell leaves out, or None when it is timed.

    A scalar configuration takes the frames of a call one by one. It is left out
    of a cell of several workers, or of a batch above SCALAR_BATCH, when its
    one-worker upper bound at the smaller of the batch and SCALAR_BATCH, times the
    workers times SCALAR_FACTOR, stays below the cell's incumbent.
    """
    if not reads_alone(cell, config):
        return None
    code, workers, batch, pinning = cell
    alone = [(bounds(run)[1], run) for run in readings if configuration(run) == config
             and (run["code"], run["workers"], run["batch"]) == (code, 1, min(batch, SCALAR_BATCH))]
    incumbent = incumbent_of(cell, readings, qualified)
    if not alone or not incumbent:
        return None
    upper, single = max(alone, key=lambda reading: reading[0])
    lower, name, run = incumbent
    if upper * workers * SCALAR_FACTOR >= lower:
        return None
    return {"side": "aff3ct", "code": code, "workers": workers, "batch": batch, "pinning": pinning,
            "configuration": config,
            "skipped": {"one_worker_upper_frames_per_second": upper,
                        "one_worker_batch": single["batch"],
                        "one_worker_llrs_sha256": single["llrs_sha256"],
                        "workers": workers, "factor": SCALAR_FACTOR,
                        "incumbent": name, "incumbent_lower_frames_per_second": lower,
                        "incumbent_llrs_sha256": run["llrs_sha256"]}}


def main(command, raw, llrs_sha256, code, *arguments):
    prior = read_rows(filter(None, os.environ.get("QUICK_COMPARE_PRIOR", "").split(":")))
    listed = [line.rstrip("\n") for line in sys.stdin if line.strip()]
    if command == "counts":
        kept, rows = split_counts(listed, prior, code, llrs_sha256)
    elif command == "cell":
        workers, batch, pinning = arguments
        cell = code, int(workers), int(batch), pinning
        qualified = set()
        if path := os.environ.get("QUICK_COMPARE_QUALIFIED"):
            with open(path) as file:
                qualified = {" ".join(line.split()) for line in file if line.strip()}
        readings = [row["run"] for row in prior if "run" in row and row["side"] == "aff3ct"]
        kept, rows = [], []
        for run in sorted(listed, key=lambda run: place(cell, run)):
            side, config = run.split(" ", 1)
            entry = skipped_entry(cell, config, readings, qualified) if side == "aff3ct" else None
            if entry:
                rows.append({**entry, "llrs_sha256": llrs_sha256})
            else:
                kept.append(run)
    else:
        sys.exit(f"unknown command {command}")
    with open(raw, "a") as file:
        file.writelines(json.dumps(row) + "\n" for row in rows)
    print("".join(line + "\n" for line in kept), end="")


if __name__ == "__main__":
    main(*sys.argv[1:])
