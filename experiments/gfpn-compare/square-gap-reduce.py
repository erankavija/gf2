"""Reduce square-gap.sh output to one interval row per degree and order.

Usage: square-gap-reduce.py GF2_OUTPUT [M4RIE_TSV ...]

gf2: median and min-max of the probe's batch means. M4RIE: per build and
route, median and min-max of the interleaved samples; the configuration with
the lowest median is the fastest. The ratio interval divides the gf2 extremes
by the opposite M4RIE extremes; the class is "loss" or "lead" when the whole
interval lies above or below 1, otherwise "overlap".
"""
import csv
import re
import statistics
import sys
from collections import defaultdict

MODULUS_DEGREE = {7: 2, 11: 3, 19: 4, 37: 5, 67: 6, 131: 7, 285: 8}
PROBE = re.compile(r"mode=auto degree=(\d) order=(\d+) median_us=\S+ samples_us=\[([^\]]*)\]")

gf2 = {}
with open(sys.argv[1]) as stream:
    for line in stream:
        if match := PROBE.search(line):
            us = [float(x) for x in match[3].split(",")]
            gf2[int(match[1]), int(match[2])] = us

arms = defaultdict(list)
for filename in sys.argv[2:]:
    with open(filename) as stream:
        for line in stream:
            fields = line.rstrip("\n").split("\t")
            if len(fields) != 7 or fields[5] != "0":
                continue
            build, _, modulus, order, route, _, output = fields
            row = next(csv.reader([output]))
            assert row[:2] == ["m4rie", "matmul"] and row[3:6] == [order] * 3, line
            key = MODULUS_DEGREE[int(modulus)], int(order)
            arms[key, build, route].append(int(row[8]) / 1000)

fastest = {}
for (cell, build, route), us in arms.items():
    entry = statistics.median(us), min(us), max(us), build, route, len(us)
    if cell not in fastest or entry < fastest[cell]:
        fastest[cell] = entry

print("degree,order,gf2_median_us,gf2_min_us,gf2_max_us,m4rie_median_us,m4rie_min_us,"
      "m4rie_max_us,m4rie_build,m4rie_route,m4rie_samples,ratio,ratio_low,ratio_high,class")
for cell in sorted(gf2.keys() | fastest.keys()):
    us = gf2.get(cell)
    g = (statistics.median(us), min(us), max(us)) if us else (None,) * 3
    m = fastest.get(cell, (None,) * 6)
    if us and cell in fastest:
        ratio, low, high = g[0] / m[0], g[1] / m[2], g[2] / m[1]
        verdict = "loss" if low > 1 else "lead" if high < 1 else "overlap"
        tail = f"{ratio:.3f},{low:.3f},{high:.3f},{verdict}"
    else:
        tail = ",,,"
    values = ",".join("" if v is None else f"{v:.3f}" if isinstance(v, float) else str(v) for v in (*g, *m))
    print(f"{cell[0]},{cell[1]},{values},{tail}")
