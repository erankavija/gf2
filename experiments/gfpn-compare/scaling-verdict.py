#!/usr/bin/env python3
"""Reduce scaling-curves.py journals to charter D-49 verdicts, one per field/operation/order cell.

Inputs: journal directories (or timings.jsonl files) in precedence order, a selection file and a
cause file, both JSON. The first observation of a point is its held one.

Selection file: {"digests": {arm: sha256 prefix}, "exclude": [{"journal", "key": [field, op, order,
workers, arm], "reason", "replacement": {"journal"}}]}. A journal is named by its directory. A
replacement is the same key in another journal and takes the excluded observation's place. "digests"
declares an executable digest prefix for every arm that appears in the journals; the reducer fails
naming undeclared arms.

Cause file: {"causes": [{"field", "op", "order", "workers": [..], "evidence": none|estimate|evidenced,
"remedy": none|filed|landed, "issue"}]}; "issue" is required with a filed or landed remedy. A point
without an entry reads evidence none and remedy none.

A cell's reference is the non-gf2 arm observed at every worker count of gf2 (the lowest one-worker
mean if several). A point is the geometric mean of its n observations; the spread of a mean is
sigma/sqrt(n), with sigma the root mean square of log differences between the held observation and
each other one over the arm group (level for time ratios, paired speedups T1/Tw for relative
speedups; a pair shares a series, named by its journal, and a replacement joins the series of the
reading it replaces). A speedup uses min(n at 1, n at w). The 95 % interval is x/÷ exp(1.96 s).

"gf2" calls from the main thread. Where the journals hold "gf2-pool-worker" too, the same reduction
runs on those readings against the same references, and its lines carry the prefix "pool-worker-". A
"threads-disagree" line names a cell whose two verdicts differ. A cell that --both-threads lists passes
only when both contexts pass under D-49, whose bar is the reference time; the 0.95 bar belongs to the
core-set cells of the frozen and off-grid comparisons. Its verdict and count are those of the pool
worker where the main thread passes, and "incomplete" where a pool-worker reading is absent at one of
the worker counts. The arm takes the digest of "gf2" unless the selection declares its own.
A journal row states its timing kind, first-use where it has none. All journals share one kind,
which the "timing-kind" line gives.

"calling-thread" lines count the observations of each arm by recorded thread, "unrecorded" where a
journal row does not state it.
"""
import argparse
import collections
import json
import math
import sys
from pathlib import Path

from timing_kind import FIRST_USE

HERE = Path(__file__).resolve().parent
EVIDENCE = ("none", "estimate", "evidenced")
REMEDY = ("none", "filed", "landed")
Z = 1.96
POOL_WORKER = "gf2-pool-worker"
INCOMPLETE = "incomplete"
VERDICTS = ("pass", "fail (time)", "milestone work", "open", "within")


def fail(message):
    sys.exit(f"scaling-verdict: {message}")


def load_journals(paths):
    names, observations = [], collections.OrderedDict()
    for path in paths:
        path = Path(path)
        file = path / "timings.jsonl" if path.is_dir() else path
        name = path.resolve().name if path.is_dir() else file.stem
        if name in names:
            fail(f"journal name {name} is used twice")
        names.append(name)
        for line in file.read_text().splitlines():
            row = json.loads(line)
            field, op, order, workers, arm = row["key"]
            key = (field, op, int(order), int(workers), arm)
            if (name, key) in observations:
                fail(f"{name}: duplicate observation {key}")
            observations[name, key] = dict(ns=float(row["ns"]), sha=row["sha256"], journal=name,
                                           thread=row.get("calling_thread", "unrecorded"),
                                           rank=len(names) - 1, series=name,
                                           kind=row.get("timing_kind", FIRST_USE))
    return names, observations


def apply_selection(selection, observations):
    excluded = []
    for entry in selection.get("exclude", []):
        key = tuple(entry["key"])
        key = (key[0], key[1], int(key[2]), int(key[3]), key[4])
        gone = observations.pop((entry["journal"], key), None)
        if gone is None:
            fail(f"selection names {entry['journal']} {key}, which no journal holds")
        replacement = entry.get("replacement")
        if replacement:
            taken = observations.pop((replacement["journal"], key), None)
            if taken is None:
                fail(f"replacement {replacement['journal']} {key} is not in its journal")
            taken.update(series=gone["series"], rank=gone["rank"])
            observations[("replacement", entry["journal"], key)] = taken
        excluded.append((entry["journal"], key, entry["reason"],
                         replacement["journal"] if replacement else "-"))
    return excluded


def declared_digests(selection):
    declared = dict(selection.get("digests", {}))
    if "gf2" in declared:
        declared.setdefault(POOL_WORKER, declared["gf2"])
    return declared


def from_thread(observations, arm):
    """The references and the readings of one gf2 arm, which takes the name gf2."""
    other = {"gf2", POOL_WORKER} - {arm}
    return collections.OrderedDict(
        ((*index[:-1], (*index[-1][:4], "gf2") if index[-1][4] == arm else index[-1]), obs)
        for index, obs in observations.items() if index[-1][4] not in other)


def apply_digests(selection, observations):
    declared = declared_digests(selection)
    mismatched = []
    for index, obs in list(observations.items()):
        key = index[-1]
        if not obs["sha"].startswith(declared[key[4]]):
            mismatched.append((obs["journal"], key, obs["sha"][:12], declared[key[4]][:12]))
            del observations[index]
    return mismatched


def parse_causes(causes):
    table = {}
    for entry in causes.get("causes", []):
        evidence, remedy = entry["evidence"], entry["remedy"]
        if evidence not in EVIDENCE or remedy not in REMEDY:
            fail(f"cause entry {entry}: evidence is one of {EVIDENCE}, remedy one of {REMEDY}")
        if remedy != "none" and not entry.get("issue"):
            fail(f"cause entry {entry}: a {remedy} remedy names its issue")
        for w in entry["workers"]:
            table[entry["field"], entry["op"], int(entry["order"]), int(w)] = (
                evidence, remedy, entry.get("issue", ""))
    return table


def group_of(arm, field, op):
    if arm == "gf2":
        return ("gf2", "binary" if field == "2^8" else "odd", op)
    return ("m4rie",) if arm.startswith("m4rie/") else ("flint",)


def rms(values):
    return math.sqrt(sum(v * v for v in values) / len(values)) if values else None


def reduce(observations):
    points = collections.defaultdict(list)
    for index, obs in observations.items():
        field, op, order, w, arm = index[-1]
        points[(field, op, order), w, arm].append(obs)
    for series in points.values():
        series.sort(key=lambda o: o["rank"])
        if len({o["series"] for o in series}) != len(series):
            fail(f"two observations of one point share series {series[0]['series']}")
    mean = {k: sum(math.log(o["ns"]) for o in v) / len(v) for k, v in points.items()}
    arms = collections.defaultdict(set)
    workers = collections.defaultdict(set)
    for (cell, w, arm) in points:
        arms[cell].add(arm)
        workers[cell, arm].add(w)
    reference = {}
    for cell in sorted(c for c in arms if "gf2" in arms[c]):
        need = workers[cell, "gf2"]
        if 1 not in need:
            fail(f"{cell}: gf2 has no one-worker observation")
        complete = [a for a in arms[cell] if a != "gf2" and need <= workers[cell, a]]
        if not complete:
            fail(f"{cell}: no reference arm observed at every worker count {sorted(need)}")
        reference[cell] = min(complete, key=lambda a: mean[cell, 1, a])
    level, speed = collections.defaultdict(list), collections.defaultdict(list)
    for cell, ref in reference.items():
        for arm in ("gf2", ref):
            group = group_of(arm, cell[0], cell[1])
            for w in workers[cell, arm]:
                held, *others = points[cell, w, arm]
                level[group] += [math.log(held["ns"]) - math.log(o["ns"]) for o in others]
            home = points[cell, 1, arm][0]["series"]
            def pace(series, w):
                one = next((o for o in points[cell, 1, arm] if o["series"] == series), None)
                now = next((o for o in points[cell, w, arm] if o["series"] == series), None)
                return math.log(one["ns"]) - math.log(now["ns"]) if one and now else None
            for w in workers[cell, arm] - {1}:
                base = pace(home, w)
                if base is None:
                    continue
                for o in points[cell, w, arm]:
                    other = pace(o["series"], w) if o["series"] != home else None
                    if other is not None:
                        speed[group].append(base - other)
    spreads = {g: (rms(level[g]), rms(speed[g]), len(level[g]), len(speed[g]))
               for g in set(level) | set(speed) | {group_of(a, c[0], c[1]) for c, r in reference.items()
                                                    for a in ("gf2", r)}}
    return points, mean, reference, workers, spreads


def interval(terms):
    if any(sigma is None for sigma, _ in terms):
        return math.inf
    return Z * math.sqrt(sum(sigma * sigma / n for sigma, n in terms))


def verdicts(points, mean, reference, workers, spreads, causes):
    out = []
    for cell, ref in reference.items():
        rows, lower, transferred = [], [], False
        times = []
        for w in sorted(workers[cell, "gf2"]):
            g, r = points[cell, w, "gf2"], points[cell, w, ref]
            sg, sr = spreads[group_of("gf2", *cell[:2])], spreads[group_of(ref, *cell[:2])]
            ratio = mean[cell, w, "gf2"] - mean[cell, w, ref]
            half = interval([(sg[0], len(g)), (sr[0], len(r))])
            time = "no" if ratio - half > 0 else "yes" if ratio + half < 0 else "within"
            times.append(time)
            single = len(g) == 1 or len(r) == 1
            transferred |= single
            evidence, remedy, issue = causes.get((*cell, w), ("none", "none", ""))
            row = dict(w=w, ng=len(g), nr=len(r), ratio=math.exp(ratio), ratio_half=math.exp(half),
                       speed=1.0, speed_half=None, klass="-", evidence=evidence,
                       remedy=remedy if remedy == "none" else f"{remedy} {issue}", single=single)
            if w > 1:
                ng1, nr1 = len(points[cell, 1, "gf2"]), len(points[cell, 1, ref])
                log_r = (mean[cell, 1, "gf2"] - mean[cell, w, "gf2"]) - (
                    mean[cell, 1, ref] - mean[cell, w, ref])
                half_s = interval([(sg[1], min(ng1, len(g))), (sr[1], min(nr1, len(r)))])
                row.update(speed=math.exp(log_r), speed_half=math.exp(half_s))
                if log_r + half_s < 0:
                    row["klass"] = ("open" if remedy == "landed" else "milestone" if remedy == "filed"
                                    else "explained" if evidence == "evidenced" else "open")
                    lower.append((w, row))
            rows.append(row)
        time = "no" if "no" in times else "yes" if set(times) == {"yes"} else "within"
        classes = {row["klass"] for _, row in lower}
        verdict = ("fail (time)" if time == "no" else "milestone work" if "milestone" in classes
                   else "open" if "open" in classes else "within" if time == "within" else "pass")
        if time == "within" and verdict != "within":
            verdict += "; time within"
        out.append((cell, ref, time, lower, verdict, transferred, rows))
    return out


def fmt(x):
    return "-" if x is None else "inf" if math.isinf(x) else f"{x:.3f}"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("journals", nargs="+", type=Path, help="journal directories, held first")
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--causes", type=Path, required=True)
    parser.add_argument("--both-threads", type=Path, default=HERE / "both-threads.json",
                        help="cells that need a passing reading from both calling threads")
    args = parser.parse_args(argv)
    listed = {listed_cell(name) for name in json.loads(args.both_threads.read_text())["scaling"]}
    selection = json.loads(args.selection.read_text())
    causes = parse_causes(json.loads(args.causes.read_text()))
    _, observations = load_journals(args.journals)
    missing = sorted({index[-1][4] for index in observations} - set(declared_digests(selection)))
    if missing:
        fail("selection file declares no digest for arm(s): " + ", ".join(missing))
    kinds = sorted({obs["kind"] for obs in observations.values()})
    if len(kinds) > 1:
        fail("journals mix timing kinds: " + ", ".join(kinds))
    excluded = apply_selection(selection, observations)
    mismatched = apply_digests(selection, observations)
    threads = collections.Counter((index[-1][4], obs["thread"]) for index, obs in observations.items())
    for (arm, thread), count in sorted(threads.items()):
        print("calling-thread", arm, thread, count, sep="\t")
    main_thread = reduce(from_thread(observations, "gf2"))
    result = verdicts(*main_thread, causes)
    pooled = None
    if any(index[-1][4] == POOL_WORKER for index in observations):
        pooled = reduce(from_thread(observations, POOL_WORKER))
    pooled_result = verdicts(*pooled, causes) if pooled else []
    pooled_verdict = {row[0]: row[4] for row in pooled_result}

    def joint(cell, verdict):
        if cell not in listed or verdict != "pass":
            return verdict
        if cell not in pooled_verdict or main_thread[3][cell, "gf2"] - pooled[3][cell, "gf2"]:
            return INCOMPLETE
        return pooled_verdict[cell]

    print("timing-kind", *kinds, sep="\t")
    show(main_thread, [(*row[:4], joint(row[0], row[4]), *row[5:]) for row in result], "")
    for cell in sorted({entry[:3] for entry in causes} - {row[0] for row in result}):
        print(f"scaling-verdict: cause entry for unreduced cell {cell}", file=sys.stderr)
    if pooled:
        show(pooled, pooled_result, "pool-worker-")
        verdict = {row[0]: row[4] for row in result}
        for cell, found in pooled_verdict.items():
            if verdict.get(cell) != found:
                print("threads-disagree", *cell, verdict.get(cell, "-"), found, sep="\t")
    for journal, key, reason, replacement in excluded:
        print("excluded", journal, *key, reason, replacement, sep="\t")
    for journal, key, found, declared in mismatched:
        print("digest-mismatch", journal, *key, found, declared, sep="\t")
    return 0


def listed_cell(name):
    field, op, shape = name.split("/")
    return field, op, int(shape.split("-")[0].removeprefix("n"))


def show(reduction, result, prefix):
    """Print one calling thread's result with `prefix` on each tag."""
    spreads = reduction[4]
    for group, (sl, ss, nl, ns) in sorted(spreads.items()):
        print(f"{prefix}spread", "/".join(group), nl, fmt(sl), ns, fmt(ss), sep="\t")
    for cell, ref, _, _, _, _, rows in result:
        for row in rows:
            print(f"{prefix}point", *cell, row["w"], row["ng"], row["nr"], fmt(row["ratio"]),
                  fmt(row["ratio_half"]), fmt(row["speed"]), fmt(row["speed_half"]),
                  "transferred" if row["single"] else "-", row["klass"], row["evidence"],
                  row["remedy"], sep="\t")
    for cell, ref, time, lower, verdict, transferred, _ in result:
        points_below = ", ".join(f"{w} ({row['speed']:.3f}x)" for w, row in lower) or "-"
        print(f"{prefix}cell", *cell, ref, time, points_below, verdict,
              "transferred" if transferred else "-", sep="\t")
    counts = collections.Counter(v[4].split(";")[0] for v in result)
    for verdict in (*VERDICTS, *((INCOMPLETE,) if counts[INCOMPLETE] else ())):
        print(f"{prefix}count", verdict, counts.get(verdict, 0), sep="\t")


if __name__ == "__main__":
    sys.exit(main())
