#!/usr/bin/env python3
"""Table of one code from the raw lines of quick-compare.sh.

`quick-compare-table.py RAW CODE` reads JSON lines that hold a `run`, an
`excluded` or a `failed` configuration, each with its `side`.
"""

import json
import sys
from collections import Counter


def executed_route(run):
    """The executed gf2 routes, `*` marking the public default's route."""
    waves = {(wave["route"], wave["is_default_route"])
             for worker in run["settings"].get("workers", []) for wave in worker}
    return "+".join(sorted(route + "*" * default for route, default in waves))


def render(rows, code):
    cells = {}
    for row in rows:
        entry = row.get("run", row)
        if entry["code"] == code:
            key = (entry["workers"], entry["batch"], entry["pinning"])
            cells.setdefault(key, []).append(row)
    lines = []
    for (workers, batch, pinning), entries in cells.items():
        lines += ["", f"{code}  workers {workers}  batch {batch}  {pinning}",
                  f"  {'side':7} {'configuration':34} {'prec':4} {'cap':>4} {'FER':>9} "
                  f"{'frames/s':>10} {'info Mb/s':>10}  route"]
        best, flooding, default = {}, {}, None
        for row in entries:
            if "run" not in row:
                continue
            side, run = row["side"], row["run"]
            fps = run["frames_per_second"]
            best[side] = max(best.get(side, 0.0), fps)
            if "layered" not in run["kind"]:
                flooding[side] = max(flooding.get(side, 0.0), fps)
            if run["settings"].get("is_default_configuration"):
                default = fps
            errors = f"{run['frame_errors']}/{run['quality_frames']}"
            lines.append(f"  {side:7} {run['kind'] + ' ' + run['simd']:34} {run['precision']:4} "
                         f"{run['iteration_cap']:>4} {errors:>9} {fps:10.1f} "
                         f"{run['info_mbps']:10.2f}  {executed_route(run)}".rstrip())
        if "gf2" in best and "aff3ct" in best:
            lines.append(f"  ratio {best['gf2'] / best['aff3ct']:.3f}")
        if default is not None and "aff3ct" in best:
            lines.append(f"  public default ratio {default / best['aff3ct']:.3f}")
        if "gf2" in flooding and "aff3ct" in flooding:
            lines.append(f"  flooding ratio {flooding['gf2'] / flooding['aff3ct']:.3f}")
        excluded = Counter((row["side"], row["excluded"]) for row in entries if "excluded" in row)
        lines += [f"  excluded {side} {count}: {reason}"
                  for (side, reason), count in excluded.items()]
        lines += [f"  failed {row['side']} {row['configuration']}: {row['failed']}"
                  for row in entries if "failed" in row]
    return "\n".join(lines)


if __name__ == "__main__":
    raw, code = sys.argv[1:]
    with open(raw) as file:
        print(render([json.loads(line) for line in file], code))
