"""Tabulate the rounds collected by cutover.sh.

Usage: summarize.py <rounds.tsv>

Report the median and range of rates in Mb/s. Each current configuration
has a row with its ratio against the pre-cutover arm, where it is timed,
and against each external arm's fastest valid configuration by median. The verdict compares the two ranges.

A timed configuration must yield one digest across rounds. If the current
configurations with stable digests agree, their digest also validates the
external results. Disagreement among stable current digests invalidates
each current result. Rows with output differences are excluded from
comparisons and cause exit status 1.
"""

import statistics
import sys

FIELDS = (
    "round role arm config workload row batch work calls seconds digest status start_utc_ms"
).split()


def load(path):
    configs = {}
    with open(path) as rounds:
        for line in rounds:
            record = dict(zip(FIELDS, line.rstrip("\n").split("\t"), strict=True))
            cell = (record["workload"], record["row"], int(record["batch"]))
            key = (cell, record["role"], record["arm"], record["config"])
            entry = configs.setdefault(
                key, {"rates": [], "digests": set(), "statuses": set()}
            )
            if record["status"] == "timed":
                if not record["start_utc_ms"].isdecimal():
                    raise ValueError("timed row requires start_utc_ms")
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


def emit_timing(name, arm, config, rates, median, ratio="-", judged="-"):
    spread = f"{min(rates):.1f}..{max(rates):.1f}"
    print(f"| {name} | {arm} | {config} | {median:.1f} | {spread} | {ratio} | {judged} |")


def main(path):
    cells = {}
    for (cell, role, arm, config), entry in load(path).items():
        cells.setdefault(cell, []).append((role, arm, config, entry))
    differs = False
    print("| cell | arm | configuration | median Mb/s | min..max Mb/s | gf2 ratio | verdict |")
    print("|---|---|---|---|---|---|---|")
    for (workload, row, batch), entries in cells.items():
        name = f"{workload} {row}" + (f" B={batch}" if workload == "W1" else "")
        current_digests = {
            next(iter(entry["digests"]))
            for role, _, _, entry in entries
            if role == "current" and len(entry["digests"]) == 1
        }
        current = []
        pre = []
        best = {}
        for role, arm, config, entry in entries:
            if role not in ("pre", "current", "external"):
                raise ValueError(f"unknown comparison role {role}")
            rates = entry["rates"]
            if not rates:
                status = ", ".join(sorted(entry["statuses"]))
                print(f"| {name} | {arm} | {config} | - | - | - | {status} |")
                continue
            digests = entry["digests"]
            if (
                len(digests) != 1
                or (len(current_digests) == 1 and digests != current_digests)
                or (role == "current" and len(current_digests) > 1)
            ):
                differs = True
                print(f"| {name} | {arm} | {config} | - | - | - | output differs |")
                continue
            median = statistics.median(rates)
            if role == "current":
                current.append((arm, config, rates, median))
            elif role == "pre":
                pre.append((arm, config, rates, median))
            elif arm not in best or median > best[arm][2]:
                best[arm] = (config, rates, median)

        for arm, config, rates, median in current:
            ratios = []
            verdicts = []
            others = [("pre", other[2], other[3]) for other in pre]
            others += [(name, v[1], v[2]) for name, v in best.items()]
            for external, other_rates, other_median in others:
                ratios.append(f"{external}={median / other_median:.2f}")
                judgment = verdict(rates, other_rates)
                if external != "pre" and "unlike comparison" in config:
                    judgment += " (unlike comparison)"
                verdicts.append(f"{external}: {judgment}")
            emit_timing(
                name, arm, config, rates, median,
                "; ".join(ratios) or "-", "; ".join(verdicts) or "-",
            )
        for arm, config, rates, median in pre:
            emit_timing(name, arm, config, rates, median)
        for arm, (config, rates, median) in best.items():
            emit_timing(name, arm, f"{config} (fastest)", rates, median)
    return 1 if differs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
