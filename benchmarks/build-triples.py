#!/usr/bin/env python3
"""Triples of candidate reference builds (@/issue/3d593744).

Each triple times one cell on the pinned build, the candidate and the pinned build again,
with five driver calls per build in one container, and compares the medians.

  build-triples.py selectors SPEC ROW [--dense]    print the row's --cell selectors
  build-triples.py mode SPEC ROW                   print triple or extended
  build-triples.py jobs SPEC ROW LISTING...        print the row's job list from harness listings
  build-triples.py run STAGE IMAGES CPU JOBS OUT STOP  run the jobs; STOP is a Unix time

SPEC is a TSV of row, build, library and field ID (decimal, as the harness lists it).
Without a fifth column a row selects every dense cell and both auto rectangles.
With a fifth column it selects the named dense operations (comma-separated, five calls),
or with the prefix dec-02: the named operations under DEC-02, listed as expiry exclusions
or not. Each cell includes the pinned build once.
A build label names the image whose ID the IMAGES file (label and
image ID per line) pins, and the staged driver directory STAGE/LABEL; the pinned build is the
label 'default'.
`run` writes one JSON line per attempt to OUT and skips the cells OUT already completed.
Before each attempt it waits at most
CELL_WAIT for load1 below LOAD_MAX and no build process, then starts; an attempt started on a
loaded host is recorded with its load and void, also when a call exceeds the cell budget; a
call over the budget excludes the cell only when the host is quiet at its start and end. It
exits 3, listing the cells that remain, at STOP or when every attempt of a cell started on a
loaded host. Otherwise it exits 1 when a cell ended without a valid or excluded attempt (a
driver error, or every attempt void), listing those cells, and 0 when none did.
"""
from enum import Enum
import json
import os
import shlex
import statistics
import subprocess
import sys
import time
import uuid
from pathlib import Path

PINNED = "default"
ROUNDS = 5
ATTEMPTS = 3
PINNED_GAP = 0.03
LOAD_MAX = 4.0
# Longest wait for a quiet host before an attempt; an attempt started past it is void.
CELL_WAIT = 600
# The reference harness's default cell budget; a cell beyond it is timed only at a larger
# budget in the window line of the result, and is excluded from the triples.
CALL_BUDGET = 30
EXTENDED_BUDGET = 600
EXCEEDED = 124
BUILD_PROCS = {"cc1", "cc1plus", "rustc", "ld", "ld.bfd", "ld.gold", "lto1", "make", "cargo", "buildah"}


class CallRule(Enum):
    TRIPLE = "triple"
    DEC_02 = "dec-02"
    FIVE = "five"


def spec_rows(path, row):
    rows = [line.split("\t") for line in Path(path).read_text().splitlines()
            if line.strip() and not line.startswith("#")]
    selected = [tuple(fields[1:]) for fields in rows if fields[0] == row]
    if not selected:
        sys.exit(f"build-triples: no row {row} in {path}")
    if {len(fields) for fields in selected} not in ({3}, {4}):
        sys.exit(f"build-triples: row {row} mixes triple and extended selectors or has invalid columns")
    return selected


def selector(library, field, operations="*"):
    binary = library == "m4rie" or int(field) >= 2**32  # GF(2^m) selectors are hexadecimal
    return f"{library}:{operations}:{hex(int(field)) if binary else field}"


def selectors(path, row, dense=False):
    cells = set()
    for _, library, field, *selection in spec_rows(path, row):
        operations = selection[0].removeprefix("dec-02:") if dense and selection else "*"
        cells.add(selector(library, field, operations))
    for cell in sorted(cells):
        print("--cell", cell)


def jobs(path, row, listings):
    cells = {}
    for listing in listings:
        for line in Path(listing).read_text().splitlines():
            if line.startswith("#") or not line.strip():
                continue
            expiry = line.endswith(" # excluded")
            exe, *args = shlex.split(line.removesuffix(" # excluded"))
            driver = Path(exe).name
            library = driver.removesuffix("_bench")
            if args[0] in ("--rect", "--rect-binary"):
                if args[args.index("--rect-config") + 1] != "auto":
                    continue
                field, cell = args[1], f"{library}/fgemm {args[1]} {args[2]}x{args[3]}x{args[4]}"
                op = None
            elif args[0] == "--dense-cell":
                field, cell = args[2], f"{library}/{args[1]} {args[2]} {args[3]}"
                op = args[1]
            else:
                continue
            cells.setdefault((library, field), []).append((cell, driver, " ".join(args), op, bool(expiry)))
    spec = spec_rows(path, row)
    extended = {}
    for build, library, field, *selection in spec:
        listed = cells.get((library, field), ())
        if not selection:
            selected = [(cell, driver, args) for cell, driver, args, _, expiry in listed if not expiry]
            if not selected:
                sys.exit(f"build-triples: no listed cells for {library}:{field}")
            for cell, driver, args in selected:
                print(build, library, cell, driver, args, sep="\t")
            continue
        token, = selection
        rule = CallRule.DEC_02 if token.startswith("dec-02:") else CallRule.FIVE
        operations = set(token.removeprefix("dec-02:").split(","))
        selected = [(cell, driver, args, op) for cell, driver, args, op, expiry in listed
                    if op in operations and (rule is CallRule.DEC_02 or not expiry)]
        if {item[3] for item in selected} != operations:
            sys.exit(f"build-triples: no full selection for {build} {library}:{token}:{field}")
        for cell, driver, args, _ in selected:
            builds = extended.setdefault((library, cell, driver, args, rule), [PINNED])
            if build not in builds:
                builds.append(build)
    for (library, cell, driver, args, rule), builds in extended.items():
        print(" ".join(builds), library, cell, driver, args, rule.value, sep="\t")


def utc():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def quiet():
    names = subprocess.run(["ps", "-eo", "comm="], capture_output=True, text=True).stdout.split()
    return os.getloadavg()[0], sorted(BUILD_PROCS.intersection(names))


class Exceeded(Exception):
    pass


def calls(stage, images, label, cpu, driver, args, *, rule=CallRule.TRIPLE):
    """Run the build in one container and return the call times in ns, with None for expiries."""
    budget = CALL_BUDGET if rule is CallRule.TRIPLE else EXTENDED_BUDGET
    invoke = f'-k 1 {budget} /usr/bin/taskset -c {cpu} /qualified/{driver} "$@"'
    if rule is CallRule.TRIPLE:
        body = f"/usr/bin/timeout {invoke} || exit $?"
    else:
        # A forced kill returns 137, also used when the driver is killed independently.
        # GNU timeout reports the signal it sends, so only its own kill counts as an expiry.
        first_only = '[ "$i" -ne 1 ] || break' if rule is CallRule.DEC_02 else ":"
        body = f'''
            if sample=$(LC_ALL=C /usr/bin/timeout --verbose {invoke} 2>&1); then
                printf '%s\\n' "$sample"
            else
                rc=$?
                case "$rc:$sample" in
                    {EXCEEDED}:*|137:*"timeout: sending signal TERM to command "*)
                        echo expired
                        {first_only}
                        ;;
                    *) printf '%s\\n' "$sample" >&2; exit "$rc" ;;
                esac
            fi
        '''.strip()
    loop = f"for i in {' '.join(map(str, range(1, ROUNDS + 1)))}; do {body}; done"
    command = [
        "podman", "run", "--rm", "--pull=never", "--network=none", "--read-only",
        "--name", f"gf2-triples-{uuid.uuid4().hex[:12]}", "--timeout", str(ROUNDS * budget + 30),
        "--mount", f"type=bind,src={stage / label},target=/qualified,ro",
        "--env", "OPENBLAS_NUM_THREADS=1", "--env", "OMP_NUM_THREADS=1", "--env", "RAYON_NUM_THREADS=1",
        "--entrypoint", "/bin/sh", images[label], "-c", loop, "sh", *args,
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=ROUNDS * budget + 90)
    if result.returncode == EXCEEDED and rule is CallRule.TRIPLE:
        raise Exceeded(f"{label} {driver}: a call exceeded the {budget} s cell budget")
    if result.returncode != 0:
        raise RuntimeError(f"{label} {driver} rc={result.returncode}: {result.stderr.strip()[-300:]}")
    samples = [None if line == "expired" else int(line.split(",")[8])
               for line in result.stdout.splitlines()
               if line.count(",") == 9 or (rule is not CallRule.TRIPLE and line == "expired")]
    expected = 1 if rule is CallRule.DEC_02 and samples[:1] == [None] else ROUNDS
    if len(samples) != expected:
        raise RuntimeError(f"{label} {driver}: {len(samples)} calls, expected {expected}")
    return samples


def run(stage, images_path, cpu, jobs_path, out, stop):
    stage, cpu, out, stop = Path(stage), int(cpu), Path(out), int(stop)
    images = dict(line.split() for line in Path(images_path).read_text().splitlines() if line.strip())
    rows = [line.split("\t") for line in Path(jobs_path).read_text().splitlines() if line.strip()]
    extended = any(len(row) == 6 for row in rows)
    last_attempt = {}
    if out.exists():
        complete = set()
        for line in out.read_text().splitlines():
            record = json.loads(line)
            key = (record["candidate"], record["cell"])
            last_attempt[key] = record["attempt"]
            if "void" not in record and "error" not in record:
                complete.add(key)
        rows = [row for row in rows if (row[0], row[2]) not in complete]
    with open(out, "a") as log:
        def write(record):
            log.write(json.dumps(record) + "\n")
            log.flush()

        def remaining(index, reason):
            retry = unresolved if extended else []
            print(f"{utc()} STOP {reason}; {len(rows) - index + len(retry)} cells remain:", flush=True)
            for candidate, cell, cause in retry:
                print(f"{utc()} remaining {candidate} {cell}: {cause}", flush=True)
            for candidate, _, cell, *_ in rows[index:]:
                print(f"{utc()} remaining {candidate} {cell}", flush=True)
            return 3

        unresolved = []
        for index, (candidate, library, cell, driver, args, *rule_value) in enumerate(rows):
            rule = CallRule(*rule_value) if rule_value else CallRule.TRIPLE
            driver_args = args.split()
            loaded_attempts = 0
            resolved = False
            for attempt in range(1, ATTEMPTS + 1):
                if time.time() > stop:
                    return remaining(index, "at the row deadline")
                load0, builds0 = quiet()
                waited_until = time.time() + CELL_WAIT
                while (load0 >= LOAD_MAX or builds0) and time.time() < min(waited_until, stop):
                    print(f"{utc()} wait load1={load0:.2f} builds={builds0}", flush=True)
                    time.sleep(30)
                    load0, builds0 = quiet()
                if time.time() > stop:
                    return remaining(index, "at the row deadline")
                record = {"candidate": candidate, "library": library, "cell": cell,
                          "attempt": last_attempt.get((candidate, cell), 0) + attempt,
                          "cpu": cpu, "start": utc(), "load1_start": load0}
                loaded_start = load0 >= LOAD_MAX or bool(builds0)
                if loaded_start:
                    # Past the wait bound the attempt runs and is void: its load is on record.
                    record["builds_start"] = builds0
                    loaded_attempts += 1
                try:
                    if rule is CallRule.TRIPLE:
                        p1 = calls(stage, images, PINNED, cpu, driver, driver_args)
                        c = calls(stage, images, candidate, cpu, driver, driver_args)
                        p2 = calls(stage, images, PINNED, cpu, driver, driver_args)
                    else:
                        record.update(rule=rule.value, budget_s=EXTENDED_BUDGET, builds={})
                        for label in candidate.split():
                            samples = calls(stage, images, label, cpu, driver, driver_args, rule=rule)
                            result = {"status": "expired", "times_ns": samples}
                            if None not in samples:
                                result.update(status="timed", median_ns=statistics.median(samples))
                            record["builds"][label] = result
                except Exceeded as error:
                    if loaded_start:
                        record.update(end=utc(), exceeded=str(error), void="load or build at start")
                        write(record)
                        print(f"{record['end']} {candidate} {cell} VOID exceeded after a loaded start",
                              flush=True)
                        continue
                    load1, builds1 = quiet()
                    if load1 >= LOAD_MAX or builds1:
                        record.update(end=utc(), load1_end=load1, builds_end=builds1, exceeded=str(error),
                                      void="load or build at end")
                        write(record)
                        print(f"{record['end']} {candidate} {cell} VOID exceeded with load at end", flush=True)
                        continue
                    record.update(end=utc(), load1_end=load1, builds_end=builds1, excluded=str(error))
                    write(record)
                    print(f"{record['end']} {candidate} {cell} EXCLUDED {error}", flush=True)
                    resolved = True
                    break
                except (RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                    record.update(end=utc(), error=str(error))
                    write(record)
                    print(f"{record['end']} {candidate} {cell} ERROR {error}", flush=True)
                    unresolved.append((candidate, cell, "driver error"))
                    break
                load1, builds1 = quiet()
                record.update(end=utc(), load1_end=load1, builds_end=builds1)
                gap = 0
                if rule is CallRule.TRIPLE:
                    m1, mc, m2 = map(statistics.median, (p1, c, p2))
                    gap = abs(m1 - m2) / min(m1, m2)
                    record.update(p1=p1, c=c, p2=p2, median_p1=m1, median_c=mc, median_p2=m2,
                                  pinned_gap=round(gap, 5), ratio=round(mc / ((m1 + m2) / 2), 5))
                    summary = f"ratio={record['ratio']} gap={record['pinned_gap']}"
                else:
                    summary = " ".join(f"{label}={result['status']}" for label, result in record["builds"].items())
                if loaded_start:
                    record["void"] = "load or build at start"
                elif gap > PINNED_GAP or load1 >= LOAD_MAX or builds1:
                    record["void"] = "pinned gap" if gap > PINNED_GAP else "load or build at end"
                write(record)
                print(f"{record['end']} {candidate} {cell} {summary}"
                      f"{' VOID ' + record['void'] if 'void' in record else ''}", flush=True)
                if "void" not in record:
                    resolved = True
                    break
            if loaded_attempts == ATTEMPTS:
                return remaining(index, f"after {ATTEMPTS} attempts of {candidate} {cell} met a loaded host")
            if not resolved and not (unresolved and unresolved[-1][:2] == (candidate, cell)):
                unresolved.append((candidate, cell, f"all {ATTEMPTS} attempts void"))
        for candidate, cell, reason in unresolved:
            print(f"{utc()} unresolved {candidate} {cell}: {reason}", flush=True)
    return 1 if unresolved else 0


if __name__ == "__main__":
    command, *arguments = sys.argv[1:] or [""]
    if command == "selectors" and len(arguments) == 2:
        selectors(*arguments)
    elif command == "selectors" and len(arguments) == 3 and arguments[2] == "--dense":
        selectors(*arguments[:2], dense=True)
    elif command == "mode" and len(arguments) == 2:
        print("extended" if len(spec_rows(*arguments)[0]) == 4 else "triple")
    elif command == "jobs" and len(arguments) >= 3:
        jobs(arguments[0], arguments[1], arguments[2:])
    elif command == "run" and len(arguments) == 6:
        sys.exit(run(*arguments))
    else:
        sys.exit(__doc__)
