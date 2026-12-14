"""Helpers of gf256-gap.sh (@/issue/ddb90ffb, @/issue/49c91433).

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
import statistics
import sys
import time

# Screen candidates per order: four staged builds, two configurations.
SCREEN_CELLS = 8
ROUNDS = 3
# The rule's bound on the median ratio, prototype over selected reference.
GO_MEDIAN = 0.95
# Bit-plane products of three Karatsuba levels over eight planes.
LEAVES = 27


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


def calls(lines):
    """Yields (round, kind, n, label, fields) per reference or probe call."""
    rnd, head = 0, None
    for line in lines:
        if m := re.match(r"## round (\d+)", line):
            rnd = int(m.group(1))
        elif m := re.match(r"## (m4rie|m4ri) (\S+) (\d+) (\S+)", line):
            head = (m.group(1), int(m.group(3)), f"{m.group(2)} {m.group(4)}")
        elif m := re.match(r"## gf2 (\w+) (\d+)", line):
            head = ("gf2-" + m.group(1), int(m.group(2)), "")
            fields = {}
        elif head and head[0].startswith("m4ri") and line.startswith(head[0] + ","):
            yield rnd, head[0], head[1], head[2], {"ms": int(line.split(",")[8]) / 1e6}
            head = None
        elif head and head[0].startswith("gf2-"):
            fields.update(re.findall(r"(\w+)=([-\w.]+)", line))
            if line.startswith("check="):
                yield rnd, head[0], head[1], head[2], fields
                head = None


def screen(lines):
    cells = collections.defaultdict(list)
    for _, kind, n, label, f in calls(lines):
        if kind == "m4rie":
            cells[n].append((f["ms"], label))
    if sorted(cells) != [2048, 4096] or any(len(c) != SCREEN_CELLS for c in cells.values()):
        sys.exit(f"screen incomplete: {dict((n, len(c)) for n, c in cells.items())}")
    for n in sorted(cells):
        ms, label = min(cells[n])
        print(f"select {n} {label} {round(ms * 1e6)}")


def req01(path):
    lines = open(path).read().splitlines()
    sel = {int(n): (b, c) for _, n, b, c, _ in (l.split() for l in lines if l.startswith("select "))}
    held = [l for l in lines if re.match(r"clock: (cpus=|NOT held)", l)]
    unheld = [l for l in held if "held=yes" not in l]
    r = collections.defaultdict(dict)
    bad = []
    for rnd, kind, n, label, f in calls(lines):
        if rnd == 0:
            continue
        if kind == "m4rie":
            if tuple(label.split()) != sel[n]:
                bad.append(f"round {rnd} n={n}: reference {label} is not the selection")
            r[(rnd, n)]["ref"] = f["ms"]
        elif kind == "m4ri":
            r[(rnd, n)]["m4ri"] = f["ms"]
        else:
            if not f["check"].endswith("-equal"):
                bad.append(f"round {rnd} {kind} n={n}: check={f['check']}")
            r[(rnd, n)][kind] = float(f["median_ms"])
            if kind == "gf2-sliced":
                total = sum(float(f[k]) for k in ("split", "karatsuba", "reduce", "join"))
                r[(rnd, n)]["share"] = float(f["binary_products"]) / total
    rounds = sorted({k[0] for k in r})
    if rounds != list(range(1, ROUNDS + 1)):
        bad.append(f"rounds {rounds}, expected 1..{ROUNDS}")
    if not held or unheld:
        print(f"clock: {len(held) - len(unheld)}/{len(held)} calls held; INDICATION, not a stated result")
    else:
        print(f"clock: held on all {len(held)} calls")
    print("selection: " + "; ".join(f"{n} {b} {c}" for n, (b, c) in sorted(sel.items())))
    med = statistics.median
    print("round | n | reference ms | prototype ms | ratio | M4RI auto ms | BitMatrix ms | gf2/M4RI")
    go = []
    for n in (2048, 4096):
        rows = [r[(k, n)] for k in rounds]
        for k, x in zip(rounds, rows):
            print(f"{k} | {n} | {x['ref']:.3f} | {x['gf2-sliced']:.3f} | {x['gf2-sliced'] / x['ref']:.3f}"
                  f" | {x['m4ri']:.3f} | {x['gf2-binary']:.3f} | {x['gf2-binary'] / x['m4ri']:.3f}")
        ratios = [x["gf2-sliced"] / x["ref"] for x in rows]
        t_ref = med(x["ref"] for x in rows)
        share = med(x["share"] for x in rows)
        non_leaf = med(x["gf2-sliced"] * (1 - x["share"]) for x in rows)
        leaf_now = med(x["gf2-sliced"] * x["share"] for x in rows) / LEAVES
        print(f"order {n}: median ratio {med(ratios):.3f}, max ratio {max(ratios):.3f}, leaf share {share:.3f}, "
              f"gf2/M4RI binary {med(x['gf2-binary'] / x['m4ri'] for x in rows):.3f}, "
              f"leaf needed (T_ref - T_non-leaf)/{LEAVES} = ({t_ref:.3f} - {non_leaf:.3f})/{LEAVES} "
              f"= {(t_ref - non_leaf) / LEAVES:.3f} ms against {leaf_now:.3f} ms now")
        go.append((f"median ratio at {n} <= {GO_MEDIAN}", med(ratios) <= GO_MEDIAN))
        go.append((f"no round ratio at {n} > 1.0", max(ratios) <= 1.0))
    sliced = [r[(k, 1024)]["gf2-sliced"] for k in rounds]
    auto = [r[(k, 1024)]["gf2-auto"] for k in rounds]
    print(f"order 1024: prototype ms {sliced}, default gemm ms {auto}; medians {med(sliced):.3f} and {med(auto):.3f}"
          " (the prototype has no route threshold, so the median comparison decides)")
    go.append(("prototype median at 1024 <= default gemm median", med(sliced) <= med(auto)))
    for name, ok in go:
        print(f"{'pass' if ok else 'FAIL'}: {name}")
    for b in bad:
        print(f"INVALID: {b}")
    print("verdict: " + ("invalid" if bad else "GO" if all(ok for _, ok in go) else "NO-GO"))


if __name__ == "__main__":
    cmd, args = sys.argv[1], sys.argv[2:]
    if cmd == "busy":
        busy(int(args[0]))
    elif cmd == "counters":
        counters(args[0])
    elif cmd == "screen":
        screen(sys.stdin.read().splitlines())
    elif cmd == "req01":
        req01(args[0])
    elif cmd == "occupancy":
        occupancy(*(int(x) for x in args))
    else:
        sys.exit(f"unknown command {cmd}")
