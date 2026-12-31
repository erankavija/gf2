#!/usr/bin/env python3
"""Table of one code from the raw lines of quick-compare.sh.

`quick-compare-table.py RAW CODE` reads JSON lines that hold a `run`, an
`excluded`, a `skipped` or a `failed` configuration of a cell, or the `count`
or `uncounted` reason of a configuration, each with its `side`.
"""

import json
import statistics
import sys
from collections import Counter

from comparison_readings import (RATIO_CALLS, bounds, configuration, neighbour_correlation,
                                 round_times, sustained, timed_calls)


def executed_route(run):
    """The executed gf2 routes, `*` marking the public default's route."""
    waves = {(wave["route"], wave["is_default_route"])
             for worker in run["settings"].get("workers", []) for wave in worker}
    return "+".join(sorted(route + "*" * default for route, default in waves))


def errors_of(row, counts):
    """`errors/frames` of an entry: a gf2 run's own, or the count on the bundle.

    A gf2 count belongs to a worker count and batch, an AFF3CT count to neither.
    """
    entry = row.get("run", row)
    if row["side"] == "gf2" and entry.get("frame_errors") is not None:
        counted = entry
    else:
        name = row.get("configuration") or configuration(entry)
        cell = (entry["workers"], entry["batch"]) if row["side"] == "gf2" else (None, None)
        counted = counts.get((name, entry.get("llrs_sha256"), *cell))
    if not counted:
        return "missing"
    return f"{counted['frame_errors']}/{counted['quality_frames']}"


def untimed_line(outcome, row, counts, reason):
    return f"  {outcome} {row['side']} {row['configuration']} (errors {errors_of(row, counts)}): {reason}"


def skip_reason(skipped):
    return (f"batch {skipped['one_worker_batch']} one-worker upper bound "
            f"{skipped['one_worker_upper_frames_per_second']:.1f} frames/s x {skipped['workers']} "
            f"workers x {skipped['factor']} is below the lower bound "
            f"{skipped['incumbent_lower_frames_per_second']:.1f} of {skipped['incumbent']}")


def correlation_line(place, runs):
    """The mean correlation of neighbouring rounds over the runs that have one."""
    found = [value for value in map(neighbour_correlation, map(round_times, runs)) if value is not None]
    return [f"{place}: neighbouring rounds correlate by {statistics.fmean(found):+.2f} "
            f"on average over {len(found)} runs"] if found else []


def render(rows, code):
    cells, counts, uncounted = {}, {}, []
    for row in rows:
        if "count" in row:
            count = row["count"]
            if count["code"] == code:
                key = configuration(count), count["llrs_sha256"], count.get("workers"), count.get("batch")
                counts[key] = count
            continue
        if "uncounted" in row:
            if row["code"] == code:
                uncounted.append(f"  no error count of {row['side']} {row['configuration']}: "
                                 f"{row['uncounted']}")
            continue
        entry = row.get("run", row)
        if entry["code"] == code:
            key = (entry["workers"], entry["batch"], entry["pinning"])
            cells.setdefault(key, []).append(row)
    lines = ["", f"{code}: lower and upper bound each throughput on its own, from the ordered times "
             "of its distinct rounds; they do not hold jointly.",
             "frames/s is the median call's rate, which ranks the arms; total is frames over total time.",
             f"A ratio needs {RATIO_CALLS} timed calls of both arms."]
    for (workers, batch, pinning), entries in cells.items():
        lines += ["", f"{code}  workers {workers}  batch {batch}  {pinning}",
                  f"  {'side':7} {'configuration':34} {'prec':8} {'cap':>4} {'FER':>9} "
                  f"{'frames/s':>10} {'lower':>10} {'upper':>10} {'rounds':>7} {'total':>10} "
                  f"{'info Mb/s':>10}  route"]
        best, flooding, default, timed = {}, {}, None, {}

        def ratio(label, gf2, aff3ct):
            if gf2 is None or aff3ct is None:
                return
            short = min(timed_calls(gf2), timed_calls(aff3ct))
            lines.append(f"  no {label}: an arm has {short} timed calls" if short < RATIO_CALLS else
                         f"  {label} {gf2['frames_per_second'] / aff3ct['frames_per_second']:.3f}")

        def faster(run, other):
            return run if other is None or run["frames_per_second"] > other["frames_per_second"] else other

        for row in entries:
            if "run" not in row:
                continue
            side, run = row["side"], row["run"]
            best[side] = faster(run, best.get(side))
            timed.setdefault(side, []).append(run)
            if "layered" not in run["kind"]:
                flooding[side] = faster(run, flooding.get(side))
            if run["settings"].get("is_default_configuration"):
                default = run
            lower, upper = bounds(run)
            lower = "-" if lower is None else f"{lower:.1f}"
            lines.append(f"  {side:7} {run['kind'] + ' ' + run['simd']:34} {run['precision']:8} "
                         f"{run['iteration_cap']:>4} {errors_of(row, counts):>9} "
                         f"{run['frames_per_second']:10.1f} {lower:>10} {upper:10.1f} "
                         f"{len(round_times(run)):7} {sustained(run):10.1f} "
                         f"{run['info_mbps']:10.2f}  {executed_route(run)}".rstrip())
        ratio("ratio", best.get("gf2"), best.get("aff3ct"))
        ratio("public default ratio", default, best.get("aff3ct"))
        ratio("flooding ratio", flooding.get("gf2"), flooding.get("aff3ct"))
        for side, runs in timed.items():
            leader = max(runs, key=sustained)
            if leader is not best[side]:
                lines.append(f"  {side} by total time: {configuration(leader)} leads, "
                             f"not {configuration(best[side])}")
            lines += correlation_line(f"  {side}", runs)
        excluded = Counter((row["side"], row["excluded"]) for row in entries if "excluded" in row)
        lines += [f"  excluded {side} {count}: {reason}"
                  for (side, reason), count in excluded.items()]
        lines += [untimed_line("skipped", row, counts, skip_reason(row["skipped"]))
                  for row in entries if "skipped" in row]
        lines += [untimed_line("failed", row, counts, row["failed"])
                  for row in entries if "failed" in row]
    everything = [row["run"] for entries in cells.values() for row in entries if "run" in row]
    return "\n".join([*lines, *uncounted, *correlation_line(f"{code}, all cells", everything)])


if __name__ == "__main__":
    raw, code = sys.argv[1:]
    with open(raw) as file:
        print(render([json.loads(line) for line in file], code))
