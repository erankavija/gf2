"""Tabulates the rounds `cutover.sh` collects, one markdown row per cell and arm.

Usage: summarize.py <rounds.tsv>

A configuration's rate is work bits per second in each round it was timed;
a row reports the median and the min..max over rounds. Each current entry
is compared with each external library's fastest configuration by median.
A verdict is `gf2 slower` when all current rates are below all external
rates, `gf2 faster` when all are above, and `within spread` otherwise. A
configuration whose output digest differs from the current revision's on the
cell is reported and left out; the script then exits 1.
"""

import statistics
import sys
from collections import OrderedDict

FIELDS = (
    "round role arm config workload row batch work calls seconds digest status"
).split()


def load(path):
    configs = OrderedDict()
    for line in open(path):
        record = dict(zip(FIELDS, line.rstrip("\n").split("\t")))
        cell = (record["workload"], record["row"], int(record["batch"]))
        key = (cell, record["role"], record["arm"], record["config"])
        entry = configs.setdefault(
            key, {"rates": [], "digests": set(), "statuses": set()}
        )
        if record["status"] == "timed":
            work, calls = float(record["work"]), int(record["calls"])
            entry["rates"].append(work * calls / float(record["seconds"]) / 1e6)
            entry["digests"].add(record["digest"])
        else:
            entry["statuses"].add(record["status"])
    return configs


def verdict(current, other):
    if max(current) < min(other):
        return "gf2 slower"
    if min(current) > max(other):
        return "gf2 faster"
    return "within spread"


def main(path):
    configs = load(path)
    cells = OrderedDict()
    for (cell, role, arm, config), entry in configs.items():
        cells.setdefault(cell, []).append((role, arm, config, entry))
    differs = False
    print("| cell | arm | configuration | median Mb/s | min..max Mb/s | gf2 ratio | verdict |")
    print("|---|---|---|---|---|---|---|")
    for (workload, row, batch), entries in cells.items():
        name = f"{workload} {row}" + (f" B={batch}" if workload == "W1" else "")
        current = [e for e in entries if e[0] == "current" and e[3]["rates"]]
        reference = current[0][3] if current else None
        best = OrderedDict()
        for role, arm, config, entry in entries:
            if role not in ("current", "external"):
                raise ValueError(f"unknown comparison role {role}")
            if not entry["rates"]:
                status = ", ".join(sorted(entry["statuses"]))
                print(f"| {name} | {arm} | {config} | - | - | - | {status} |")
                continue
            if reference is not None and entry["digests"] != reference["digests"]:
                differs = True
                print(f"| {name} | {arm} | {config} | - | - | - | output differs |")
                continue
            if role == "external":
                median = statistics.median(entry["rates"])
                if arm not in best or median > best[arm][2]:
                    best[arm] = (config, entry, median)
        if not current:
            for arm, (config, entry, median) in best.items():
                spread = f"{min(entry['rates']):.1f}..{max(entry['rates']):.1f}"
                print(f"| {name} | {arm} | {config} (fastest) | {median:.1f} | {spread} | - | - |")
        for _, arm, config, entry in current:
            if reference is not None and entry["digests"] != reference["digests"]:
                continue
            rates = entry["rates"]
            median = statistics.median(rates)
            spread = f"{min(rates):.1f}..{max(rates):.1f}"
            print(f"| {name} | {arm} | {config} | {median:.1f} | {spread} | - | - |")
            for external, (external_config, other, other_median) in best.items():
                ratio = median / other_median
                judged = verdict(rates, other["rates"])
                other_spread = f"{min(other['rates']):.1f}..{max(other['rates']):.1f}"
                label = f"{external_config} (fastest), versus {config}"
                print(f"| {name} | {external} | {label} | {other_median:.1f} | {other_spread} | {ratio:.2f} | {judged} |")
    return 1 if differs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
