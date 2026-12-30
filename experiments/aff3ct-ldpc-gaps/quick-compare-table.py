#!/usr/bin/env python3
"""Table of one code from the raw lines of quick-compare.sh.

`quick-compare-table.py RAW CODE` reads JSON lines that hold a `run`, an
`excluded`, a `skipped` or a `failed` configuration of a cell, or the `count`
or `uncounted` reason of an AFF3CT configuration, each with its `side`.
"""

import json
import sys
from collections import Counter

from comparison_readings import RATIO_CALLS, bounds, configuration, timed_calls


def executed_route(run):
    """The executed gf2 routes, `*` marking the public default's route."""
    waves = {(wave["route"], wave["is_default_route"])
             for worker in run["settings"].get("workers", []) for wave in worker}
    return "+".join(sorted(route + "*" * default for route, default in waves))


def errors_of(row, counts):
    """`errors/frames` of an entry: a gf2 run's own, or its AFF3CT configuration's on the bundle."""
    if row["side"] == "gf2":
        counted = row.get("run")
    else:
        entry = row.get("run", row)
        name = row.get("configuration") or configuration(entry)
        counted = counts.get((name, entry["llrs_sha256"]))
    return f"{counted['frame_errors']}/{counted['quality_frames']}" if counted else "missing"


def untimed_line(outcome, row, counts, reason):
    return f"  {outcome} {row['side']} {row['configuration']} (errors {errors_of(row, counts)}): {reason}"


def skip_reason(skipped):
    return (f"one-worker upper bound "
            f"{skipped['one_worker_upper_frames_per_second']:.1f} frames/s x {skipped['workers']} "
            f"workers x {skipped['factor']} is below the lower bound "
            f"{skipped['incumbent_lower_frames_per_second']:.1f} of {skipped['incumbent']}")


def render(rows, code):
    cells, counts, uncounted = {}, {}, []
    for row in rows:
        if "count" in row:
            count = row["count"]
            if count["code"] == code:
                counts[configuration(count), count["llrs_sha256"]] = count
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
    lines = ["", f"{code}: lower and upper bound each throughput on its own, from its ordered call "
             "times; they do not hold jointly.",
             f"A ratio needs {RATIO_CALLS} timed calls of both arms."]
    for (workers, batch, pinning), entries in cells.items():
        lines += ["", f"{code}  workers {workers}  batch {batch}  {pinning}",
                  f"  {'side':7} {'configuration':34} {'prec':8} {'cap':>4} {'FER':>9} "
                  f"{'frames/s':>10} {'lower':>10} {'upper':>10} {'info Mb/s':>10}  route"]
        best, flooding, default = {}, {}, None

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
            if "layered" not in run["kind"]:
                flooding[side] = faster(run, flooding.get(side))
            if run["settings"].get("is_default_configuration"):
                default = run
            lower, upper = bounds(run)
            lower = "-" if lower is None else f"{lower:.1f}"
            lines.append(f"  {side:7} {run['kind'] + ' ' + run['simd']:34} {run['precision']:8} "
                         f"{run['iteration_cap']:>4} {errors_of(row, counts):>9} "
                         f"{run['frames_per_second']:10.1f} {lower:>10} {upper:10.1f} "
                         f"{run['info_mbps']:10.2f}  {executed_route(run)}".rstrip())
        ratio("ratio", best.get("gf2"), best.get("aff3ct"))
        ratio("public default ratio", default, best.get("aff3ct"))
        ratio("flooding ratio", flooding.get("gf2"), flooding.get("aff3ct"))
        excluded = Counter((row["side"], row["excluded"]) for row in entries if "excluded" in row)
        lines += [f"  excluded {side} {count}: {reason}"
                  for (side, reason), count in excluded.items()]
        lines += [untimed_line("skipped", row, counts, skip_reason(row["skipped"]))
                  for row in entries if "skipped" in row]
        lines += [untimed_line("failed", row, counts, row["failed"])
                  for row in entries if "failed" in row]
    return "\n".join([*lines, *uncounted])


if __name__ == "__main__":
    raw, code = sys.argv[1:]
    with open(raw) as file:
        print(render([json.loads(line) for line in file], code))
