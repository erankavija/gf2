"""Helpers of gf256-gap.sh (@/issue/ddb90ffb).

busy CPU
    Threads of CPU's L3 group that were more than half busy over one second.
counters FILE
    Per-call ranges of the perf counts a `counters` or `binary` part wrote.
occupancy [SETS WAYS LINE DEPTH WIDTH]
    Exact L2 set occupancy of a DEPTH-row, WIDTH-byte block at row stride n
    plus a padding of whole lines, for orders 1024, 2048 and 4096.
"""

import collections
import math
import re
import sys
import time


def cpu_list(text):
    cpus = []
    for part in text.strip().split(","):
        lo, _, hi = part.partition("-")
        cpus.extend(range(int(lo), int(hi or lo) + 1))
    return cpus


def busy(cpu):
    path = f"/sys/devices/system/cpu/cpu{cpu}/cache/index3/shared_cpu_list"
    with open(path) as f:
        group = cpu_list(f.read())

    def snapshot():
        times = {}
        with open("/proc/stat") as f:
            for line in f:
                m = re.match(r"cpu(\d+) (.*)", line)
                if m:
                    v = [int(x) for x in m.group(2).split()]
                    times[int(m.group(1))] = (sum(v), v[3] + v[4])
        return times

    a = snapshot()
    time.sleep(1)
    b = snapshot()
    load = {c: 1 - (b[c][1] - a[c][1]) / max(1, b[c][0] - a[c][0]) for c in group}
    count = sum(u > 0.5 for u in load.values())
    print(f"{count}/{len(group)} group={','.join(map(str, group))}")


def counters(path):
    rows = collections.defaultdict(lambda: collections.defaultdict(list))
    key = reps = None
    for line in open(path):
        m = re.match(r"## perf (\w+) (\d+) (.*)", line)
        if m:
            mode, n, rest = m.groups()
            args = rest.split()
            key = (int(n), " ".join([mode] + args[:-1]))
            reps = int(args[-1])
            continue
        f = line.strip().split(",")
        if key and len(f) > 3 and f[0].isdigit():
            rows[key][f[2].split(":")[0]].append(int(f[0]) / reps)
    events = sorted({e for r in rows.values() for e in r})
    print("n | arm | " + " | ".join(events))
    for k in sorted(rows):
        cells = (
            "%.3g–%.3g M" % (min(rows[k][e]) / 1e6, max(rows[k][e]) / 1e6) for e in events
        )
        print(k[0], "|", k[1], "|", " | ".join(cells))


def occupancy(sets=1024, ways=8, line=64, depth=256, width=1024):
    per_row = width // line
    print("n pad_lines t gcd(t,S) max_lines_per_set sets_covered lines_beyond_ways")
    for n in (1024, 2048, 4096):
        for pad in (0, 1, 2, 4, 8):
            t = n // line + pad
            c = [0] * sets
            for r in range(depth):
                for j in range(per_row):
                    c[(r * t + j) % sets] += 1
            beyond = sum(max(0, x - ways) for x in c)
            print(n, pad, t, math.gcd(t, sets), max(c), sum(x > 0 for x in c), beyond)


if __name__ == "__main__":
    cmd, args = sys.argv[1], sys.argv[2:]
    if cmd == "busy":
        busy(int(args[0]))
    elif cmd == "counters":
        counters(args[0])
    elif cmd == "occupancy":
        occupancy(*(int(x) for x in args))
    else:
        sys.exit(f"unknown command {cmd}")
