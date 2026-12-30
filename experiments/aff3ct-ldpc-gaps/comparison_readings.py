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
import os
import sys

# Timed calls an arm needs for a lower bound and for a ratio.
RATIO_CALLS = 100
# One bound of such a reading misses the median call time at most once in this many.
MISS_ODDS = 10**8
# How much faster a worker is assumed to run at most beside others than alone.
WORKER_FACTOR = 2


def configuration(run):
    return f"{run['kind']} {run['simd']} {run['precision']}"


def timed_calls(run):
    return min(map(len, run["call_ns"]))


@functools.cache
def bound_rank(calls):
    """The largest rank whose ordered call time exceeds the median at most once in MISS_ODDS.

    Integers count the outcomes out of 2**calls; that probability is no float
    from 1,075 calls on.
    """
    rank, term, missed = 0, 1, 1
    while missed * MISS_ODDS <= 2**calls:
        rank += 1
        term = term * (calls - rank + 1) // rank
        missed += term
    return max(rank, 1)


def throughput_at(run, rank):
    """Frames per second when every worker's call takes its `rank`-th ordered time."""
    times = sorted(sorted(calls)[rank - 1] for calls in run["call_ns"])
    return run["workers"] * run["batch"] * 1e9 / times[len(times) // 2]


def bounds(run):
    """Lower and upper bound of the median throughput in frames per second.

    Below RATIO_CALLS calls the upper bound is the fastest call and there is no
    lower bound.
    """
    calls = timed_calls(run)
    if calls < RATIO_CALLS:
        return None, throughput_at(run, 1)
    rank = bound_rank(calls)
    return throughput_at(run, calls + 1 - rank), throughput_at(run, rank)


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


def skipped_entry(cell, config, readings, qualified):
    """The entry of an AFF3CT configuration the cell leaves out, or None when it is timed.

    A scalar configuration is left out of a cell of several workers when its
    one-worker upper bound times the workers times WORKER_FACTOR stays below
    the lower bound of the fastest qualified AFF3CT configuration there.
    """
    code, workers, batch, pinning = cell
    if workers == 1 or config.split()[1] != "none":
        return None
    alone = [(bounds(run)[1], run) for run in readings if configuration(run) == config
             and (run["code"], run["workers"], run["batch"]) == (code, 1, batch)]
    # The lowest bound counts where a configuration has several readings.
    incumbents = {}
    for run in readings:
        name, lower = configuration(run), bounds(run)[0]
        if (run["code"], run["workers"], run["batch"], run["pinning"]) == cell \
                and f"{code} {name}" in qualified and lower is not None \
                and (name not in incumbents or lower < incumbents[name][0]):
            incumbents[name] = lower, run
    if not alone or not incumbents:
        return None
    upper, single = max(alone, key=lambda reading: reading[0])
    name, (lower, incumbent) = max(incumbents.items(), key=lambda item: item[1][0])
    if upper * workers * WORKER_FACTOR >= lower:
        return None
    return {"side": "aff3ct", "code": code, "workers": workers, "batch": batch, "pinning": pinning,
            "configuration": config,
            "skipped": {"one_worker_upper_frames_per_second": upper,
                        "one_worker_llrs_sha256": single["llrs_sha256"],
                        "workers": workers, "factor": WORKER_FACTOR,
                        "incumbent": name, "incumbent_lower_frames_per_second": lower,
                        "incumbent_llrs_sha256": incumbent["llrs_sha256"]}}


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
